use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tracing::{info, warn};

use crate::audio::mixer::AudioMixerSession;
use crate::audio::{
    default_backend as default_audio_backend, AudioBackend, AudioControls, AudioDeviceInfo,
    AudioSourceKind, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE,
};
use crate::capture::{
    default_backend as default_capture_backend, CaptureBackend, CaptureRequest, CaptureSession,
    CaptureStats, CaptureTarget, CropRect, FrameBufferPool, MonitorInfo, WindowInfo,
};
use crate::clock::RecordingClock;
use crate::config::AppConfig;
use crate::encoder::ffmpeg::FfmpegEncoderBackend;
use crate::encoder::probe::{probe_encoders, ProbeReport};
use crate::encoder::{
    AudioTrackSpec, EncoderBackend, EncoderConfig, EncoderSession, EncoderSummary,
};

pub struct ActiveRecording {
    pub output_path: PathBuf,
    pub encoder_name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio_track_count: usize,
    pub system_enabled: bool,
    pub mic_enabled: bool,
    pub clock: Arc<RecordingClock>,
    pub stats: Arc<CaptureStats>,
    pub audio_controls: Arc<AudioControls>,
    capture_session: Box<dyn CaptureSession>,
    audio_mixer: Option<AudioMixerSession>,
    encoder_session: Box<dyn EncoderSession>,
}

impl ActiveRecording {
    pub fn elapsed_active(&self) -> Duration {
        self.clock.elapsed_active()
    }

    pub fn is_paused(&self) -> bool {
        self.clock.is_paused()
    }

    pub fn toggle_pause(&self) {
        if self.clock.is_paused() {
            self.clock.resume();
        } else {
            self.clock.pause();
        }
    }

    pub fn stop(self) -> Result<EncoderSummary> {
        // 0. Atomically close the shared A/V gate so video and audio stop emitting together.
        self.clock.mark_stopped();

        // 1. Always shut down every subsystem unconditionally so a failure in one
        //    component never leaks audio streams, worker threads, or FFmpeg processes.
        let capture_res = self.capture_session.stop();

        if let Some(mixer) = self.audio_mixer {
            mixer.stop();
        }

        let encoder_res = self.encoder_session.finish();

        match (capture_res, encoder_res) {
            (Ok(()), Ok(summary)) => Ok(summary),
            (Err(cap_err), Ok(summary)) => {
                warn!(
                    output = %summary.output_path.display(),
                    "Capture stop returned error after finalizing recording: {cap_err:#}"
                );
                Err(anyhow!(
                    "capture stop failed (recording finalized at {}): {cap_err}",
                    summary.output_path.display()
                ))
            }
            (Ok(()), Err(enc_err)) => Err(enc_err),
            (Err(cap_err), Err(enc_err)) => Err(anyhow!(
                "multiple shutdown errors — capture: {cap_err}; encoder: {enc_err}"
            )),
        }
    }
}

pub struct RecorderEngine {
    capture: Box<dyn CaptureBackend>,
    audio: Box<dyn AudioBackend>,
    encoder: Box<dyn EncoderBackend>,
    pub probe: Option<ProbeReport>,
    pub probe_error: Option<String>,
}

impl RecorderEngine {
    /// Creates an engine with synchronous FFmpeg probing (used by CLI self-test).
    pub fn new() -> Self {
        let mut engine = Self::new_unprobed();
        engine.refresh_probe();
        engine
    }

    /// Creates an engine immediately without blocking on FFmpeg encoder smoke tests.
    /// Call `apply_probe_result` once background probing finishes.
    pub fn new_unprobed() -> Self {
        Self {
            capture: default_capture_backend(),
            audio: default_audio_backend(),
            encoder: Box::new(FfmpegEncoderBackend),
            probe: None,
            probe_error: None,
        }
    }

    pub fn apply_probe_result(&mut self, result: Result<ProbeReport>) {
        match result {
            Ok(report) => {
                self.probe = Some(report);
                self.probe_error = None;
            }
            Err(e) => {
                self.probe = None;
                self.probe_error = Some(e.to_string());
            }
        }
    }

