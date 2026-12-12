use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use tracing::info;

use crate::encoder::probe::hidden_command;

/// Trims `[start_secs, end_secs]` from an input recording into `output_path`.
///
/// Uses frame-accurate re-encoding with fast H.264 preset (or stream copy when
/// `start_secs == 0.0` and container matches) so dead air at the start/end is
/// snipped cleanly without keyframe snap artifacts.
pub fn trim_recording(
    ffmpeg_path: &Path,
    input: &Path,
    output_path: &Path,
    start_secs: f64,
    end_secs: f64,
) -> Result<PathBuf> {
    let duration = (end_secs - start_secs).max(0.1);
    let mut cmd = hidden_command(ffmpeg_path);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);

    if start_secs > 0.01 {
        cmd.args(["-ss", &format!("{start_secs:.3}")]);
    }

    cmd.arg("-i").arg(input);
    cmd.args([
        "-t",
        &format!("{duration:.3}"),
        "-map",
        "0:v:0",
        "-map",
        "0:a?",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "19",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
    ]);

    if output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        cmd.args(["-movflags", "+faststart"]);
    }

    cmd.arg(output_path);

    let output = cmd
        .output()
        .context("failed to execute ffmpeg for quick-trim")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("Quick-trim failed: {stderr}"));
    }

    info!(
        input = %input.display(),
        output = %output_path.display(),
        start_secs,
        end_secs,
        "Trimmed recording"
    );
    Ok(output_path.to_path_buf())
}
