use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Context, Result};
use tracing::info;

use crate::encoder::probe::hidden_command;

static PALETTE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Exports a lightweight VP9 + Opus `.webm` clip (optionally trimmed).
pub fn export_webm_vp9(
    ffmpeg_path: &Path,
    input: &Path,
    output_webm: &Path,
    trim_range: Option<(f64, f64)>,
) -> Result<PathBuf> {
    let mut cmd = hidden_command(ffmpeg_path);
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if let Some((s, _)) = trim_range {
        if s > 0.01 {
            cmd.args(["-ss", &format!("{s:.3}")]);
        }
    }
    cmd.arg("-i").arg(input);
    if let Some((s, e)) = trim_range {
        cmd.args(["-t", &format!("{:.3}", (e - s).max(0.1))]);
    }
    cmd.args([
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-c:v",
        "libvpx-vp9",
        "-crf",
        "32",
        "-b:v",
        "0",
        "-row-mt",
        "1",
        "-deadline",
        "good",
        "-cpu-used",
        "4",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "libopus",
        "-b:a",
        "128k",
    ]);
    cmd.arg(output_webm);

    let out = cmd.output().context("failed to run ffmpeg for WebM VP9 export")?;
    if !out.status.success() {
        return Err(anyhow!(
            "WebM VP9 export failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    info!(output = %output_webm.display(), "Exported VP9 WebM");
    Ok(output_webm.to_path_buf())
}

/// Exports a 2-pass palette-optimized `.gif` (`palettegen` + `paletteuse`)
/// for crisp, compact demos and documentation.
pub fn export_palette_gif(
    ffmpeg_path: &Path,
    input: &Path,
    output_gif: &Path,
    fps: u32,
    max_width: u32,
    trim_range: Option<(f64, f64)>,
) -> Result<PathBuf> {
    let palette_path = std::env::temp_dir().join(format!(
        "capstan_palette_{}_{}.png",
        std::process::id(),
        PALETTE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let vf_base = format!(
        "fps={},scale='min({},iw)':-1:flags=lanczos",
        fps.clamp(5, 30),
        max_width.clamp(240, 1920)
    );

    // Pass 1: generate optimal 256-color palette
    let mut pass1 = hidden_command(ffmpeg_path);
    pass1.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if let Some((s, _)) = trim_range {
        if s > 0.01 {
            pass1.args(["-ss", &format!("{s:.3}")]);
        }
    }
    pass1.arg("-i").arg(input);
    if let Some((s, e)) = trim_range {
        pass1.args(["-t", &format!("{:.3}", (e - s).max(0.1))]);
    }
    pass1
        .args(["-vf", &format!("{vf_base},palettegen=stats_mode=diff")])
        .arg(&palette_path);

    let out1 = pass1.output().context("failed to generate GIF palette")?;
    if !out1.status.success() {
        let _ = std::fs::remove_file(&palette_path);
        return Err(anyhow!(
            "GIF palettegen failed: {}",
            String::from_utf8_lossy(&out1.stderr)
        ));
    }

    // Pass 2: apply palette with Bayer dithering
    let filter_complex =
        format!("[0:v]{vf_base}[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle");

    let mut pass2 = hidden_command(ffmpeg_path);
    pass2.args(["-hide_banner", "-loglevel", "error", "-y"]);
    if let Some((s, _)) = trim_range {
        if s > 0.01 {
            pass2.args(["-ss", &format!("{s:.3}")]);
        }
    }
    pass2.arg("-i").arg(input);
    if let Some((s, e)) = trim_range {
        pass2.args(["-t", &format!("{:.3}", (e - s).max(0.1))]);
    }
    pass2
        .arg("-i")
        .arg(&palette_path)
        .args(["-lavfi", &filter_complex, "-loop", "0"])
        .arg(output_gif);

    let out2 = pass2.output().context("failed to encode palette GIF")?;
    let _ = std::fs::remove_file(&palette_path);

    if !out2.status.success() {
        return Err(anyhow!(
            "GIF paletteuse failed: {}",
            String::from_utf8_lossy(&out2.stderr)
        ));
    }

    info!(output = %output_gif.display(), fps, max_width, "Exported palette-optimized GIF");
    Ok(output_gif.to_path_buf())
}
