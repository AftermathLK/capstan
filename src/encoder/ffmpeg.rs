use std::fs;
use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, Sender};
use tracing::{debug, error, info, warn};

use crate::capture::{FrameBufferPool, RawVideoFrame};
use crate::clock::RecordingClock;
use crate::encoder::probe::hidden_command;
use crate::encoder::{EncoderBackend, EncoderConfig, EncoderSession, EncoderSummary};

static PIPE_COUNTER: AtomicU64 = AtomicU64::new(1);

pub struct FfmpegEncoderBackend;

impl EncoderBackend for FfmpegEncoderBackend {
    fn start(
        &self,
        config: EncoderConfig,
        video_rx: Receiver<RawVideoFrame>,
        frame_pool: FrameBufferPool,
        audio_rxs: Vec<Receiver<Vec<u8>>>,
        clock: Arc<RecordingClock>,
    ) -> Result<Box<dyn EncoderSession>> {
        if config.audio_tracks.len() != audio_rxs.len() {
            return Err(anyhow!(
                "audio track count ({}) does not match receiver count ({})",
                config.audio_tracks.len(),
                audio_rxs.len()
            ));
        }

        let pid = std::process::id();
        let seq = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let video_pipe_name = format!(r"\\.\pipe\capstan_{pid}_{seq}_video");

        // Bounded channel carrying shared Arc<Vec<u8>> BGRA frames to the video named-pipe writer
        // (zero-copy Arc::clone on static ticks, recycled back to FrameBufferPool after WriteFile).
        let (video_pipe_tx, video_pipe_rx) = crossbeam_channel::bounded::<Arc<Vec<u8>>>(8);

        // 1. Create and spawn each Windows named-pipe listener thread BEFORE starting
        //    the ffmpeg child process so sequential input opens never deadlock.
        let mut pipe_workers = Vec::with_capacity(1 + audio_rxs.len());
        let video_worker = spawn_named_pipe_writer(
            video_pipe_name.clone(),
            4 * 1024 * 1024,
            PipeSource::SharedVideo {
                rx: video_pipe_rx,
                pool: frame_pool.clone(),
            },
        )?;
        pipe_workers.push(video_worker);

        let mut audio_pipe_names = Vec::with_capacity(audio_rxs.len());
        for (idx, audio_rx) in audio_rxs.into_iter().enumerate() {
            let pipe_name = format!(r"\\.\pipe\capstan_{pid}_{seq}_audio_{idx}");
            let worker = spawn_named_pipe_writer(
                pipe_name.clone(),
                256 * 1024,
                PipeSource::OwnedAudio(audio_rx),
            )?;
            pipe_workers.push(worker);
            audio_pipe_names.push(pipe_name);
        }

        // 2. Build FFmpeg command line.
        let mut cmd = hidden_command(&config.ffmpeg_path);
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "warning",
            "-y",
            // Video raw BGRA input via Windows named pipe
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgra",
            "-video_size",
            &format!("{}x{}", config.width, config.height),
            "-framerate",
            &config.fps.to_string(),
            "-i",
            &video_pipe_name,
        ]);

        // Optional multi-track PCM audio inputs via Windows named pipes
        for (track, pipe_name) in config.audio_tracks.iter().zip(audio_pipe_names.iter()) {
            let layout = if track.channels == 1 { "mono" } else { "stereo" };
            cmd.args([
                "-f",
                "f32le",
                "-ar",
                &track.sample_rate.to_string(),
                "-ac",
                &track.channels.to_string(),
                "-ch_layout",
                layout,
                "-i",
                pipe_name,
            ]);
        }

        // Stream mappings
        cmd.args(["-map", "0:v:0"]);
        for idx in 0..config.audio_tracks.len() {
            cmd.args(["-map", &format!("{}:a:0", idx + 1)]);
        }

        // Video encoder args
        cmd.args(["-c:v", &config.encoder_name, "-pix_fmt", "yuv420p"]);
        apply_encoder_tuning(&mut cmd, &config.encoder_name);

        // Audio encoder args (AAC for broad compatibility in MKV & MP4 remux)
        if !config.audio_tracks.is_empty() {
            cmd.args(["-c:a", "aac", "-b:a", "192k"]);
            for (idx, track) in config.audio_tracks.iter().enumerate() {
                cmd.args([
                    &format!("-metadata:s:a:{idx}"),
                    &format!("title={}", track.label),
                ]);
            }
        }

        // Crash-safe Matroska container with frequent cluster flushing
        cmd.args([
            "-f",
            "matroska",
            "-cluster_size_limit",
            "2M",
            "-cluster_time_limit",
            "2000",
        ]);
        cmd.arg(&config.output_path);

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        info!(
            encoder = %config.encoder_name,
            size = %format!("{}x{}", config.width, config.height),
            fps = config.fps,
            output = %config.output_path.display(),
            "Spawning FFmpeg encoder process"
        );

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                // Unblock any pipe listeners waiting on ConnectNamedPipe before returning.
                drop(video_pipe_tx);
                for w in pipe_workers {
                    w.abort_and_join();
                }
                return Err(e).context("failed to spawn ffmpeg child process");
            }
        };

        // Drain stderr on its own thread so ffmpeg never blocks on a full stderr pipe.
        let stderr_lines = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let stderr_lines_clone = Arc::clone(&stderr_lines);
        let stderr_thread = child.stderr.take().map(|stderr| {
            thread::Builder::new()
                .name("capstan-ffmpeg-stderr".into())
                .spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().map_while(Result::ok) {
                        warn!(target: "ffmpeg", "{line}");
                        let mut log = stderr_lines_clone.lock();
                        if log.len() < 100 {
                            log.push(line);
                        }
                    }
                })
                .ok()
        });

        // 3. Spawn CFR video frame pacer thread.
        //    Windows Graphics Capture is event-driven (it only delivers frames when the
        //    screen changes). Pacing at the configured FPS while duplicating the most recent
        //    frame during static periods keeps duration exact and prevents A/V drift.
        let frames_encoded = Arc::new(AtomicU64::new(0));
        let frames_encoded_clone = Arc::clone(&frames_encoded);
        let pacer_clock = Arc::clone(&clock);
        let fps = config.fps.max(1);
        let expected_bytes = (config.width as usize) * (config.height as usize) * 4;

        let pacer_pool = frame_pool.clone();
        let pacer_thread = thread::Builder::new()
            .name("capstan-video-pacer".into())
            .spawn(move || {
                run_video_pacer(
                    video_rx,
                    video_pipe_tx,
                    pacer_pool,
                    pacer_clock,
                    fps,
                    expected_bytes,
                    frames_encoded_clone,
                );
            })
            .context("failed to spawn video pacer thread")?;

        Ok(Box::new(FfmpegSession {
            config,
            child,
            clock,
            frames_encoded,
            pacer_thread: Some(pacer_thread),
            pipe_workers,
            stderr_thread: stderr_thread.flatten(),
            stderr_lines,
            finished: false,
        }))
    }
}

