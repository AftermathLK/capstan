use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use tracing::info;

use crate::encoder::probe::hidden_command;

/// Fast stream-copy remux from crash-safe `.mkv` to `.mp4` (preserving all video
/// and multi-track AAC audio streams with `+faststart` for instant playback).
pub fn remux_mkv_to_mp4(ffmpeg_path: &Path, input_mkv: &Path, output_mp4: &Path) -> Result<PathBuf> {
    let output = hidden_command(ffmpeg_path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
        ])
        .arg(input_mkv)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a?",
            "-c",
            "copy",
            "-movflags",
            "+faststart",
        ])
        .arg(output_mp4)
        .output()
        .context("failed to run ffmpeg for MKV -> MP4 remux")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("MKV -> MP4 remux failed: {stderr}"));
    }

    info!(
        input = %input_mkv.display(),
        output = %output_mp4.display(),
        "Remuxed MKV to MP4"
    );
    Ok(output_mp4.to_path_buf())
}