    pub fn refresh_probe(&mut self) {
        self.apply_probe_result(probe_encoders());
    }

    pub fn list_monitors(&self) -> Result<Vec<MonitorInfo>> {
        self.capture.list_monitors()
    }

    pub fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        self.capture.list_windows()
    }

    pub fn list_output_audio_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        self.audio.list_output_devices()
    }

    pub fn list_input_audio_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        self.audio.list_input_devices()
    }

    pub fn start_recording(
        &self,
        config: &AppConfig,
        target: CaptureTarget,
        output_override: Option<PathBuf>,
    ) -> Result<ActiveRecording> {
        let probe = self
            .probe
            .as_ref()
            .ok_or_else(|| anyhow!("FFmpeg is not available: {:?}", self.probe_error))?;

        let selected_encoder = probe
            .select_encoder(config.codec, config.encoder_preference)
            .ok_or_else(|| anyhow!("No usable encoder found for {:?}", config.codec))?;

        let (width, height) = self
            .capture
            .resolve_output_dimensions(&target)
            .context("failed to resolve capture target dimensions")?;

        let output_path = match output_override {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                p
            }
            None => config.next_output_path()?,
        };

        let clock = Arc::new(RecordingClock::new_waiting());
        let stats = Arc::new(CaptureStats::default());
        let audio_controls = AudioControls::new(
            config.system_volume,
            config.system_muted,
            config.mic_volume,
            config.mic_muted,
        );

        // Start requested WASAPI audio streams first so we know exact active track layout.
        let mut plan = config.audio_plan();
        let mut audio_streams = Vec::new();
        let mut sys_rx = None;
        let mut mic_rx = None;

        if plan.system_enabled {
            let (tx, rx) = crossbeam_channel::bounded(64);
            match self.audio.start_stream(
                AudioSourceKind::SystemLoopback,
                plan.system_device_id.as_deref(),
                tx,
            ) {
                Ok(stream) => {
                    audio_streams.push(stream);
                    sys_rx = Some(rx);
                }
                Err(e) => {
                    warn!("System loopback capture unavailable, continuing without it: {e}");
                    plan.system_enabled = false;
                }
            }
        }

        if plan.mic_enabled {
            let (tx, rx) = crossbeam_channel::bounded(64);
            match self.audio.start_stream(
                AudioSourceKind::Microphone,
                plan.mic_device_id.as_deref(),
                tx,
            ) {
                Ok(stream) => {
                    audio_streams.push(stream);
                    mic_rx = Some(rx);
                }
                Err(e) => {
                    warn!("Microphone capture unavailable, continuing without it: {e}");
                    plan.mic_enabled = false;
                }
            }
        }

        let track_labels = plan.track_labels();
        let audio_tracks: Vec<AudioTrackSpec> = track_labels
            .iter()
            .map(|label| AudioTrackSpec {
                label: label.clone(),
                sample_rate: AUDIO_SAMPLE_RATE,
                channels: AUDIO_CHANNELS,
            })
            .collect();

        let mut audio_pipe_txs = Vec::with_capacity(audio_tracks.len());
        let mut audio_pipe_rxs = Vec::with_capacity(audio_tracks.len());
        for _ in 0..audio_tracks.len() {
            let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(64);
            audio_pipe_txs.push(tx);
            audio_pipe_rxs.push(rx);
        }

        // Bounded video frame channel + reusable buffer pool so WGC never stalls on
        // encoding or churns heap allocations at 1080p/1440p/4K 60 FPS.
        let (video_tx, video_rx) = crossbeam_channel::bounded(8);
        let frame_pool = FrameBufferPool::new(10);

        let encoder_cfg = EncoderConfig {
            ffmpeg_path: probe.ffmpeg_path.clone(),
            output_path: output_path.clone(),
            width,
            height,
            fps: config.fps,
            codec: config.codec,
            encoder_name: selected_encoder.name.clone(),
            audio_tracks,
        };

        let audio_track_count = track_labels.len();

        let encoder_session = match self.encoder.start(
            encoder_cfg,
            video_rx,
            frame_pool.clone(),
            audio_pipe_rxs,
            Arc::clone(&clock),
        ) {
            Ok(session) => session,
            Err(e) => {
                for s in audio_streams {
                    s.stop();
                }
                return Err(e);
            }
        };

        let audio_mixer = if plan.any_enabled() {
            match AudioMixerSession::start(
                audio_streams,
                sys_rx,
                mic_rx,
                plan.multi_track,
                audio_pipe_txs,
                Arc::clone(&audio_controls),
                Arc::clone(&clock),
            ) {
                Ok(mixer) => Some(mixer),
                Err(e) => {
                    // Roll back encoder cleanly (FfmpegSession::Drop kills ffmpeg & closes pipes).
                    drop(video_tx);
                    drop(encoder_session);
                    let _ = std::fs::remove_file(&output_path);
                    return Err(e);
                }
            }
        } else {
            None
        };

        let capture_req = CaptureRequest {
            target,
            capture_cursor: config.capture_cursor,
            cursor_halo: config.cursor_halo,
            click_ripples: config.click_ripples,
            draw_border: false,
        };

        let capture_session = match self.capture.start_capture(
            capture_req,
            video_tx,
            frame_pool,
            Arc::clone(&clock),
            Arc::clone(&stats),
        ) {
            Ok(session) => session,
            Err(e) => {
                // Roll back audio mixer + encoder cleanly on partial startup failure.
                clock.mark_stopped();
                if let Some(mixer) = audio_mixer {
                    mixer.stop();
                }
                drop(encoder_session);
                let _ = std::fs::remove_file(&output_path);
                return Err(e);
            }
        };

        info!(
            encoder = %selected_encoder.name,
            width,
            height,
            fps = config.fps,
            audio_tracks = audio_track_count,
            output = %output_path.display(),
            "Recording started"
        );

        Ok(ActiveRecording {
            output_path,
            encoder_name: selected_encoder.name.clone(),
            width,
            height,
            fps: config.fps,
            audio_track_count,
            system_enabled: plan.system_enabled,
            mic_enabled: plan.mic_enabled,
            clock,
            stats,
            audio_controls,
            capture_session,
            audio_mixer,
            encoder_session,
        })
    }
}