fn apply_encoder_tuning(cmd: &mut std::process::Command, encoder_name: &str) {
    match encoder_name {
        "h264_nvenc" | "hevc_nvenc" => {
            cmd.args(["-preset", "p4", "-tune", "ll", "-rc", "vbr", "-cq", "21"]);
        }
        "h264_qsv" | "hevc_qsv" => {
            cmd.args(["-preset", "veryfast", "-global_quality", "22"]);
        }
        "h264_amf" | "hevc_amf" => {
            cmd.args(["-quality", "speed", "-rc", "cqp", "-qp_i", "22", "-qp_p", "22"]);
        }
        "libx264" => {
            cmd.args(["-preset", "veryfast", "-crf", "20"]);
        }
        "libx265" => {
            cmd.args(["-preset", "veryfast", "-crf", "24"]);
        }
        _ => {}
    }
}

fn run_video_pacer(
    video_rx: Receiver<RawVideoFrame>,
    pipe_tx: Sender<Arc<Vec<u8>>>,
    frame_pool: FrameBufferPool,
    clock: Arc<RecordingClock>,
    fps: u32,
    expected_bytes: usize,
    frames_encoded: Arc<AtomicU64>,
) {
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));

    // Wait for the first real captured frame, then open the shared A/V gate so
    // video and all audio tracks begin emitting at the exact same instant.
    let mut latest_frame: Arc<Vec<u8>> = match video_rx.recv() {
        Ok(f) if f.bgra.len() == expected_bytes => f.bgra,
        Ok(f) => {
            frame_pool.recycle(f.bgra);
            Arc::new(frame_pool.acquire(expected_bytes))
        }
        Err(_) => return,
    };
    clock.mark_started();

    let mut next_tick = Instant::now();

    loop {
        // Drain any newer frames that arrived since the last tick, keeping the freshest
        // and recycling superseded buffers back to the pool.
        let mut disconnected = false;
        loop {
            match video_rx.try_recv() {
                Ok(f) => {
                    if f.bgra.len() == expected_bytes {
                        let prev = std::mem::replace(&mut latest_frame, f.bgra);
                        frame_pool.recycle(prev);
                    } else {
                        frame_pool.recycle(f.bgra);
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        if disconnected {
            break;
        }

        if clock.is_emitting() {
            // Zero-copy Arc refcount bump instead of cloning the full BGRA frame!
            if pipe_tx.send(Arc::clone(&latest_frame)).is_err() {
                debug!("Video pipe writer closed; stopping pacer");
                break;
            }
            frames_encoded.fetch_add(1, Ordering::Relaxed);
        }

        next_tick += frame_interval;
        let now = Instant::now();
        if next_tick > now {
            let wait = next_tick - now;
            // Wake early if the capture channel disconnects.
            match video_rx.recv_timeout(wait) {
                Ok(f) => {
                    if f.bgra.len() == expected_bytes {
                        let prev = std::mem::replace(&mut latest_frame, f.bgra);
                        frame_pool.recycle(prev);
                    } else {
                        frame_pool.recycle(f.bgra);
                    }
                    // Sleep any remaining portion of the tick so cadence stays steady.
                    let remaining = next_tick.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        thread::sleep(remaining);
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // If we fell behind by more than 2 frame intervals, resync next_tick.
            if now.duration_since(next_tick) > frame_interval * 2 {
                next_tick = now;
            }
        }
    }

    frame_pool.recycle(latest_frame);
}

struct FfmpegSession {
    config: EncoderConfig,
    child: Child,
    clock: Arc<RecordingClock>,
    frames_encoded: Arc<AtomicU64>,
    pacer_thread: Option<JoinHandle<()>>,
    pipe_workers: Vec<NamedPipeWorker>,
    stderr_thread: Option<JoinHandle<()>>,
    stderr_lines: Arc<parking_lot::Mutex<Vec<String>>>,
    finished: bool,
}

impl Drop for FfmpegSession {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // RAII safety net: if dropped without `finish()` (e.g., partial startup rollback
        // or panic), terminate ffmpeg and unblock all pipe listeners so nothing leaks.
        warn!(
            output = %self.config.output_path.display(),
            "FfmpegSession dropped without finish(); terminating ffmpeg cleanly"
        );
        self.clock.mark_stopped();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for worker in self.pipe_workers.drain(..) {
            worker.abort_and_join();
        }
        if let Some(handle) = self.pacer_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl EncoderSession for FfmpegSession {
    fn finish(mut self: Box<Self>) -> Result<EncoderSummary> {
        let active_duration = self.clock.elapsed_active();

        // 1. Wait for pacer to observe video_rx disconnect and drop pipe_tx.
        if let Some(handle) = self.pacer_thread.take() {
            let _ = handle.join();
        }

        // 2. Wait for all named-pipe writers to flush & close so ffmpeg receives EOF.
        for worker in self.pipe_workers.drain(..) {
            worker.finish_and_join();
        }

        // 3. Wait for ffmpeg to finalize the Matroska container cleanly.
        let status = self
            .child
            .wait()
            .context("failed waiting for ffmpeg to exit")?;

        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }

        // Mark finished only after all threads are joined and ffmpeg has exited,
        // so Drop still acts as a safety net on any early error or panic above.
        self.finished = true;

        if !status.success() {
            let recent_err = self.stderr_lines.lock().join("\n");
            return Err(anyhow!(
                "ffmpeg exited with status {status}\n{recent_err}"
            ));
        }

        let file_size_bytes = fs::metadata(&self.config.output_path)
            .map(|m| m.len())
            .unwrap_or(0);

        let summary = EncoderSummary {
            output_path: self.config.output_path.clone(),
            frames_encoded: self.frames_encoded.load(Ordering::Relaxed),
            active_duration,
            file_size_bytes,
        };

        info!(
            output = %summary.output_path.display(),
            frames = summary.frames_encoded,
            bytes = summary.file_size_bytes,
            "Recording finalized"
        );

        Ok(summary)
    }
}

/// Manages a Windows named-pipe server thread that accepts one FFmpeg input client
/// and streams byte buffers from a bounded channel until EOF.
struct NamedPipeWorker {
    pipe_name: String,
    connected: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl NamedPipeWorker {
    fn finish_and_join(mut self) {
        // If ffmpeg exited early without ever opening this pipe, poke it so
        // ConnectNamedPipe wakes up cleanly instead of blocking forever.
        if !self.connected.load(Ordering::Acquire) {
            poke_pipe_to_unblock(&self.pipe_name);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    fn abort_and_join(self) {
        poke_pipe_to_unblock(&self.pipe_name);
        self.finish_and_join();
    }
}

enum PipeSource {
    SharedVideo {
        rx: Receiver<Arc<Vec<u8>>>,
        pool: FrameBufferPool,
    },
    OwnedAudio(Receiver<Vec<u8>>),
}

#[cfg(windows)]
fn spawn_named_pipe_writer(
    pipe_name: String,
    out_buffer_size: u32,
    source: PipeSource,
) -> Result<NamedPipeWorker> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_OUTBOUND};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let wide: Vec<u16> = OsStr::new(&pipe_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // Create the named pipe synchronously BEFORE returning so it exists in the OS
    // namespace before the caller spawns ffmpeg.
    let raw_handle: HANDLE = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_OUTBOUND,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            out_buffer_size,
            0,
            0,
            None,
        )
    };

    if raw_handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!("CreateNamedPipeW failed for {pipe_name}"));
    }

    let handle_val = raw_handle.0 as usize;
    let connected = Arc::new(AtomicBool::new(false));
    let connected_clone = Arc::clone(&connected);
    let name_for_thread = pipe_name.clone();

    let join = thread::Builder::new()
        .name(format!("capstan-pipe-{}", PIPE_COUNTER.load(Ordering::Relaxed)))
        .spawn(move || {
            let handle = HANDLE(handle_val as *mut _);
            let connect_res = unsafe { ConnectNamedPipe(handle, None) };
            let ok = match connect_res {
                Ok(()) => true,
                Err(_) => unsafe { GetLastError() == ERROR_PIPE_CONNECTED },
            };

            if !ok {
                error!(pipe = %name_for_thread, "ConnectNamedPipe failed");
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return;
            }

            connected_clone.store(true, Ordering::Release);
            debug!(pipe = %name_for_thread, "FFmpeg connected to named pipe");

            match source {
                PipeSource::SharedVideo { rx, pool } => {
                    while let Ok(buf) = rx.recv() {
                        let ok = write_all_to_pipe(handle, &buf);
                        pool.recycle(buf);
                        if !ok {
                            debug!(pipe = %name_for_thread, "Named pipe write ended (client closed)");
                            break;
                        }
                    }
                }
                PipeSource::OwnedAudio(rx) => {
                    while let Ok(buf) = rx.recv() {
                        if !write_all_to_pipe(handle, &buf) {
                            debug!(pipe = %name_for_thread, "Named pipe write ended (client closed)");
                            break;
                        }
                    }
                }
            }

            unsafe {
                let _ = FlushFileBuffers(handle);
                let _ = CloseHandle(handle);
            }
            debug!(pipe = %name_for_thread, "Named pipe closed cleanly");
        })
        .context("failed to spawn named pipe listener thread")?;

    Ok(NamedPipeWorker {
        pipe_name,
        connected,
        handle: Some(join),
    })
}

#[cfg(windows)]
fn write_all_to_pipe(handle: windows::Win32::Foundation::HANDLE, buf: &[u8]) -> bool {
    use windows::Win32::Storage::FileSystem::WriteFile;

    let mut offset = 0usize;
    while offset < buf.len() {
        let mut written = 0u32;
        let res = unsafe { WriteFile(handle, Some(&buf[offset..]), Some(&mut written), None) };
        match res {
            Ok(()) if written > 0 => offset += written as usize,
            _ => return false,
        }
    }
    true
}

#[cfg(windows)]
fn poke_pipe_to_unblock(pipe_name: &str) {
    // Opening the pipe as a client wakes a blocked ConnectNamedPipe call immediately.
    let _ = std::fs::OpenOptions::new().read(true).open(pipe_name);
}
