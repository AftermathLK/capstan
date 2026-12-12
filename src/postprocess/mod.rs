pub mod remux;
pub mod target_size;
pub mod trim;
pub mod web_export;

use std::path::PathBuf;
use std::thread;

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use tracing::error;

#[derive(Debug, Clone)]
pub enum PostProcessJob {
    RemuxMp4 {
        ffmpeg_path: PathBuf,
        input_mkv: PathBuf,
        output_mp4: PathBuf,
    },
    Trim {
        ffmpeg_path: PathBuf,
        input: PathBuf,
        output: PathBuf,
        start_secs: f64,
        end_secs: f64,
    },
    TargetSizeMp4 {
        ffmpeg_path: PathBuf,
        input: PathBuf,
        output_mp4: PathBuf,
        duration_secs: f64,
        target_mb: f64,
        has_audio: bool,
        trim_range: Option<(f64, f64)>,
    },
    ExportWebm {
        ffmpeg_path: PathBuf,
        input: PathBuf,
        output_webm: PathBuf,
        trim_range: Option<(f64, f64)>,
    },
    ExportGif {
        ffmpeg_path: PathBuf,
        input: PathBuf,
        output_gif: PathBuf,
        fps: u32,
        max_width: u32,
        trim_range: Option<(f64, f64)>,
    },
}

impl PostProcessJob {
    pub fn label(&self) -> String {
        match self {
            PostProcessJob::RemuxMp4 { .. } => "Remuxing MKV → MP4".to_string(),
            PostProcessJob::Trim { .. } => "Trimming recording".to_string(),
            PostProcessJob::TargetSizeMp4 { target_mb, .. } => {
                format!("2-pass encoding to ≤ {target_mb:.1} MB MP4")
            }
            PostProcessJob::ExportWebm { .. } => "Exporting VP9 WebM".to_string(),
            PostProcessJob::ExportGif { .. } => "Exporting palette-optimized GIF".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PostProcessEvent {
    Started(String),
    Completed {
        label: String,
        output_path: PathBuf,
        size_bytes: u64,
    },
    Failed {
        label: String,
        error: String,
    },
}

pub struct PostProcessWorker {
    job_tx: Sender<PostProcessJob>,
    event_rx: Receiver<PostProcessEvent>,
}

impl PostProcessWorker {
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = crossbeam_channel::unbounded::<PostProcessJob>();
        let (event_tx, event_rx) = crossbeam_channel::unbounded::<PostProcessEvent>();

        let _ = thread::Builder::new()
            .name("capstan-postprocess".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let label = job.label();
                    let _ = event_tx.send(PostProcessEvent::Started(label.clone()));

                    let res: Result<PathBuf> = match job {
                        PostProcessJob::RemuxMp4 {
                            ffmpeg_path,
                            input_mkv,
                            output_mp4,
                        } => remux::remux_mkv_to_mp4(&ffmpeg_path, &input_mkv, &output_mp4),
                        PostProcessJob::Trim {
                            ffmpeg_path,
                            input,
                            output,
                            start_secs,
                            end_secs,
                        } => trim::trim_recording(&ffmpeg_path, &input, &output, start_secs, end_secs),
                        PostProcessJob::TargetSizeMp4 {
                            ffmpeg_path,
                            input,
                            output_mp4,
                            duration_secs,
                            target_mb,
                            has_audio,
                            trim_range,
                        } => target_size::encode_target_size_mp4(
                            &ffmpeg_path,
                            &input,
                            &output_mp4,
                            duration_secs,
                            target_mb,
                            has_audio,
                            trim_range,
                        ),
                        PostProcessJob::ExportWebm {
                            ffmpeg_path,
                            input,
                            output_webm,
                            trim_range,
                        } => web_export::export_webm_vp9(
                            &ffmpeg_path,
                            &input,
                            &output_webm,
                            trim_range,
                        ),
                        PostProcessJob::ExportGif {
                            ffmpeg_path,
                            input,
                            output_gif,
                            fps,
                            max_width,
                            trim_range,
                        } => web_export::export_palette_gif(
                            &ffmpeg_path,
                            &input,
                            &output_gif,
                            fps,
                            max_width,
                            trim_range,
                        ),
                    };

                    match res {
                        Ok(output_path) => {
                            let size_bytes = std::fs::metadata(&output_path)
                                .map(|m| m.len())
                                .unwrap_or(0);
                            let _ = event_tx.send(PostProcessEvent::Completed {
                                label,
                                output_path,
                                size_bytes,
                            });
                        }
                        Err(e) => {
                            error!(%label, "Post-process job failed: {e:#}");
                            let _ = event_tx.send(PostProcessEvent::Failed {
                                label,
                                error: e.to_string(),
                            });
                        }
                    }
                }
            });

        Self { job_tx, event_rx }
    }

    pub fn submit(&self, job: PostProcessJob) {
        let _ = self.job_tx.send(job);
    }

    pub fn poll_events(&self) -> Vec<PostProcessEvent> {
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            events.push(ev);
        }
        events
    }
}

/// Derives a suffixed output path next to `input` (e.g., `clip.mkv` -> `clip_10MB.mp4`).
pub fn derived_output_path(input: &std::path::Path, suffix: &str, ext: &str) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let filename = if suffix.is_empty() {
        format!("{stem}.{ext}")
    } else {
        format!("{stem}_{suffix}.{ext}")
    };
    input.with_file_name(filename)
}