/// Runs an end-to-end verification capture (with optional crop, multi-track audio,
/// mid-recording Pause/Resume sync test, and Milestone 4 post-processing pipeline).
pub fn run_self_test(
    duration_secs: u64,
    crop: Option<CropRect>,
    output: PathBuf,
    with_audio: bool,
    pause_test: bool,
    test_postprocess: bool,
) -> Result<()> {
    let engine = RecorderEngine::new();
    let probe = engine
        .probe
        .as_ref()
        .ok_or_else(|| anyhow!("FFmpeg probe failed: {:?}", engine.probe_error))?;

    println!("FFmpeg: {}", probe.ffmpeg_path.display());
    println!("Version: {}", probe.ffmpeg_version);
    println!("Detected encoders:");
    for enc in &probe.available {
        println!("  - {}", enc.display_label());
    }

    if with_audio {
        let outputs = engine.list_output_audio_devices().unwrap_or_default();
        let inputs = engine.list_input_audio_devices().unwrap_or_default();
        println!("Audio outputs (loopback): {}", outputs.len());
        for d in &outputs {
            println!("  - {}{}", d.name, if d.is_default { " [Default]" } else { "" });
        }
        println!("Audio inputs (mic): {}", inputs.len());
        for d in &inputs {
            println!("  - {}{}", d.name, if d.is_default { " [Default]" } else { "" });
        }
    }

    let monitors = engine.list_monitors()?;
    if monitors.is_empty() {
        return Err(anyhow!("No monitors detected"));
    }
    let primary_idx = monitors.iter().position(|m| m.is_primary).unwrap_or(0);
    let m = &monitors[primary_idx];
    println!(
        "Capturing monitor #{} ({}) {}x{} crop={:?} audio={} pause_test={}...",
        m.index, m.name, m.width, m.height, crop, with_audio, pause_test
    );

    let config = AppConfig {
        fps: 30,
        capture_system_audio: with_audio,
        capture_mic: with_audio,
        multi_track_audio: true,
        ..AppConfig::default()
    };

    let target = CaptureTarget::Monitor {
        index: primary_idx,
        crop,
    };

    let active = engine.start_recording(&config, target, Some(output))?;
    println!(
        "Recording active with '{}' ({}x{} @ {} fps, {} audio tracks) -> {}",
        active.encoder_name,
        active.width,
        active.height,
        active.fps,
        active.audio_track_count,
        active.output_path.display()
    );

    if pause_test {
        let half = (duration_secs * 1000) / 2;
        std::thread::sleep(Duration::from_millis(half.max(1000)));
        println!("Pausing for 1.5s...");
        active.toggle_pause();
        std::thread::sleep(Duration::from_millis(1500));
        println!("Resuming...");
        active.toggle_pause();
        std::thread::sleep(Duration::from_millis(half.max(1000)));
    } else {
        std::thread::sleep(Duration::from_secs(duration_secs));
    }

    let captured = active.stats.captured();
    let dropped = active.stats.dropped();
    let had_audio = active.audio_track_count > 0;
    let summary = active.stop()?;

    println!(
        "Self-test complete!\n  Output: {}\n  Frames captured (WGC): {} (dropped: {})\n  Frames encoded (CFR): {}\n  Active duration: {:.2}s\n  Size: {} bytes",
        summary.output_path.display(),
        captured,
        dropped,
        summary.frames_encoded,
        summary.active_duration.as_secs_f64(),
        summary.file_size_bytes,
    );

    if summary.file_size_bytes == 0 || summary.frames_encoded == 0 {
        return Err(anyhow!("Self-test produced an empty recording"));
    }

    if test_postprocess {
        use crate::postprocess::{derived_output_path, remux, target_size, trim, web_export};

        let ffmpeg = &probe.ffmpeg_path;
        let mkv = &summary.output_path;
        let dur = summary.active_duration.as_secs_f64().max(1.0);

        let remux_mp4 = derived_output_path(mkv, "remux", "mp4");
        remux::remux_mkv_to_mp4(ffmpeg, mkv, &remux_mp4)?;
        println!(
            "  [OK] Remux MP4: {} ({} bytes)",
            remux_mp4.display(),
            std::fs::metadata(&remux_mp4)?.len()
        );

        let trimmed_mp4 = derived_output_path(mkv, "trimmed", "mp4");
        trim::trim_recording(ffmpeg, mkv, &trimmed_mp4, 0.5, (dur - 0.5).max(1.0))?;
        println!(
            "  [OK] Trimmed MP4: {} ({} bytes)",
            trimmed_mp4.display(),
            std::fs::metadata(&trimmed_mp4)?.len()
        );

        let cap_mp4 = derived_output_path(mkv, "2MB", "mp4");
        target_size::encode_target_size_mp4(ffmpeg, mkv, &cap_mp4, dur, 2.0, had_audio, None)?;
        let cap_bytes = std::fs::metadata(&cap_mp4)?.len();
        println!("  [OK] Target-Size 2MB MP4: {} ({} bytes)", cap_mp4.display(), cap_bytes);
        if cap_bytes > 2 * 1024 * 1024 {
            return Err(anyhow!("Target-size export exceeded 2 MB cap ({cap_bytes} bytes)"));
        }

        let webm = derived_output_path(mkv, "", "webm");
        web_export::export_webm_vp9(ffmpeg, mkv, &webm, None)?;
        println!(
            "  [OK] WebM (VP9): {} ({} bytes)",
            webm.display(),
            std::fs::metadata(&webm)?.len()
        );

        let gif = derived_output_path(mkv, "", "gif");
        web_export::export_palette_gif(ffmpeg, mkv, &gif, 12, 640, Some((0.0, dur.min(1.5))))?;
        println!(
            "  [OK] Palette GIF: {} ({} bytes)",
            gif.display(),
            std::fs::metadata(&gif)?.len()
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailingCaptureSession;
    impl CaptureSession for FailingCaptureSession {
        fn stop(self: Box<Self>) -> Result<()> {
            Err(anyhow!("simulated capture stop failure"))
        }
    }

    struct TrackingEncoderSession {
        finished_flag: Arc<AtomicBool>,
        should_fail: bool,
    }
    impl EncoderSession for TrackingEncoderSession {
        fn finish(self: Box<Self>) -> Result<EncoderSummary> {
            self.finished_flag.store(true, Ordering::Release);
            if self.should_fail {
                Err(anyhow!("simulated encoder finalize failure"))
            } else {
                Ok(EncoderSummary {
                    output_path: PathBuf::from("test.mkv"),
                    frames_encoded: 10,
                    active_duration: Duration::from_secs(1),
                    file_size_bytes: 1024,
                })
            }
        }
    }

    #[test]
    fn shutdown_runs_encoder_even_when_capture_stop_fails() {
        let encoder_finished = Arc::new(AtomicBool::new(false));
        let active = ActiveRecording {
            output_path: PathBuf::from("test.mkv"),
            encoder_name: "mock".into(),
            width: 640,
            height: 360,
            fps: 30,
            audio_track_count: 0,
            system_enabled: false,
            mic_enabled: false,
            clock: Arc::new(RecordingClock::start_now()),
            stats: Arc::new(CaptureStats::default()),
            audio_controls: AudioControls::new(1.0, false, 1.0, false),
            capture_session: Box::new(FailingCaptureSession),
            audio_mixer: None,
            encoder_session: Box::new(TrackingEncoderSession {
                finished_flag: Arc::clone(&encoder_finished),
                should_fail: false,
            }),
        };

        let err = active.stop().expect_err("capture error should be reported");
        assert!(
            encoder_finished.load(Ordering::Acquire),
            "encoder.finish() must still execute when capture.stop() fails"
        );
        assert!(err.to_string().contains("simulated capture stop failure"));
    }

    #[test]
    fn shutdown_preserves_multiple_errors() {
        let encoder_finished = Arc::new(AtomicBool::new(false));
        let active = ActiveRecording {
            output_path: PathBuf::from("test.mkv"),
            encoder_name: "mock".into(),
            width: 640,
            height: 360,
            fps: 30,
            audio_track_count: 0,
            system_enabled: false,
            mic_enabled: false,
            clock: Arc::new(RecordingClock::start_now()),
            stats: Arc::new(CaptureStats::default()),
            audio_controls: AudioControls::new(1.0, false, 1.0, false),
            capture_session: Box::new(FailingCaptureSession),
            audio_mixer: None,
            encoder_session: Box::new(TrackingEncoderSession {
                finished_flag: Arc::clone(&encoder_finished),
                should_fail: true,
            }),
        };

        let err = active.stop().expect_err("both errors should be reported");
        let msg = err.to_string();
        assert!(encoder_finished.load(Ordering::Acquire));
        assert!(msg.contains("simulated capture stop failure"));
        assert!(msg.contains("simulated encoder finalize failure"));
    }

    #[test]
    fn repeated_pause_resume_cycles_stay_consistent() {
        let clock = Arc::new(RecordingClock::start_now());
        let controls = AudioControls::new(1.0, false, 1.0, false);
        let (tx, _rx) = crossbeam_channel::bounded(64);
        let mixer = AudioMixerSession::start(
            Vec::new(),
            None,
            None,
            false,
            vec![tx],
            controls,
            Arc::clone(&clock),
        )
        .unwrap();

        for _ in 0..20 {
            clock.pause();
            assert!(!clock.is_emitting());
            std::thread::sleep(Duration::from_millis(5));
            clock.resume();
            assert!(clock.is_emitting());
            std::thread::sleep(Duration::from_millis(5));
        }

        clock.mark_stopped();
        assert!(!clock.is_emitting());
        mixer.stop();
    }
}
