use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender};
use tracing::debug;

use crate::audio::{
    AudioCaptureStream, AudioChunk, AudioControls, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE,
};
use crate::clock::RecordingClock;

/// Fixed 20ms mixer cadence = 960 stereo frames = 1,920 f32 samples per tick.
const TICK_MS: u64 = 20;
const FRAMES_PER_TICK: usize = (AUDIO_SAMPLE_RATE as usize * TICK_MS as usize) / 1000;
const SAMPLES_PER_TICK: usize = FRAMES_PER_TICK * (AUDIO_CHANNELS as usize);
/// Upper bound (~160ms) on per-source ring backlog to prevent latency buildup / drift.
const MAX_BACKLOG_SAMPLES: usize = SAMPLES_PER_TICK * 8;

pub struct AudioMixerSession {
    stop_flag: Arc<AtomicBool>,
    streams: Vec<Box<dyn AudioCaptureStream>>,
    worker: Option<JoinHandle<()>>,
}

impl AudioMixerSession {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        streams: Vec<Box<dyn AudioCaptureStream>>,
        system_rx: Option<Receiver<AudioChunk>>,
        mic_rx: Option<Receiver<AudioChunk>>,
        multi_track: bool,
        pipe_txs: Vec<Sender<Vec<u8>>>,
        controls: Arc<AudioControls>,
        clock: Arc<RecordingClock>,
    ) -> Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);

        let worker = thread::Builder::new()
            .name("capstan-audio-mixer".into())
            .spawn(move || {
                run_mixer_loop(
                    system_rx,
                    mic_rx,
                    multi_track,
                    pipe_txs,
                    controls,
                    clock,
                    stop_clone,
                );
            })
            .context("failed to spawn audio mixer thread")?;

        Ok(Self {
            stop_flag,
            streams,
            worker: Some(worker),
        })
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        for stream in self.streams.drain(..) {
            stream.stop();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn run_mixer_loop(
    system_rx: Option<Receiver<AudioChunk>>,
    mic_rx: Option<Receiver<AudioChunk>>,
    multi_track: bool,
    pipe_txs: Vec<Sender<Vec<u8>>>,
    controls: Arc<AudioControls>,
    clock: Arc<RecordingClock>,
    stop_flag: Arc<AtomicBool>,
) {
    let has_sys = system_rx.is_some();
    let has_mic = mic_rx.is_some();

    let mut sys_buf: VecDeque<f32> = VecDeque::with_capacity(MAX_BACKLOG_SAMPLES);
    let mut mic_buf: VecDeque<f32> = VecDeque::with_capacity(MAX_BACKLOG_SAMPLES);

    let mut sys_tick = vec![0.0f32; SAMPLES_PER_TICK];
    let mut mic_tick = vec![0.0f32; SAMPLES_PER_TICK];
    let mut mix_tick = vec![0.0f32; SAMPLES_PER_TICK];

    let tick_interval = Duration::from_millis(TICK_MS);
    let mut next_tick = Instant::now() + tick_interval;

    let mut sys_vu_smooth = 0.0f32;
    let mut mic_vu_smooth = 0.0f32;

    while !stop_flag.load(Ordering::Acquire) {
        // Sleep until the next 20ms mixer tick.
        let now = Instant::now();
        if next_tick > now {
            thread::sleep(next_tick - now);
        } else if now.duration_since(next_tick) > tick_interval * 4 {
            next_tick = now;
        }
        next_tick += tick_interval;

        // Drain all available incoming audio chunks from WASAPI capture threads.
        if let Some(rx) = &system_rx {
            drain_into_queue(rx, &mut sys_buf);
        }
        if let Some(rx) = &mic_rx {
            drain_into_queue(rx, &mut mic_buf);
        }

        // Pull one 20ms slice per active source (zero-filled if silent/underrun,
        // which is normal for WASAPI loopback when no desktop audio is playing).
        if has_sys {
            pop_tick_samples(&mut sys_buf, &mut sys_tick);
        } else {
            sys_tick.fill(0.0);
        }

        if has_mic {
            pop_tick_samples(&mut mic_buf, &mut mic_tick);
        } else {
            mic_tick.fill(0.0);
        }

        // Apply atomic gain & mute, and update smooth peak VU meters (even while paused
        // so the user can monitor levels before resuming).
        let sys_gain = if controls.system.is_muted() {
            0.0
        } else {
            controls.system.volume()
        };
        let mic_gain = if controls.mic.is_muted() {
            0.0
        } else {
            controls.mic.volume()
        };

        let mut sys_peak = 0.0f32;
        let mut mic_peak = 0.0f32;

        for i in 0..SAMPLES_PER_TICK {
            let s = (sys_tick[i] * sys_gain).clamp(-1.0, 1.0);
            let m = (mic_tick[i] * mic_gain).clamp(-1.0, 1.0);
            sys_tick[i] = s;
            mic_tick[i] = m;
            sys_peak = sys_peak.max(s.abs());
            mic_peak = mic_peak.max(m.abs());
            mix_tick[i] = (s + m).clamp(-1.0, 1.0);
        }

        sys_vu_smooth = sys_peak.max(sys_vu_smooth * 0.80);
        mic_vu_smooth = mic_peak.max(mic_vu_smooth * 0.80);
        controls.system.set_peak_level(sys_vu_smooth);
        controls.mic.set_peak_level(mic_vu_smooth);

        // Emit audio only while the shared A/V gate is open (started, not paused, not stopped).
        if !clock.is_emitting() {
            continue;
        }

        // Track 0: Mixed stereo
        let mut track_idx = 0usize;
        if let Some(tx) = pipe_txs.get(track_idx) {
            if tx.send(f32_slice_to_le_bytes(&mix_tick)).is_err() {
                debug!("Audio pipe 0 closed; stopping mixer");
                break;
            }
        }
        track_idx += 1;

        if multi_track {
            if has_sys {
                if let Some(tx) = pipe_txs.get(track_idx) {
                    if tx.send(f32_slice_to_le_bytes(&sys_tick)).is_err() {
                        break;
                    }
                }
                track_idx += 1;
            }
            if has_mic {
                if let Some(tx) = pipe_txs.get(track_idx) {
                    if tx.send(f32_slice_to_le_bytes(&mic_tick)).is_err() {
                        break;
                    }
                }
            }
        }
    }

    // Reset VU meters on exit.
    controls.system.set_peak_level(0.0);
    controls.mic.set_peak_level(0.0);
    debug!("Audio mixer thread exited cleanly");
}

fn drain_into_queue(rx: &Receiver<AudioChunk>, buf: &mut VecDeque<f32>) {
    while let Ok(chunk) = rx.try_recv() {
        buf.extend(chunk.samples);
    }
    if buf.len() > MAX_BACKLOG_SAMPLES {
        let excess = buf.len() - MAX_BACKLOG_SAMPLES;
        // Keep stereo frame alignment (drop an even number of samples).
        let drop_count = excess & !1;
        buf.drain(..drop_count);
    }
}

fn pop_tick_samples(buf: &mut VecDeque<f32>, out: &mut [f32]) {
    let available = buf.len().min(out.len());
    for slot in out.iter_mut().take(available) {
        *slot = buf.pop_front().unwrap_or(0.0);
    }
    if available < out.len() {
        out[available..].fill(0.0);
    }
}

fn f32_slice_to_le_bytes(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_emits_zero_bytes_while_paused() {
        let clock = Arc::new(RecordingClock::start_now());
        clock.pause();
        let controls = AudioControls::new(1.0, false, 1.0, false);
        let (tx, rx) = crossbeam_channel::bounded(16);

        let session = AudioMixerSession::start(
            Vec::new(),
            None,
            None,
            false,
            vec![tx],
            controls,
            Arc::clone(&clock),
        )
        .unwrap();

        thread::sleep(Duration::from_millis(70));
        assert!(rx.try_recv().is_err(), "no audio should be emitted while paused");

        clock.resume();
        let chunk = rx
            .recv_timeout(Duration::from_millis(200))
            .expect("audio should resume emitting after clock.resume()");
        assert_eq!(chunk.len(), SAMPLES_PER_TICK * 4);

        session.stop();
    }
}
