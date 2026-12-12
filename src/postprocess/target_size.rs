use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, Context, Result};
use tracing::info;

use crate::encoder::probe::hidden_command;

static PASSLOG_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetSizePlan {
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    pub max_height: Option<u32>,
}

/// Calculates video/audio bitrates and optional resolution downscaling so a
/// 2-pass H.264 encode fits safely under `target_mb` (with a 6% muxing margin).
pub fn calculate_target_size_plan(
    duration_secs: f64,
    target_mb: f64,
    has_audio: bool,
) -> TargetSizePlan {
    let safe_duration = duration_secs.max(0.5);
    let safe_mb = target_mb.max(0.5);

    // Reserve 6% overhead for MP4 container atoms + VBV overshoot margin.
    let target_bits = safe_mb * 1024.0 * 1024.0 * 8.0 * 0.94;
    let total_kbps = (target_bits / (safe_duration * 1000.0)).max(160.0);

    let audio_kbps = if !has_audio {
        0.0
    } else if total_kbps >= 900.0 {
        128.0
    } else if total_kbps >= 450.0 {
        96.0
    } else {
        64.0
    };

    let video_kbps = (total_kbps - audio_kbps).max(120.0);

    // Step down resolution for tight bitrate budgets so text/UI stays crisp.
    let max_height = if video_kbps < 350.0 {
        Some(480)
    } else if video_kbps < 850.0 {
        Some(720)
    } else {
        None
    };

    TargetSizePlan {
        video_bitrate_kbps: video_kbps.round() as u32,
        audio_bitrate_kbps: audio_kbps.round() as u32,
        max_height,
    }
}

/// Runs a 2-pass H.264 MP4 encode sized to fit under `target_mb`, optionally
/// trimming `[trim_start, trim_end]` in the same pass.
#[allow(clippy::too_many_arguments)]
pub fn encode_target_size_mp4(
    ffmpeg_path: &Path,
    input: &Path,
    output_mp4: &Path,
    duration_secs: f64,
    target_mb: f64,
    has_audio: bool,
    trim_range: Option<(f64, f64)>,
) -> Result<PathBuf> {
    let effective_duration = match trim_range {
        Some((s, e)) => (e - s).max(0.5),
        None => duration_secs.max(0.5),
    };
    let plan = calculate_target_size_plan(effective_duration, target_mb, has_audio);

    let passlog_prefix = std::env::temp_dir().join(format!(
        "capstan_2pass_{}_{}",
        std::process::id(),
        PASSLOG_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let passlog_str = passlog_prefix.to_string_lossy().to_string();

    let vbitrate = format!("{}k", plan.video_bitrate_kbps);
    let maxrate = format!("{}k", (plan.video_bitrate_kbps as f64 * 1.15).round() as u32);
    let bufsize = format!("{}k", plan.video_bitrate_kbps * 2);

    let scale_filter = plan
        .max_height
        .map(|h| format!("scale=-2:'min({h},ih)'"));

    let null_sink = if cfg!(windows) { "NUL" } else { "/dev/null" };

    // Pass 1 (analysis only, no audio needed)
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
    if let Some(vf) = &scale_filter {
        pass1.args(["-vf", vf]);
    }
    pass1.args([
        "-map",
        "0:v:0",
        "-c:v",
        "libx264",
        "-preset",
        "medium",
        "-b:v",
        &vbitrate,
        "-maxrate",
        &maxrate,
        "-bufsize",
        &bufsize,
        "-pix_fmt",
        "yuv420p",
        "-pass",
        "1",
        "-passlogfile",
        &passlog_str,
        "-an",
        "-f",
        "mp4",
        null_sink,
    ]);

    let out1 = pass1.output().context("failed to run 2-pass step 1")?;
    if !out1.status.success() {
        cleanup_passlogs(&passlog_prefix);
        return Err(anyhow!(
            "Target-size pass 1 failed: {}",
            String::from_utf8_lossy(&out1.stderr)
        ));
    }

    // Pass 2 (final muxed MP4 with Mixed Audio track 0 if present)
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
    if let Some(vf) = &scale_filter {
        pass2.args(["-vf", vf]);
    }
    pass2.args([
        "-map",
        "0:v:0",
        "-map",
        "0:a:0?",
        "-c:v",
        "libx264",
        "-preset",
        "medium",
        "-b:v",
        &vbitrate,
        "-maxrate",
        &maxrate,
        "-bufsize",
        &bufsize,
        "-pix_fmt",
        "yuv420p",
        "-pass",
        "2",
        "-passlogfile",
        &passlog_str,
    ]);
    if has_audio && plan.audio_bitrate_kbps > 0 {
        pass2.args([
            "-c:a",
            "aac",
            "-b:a",
            &format!("{}k", plan.audio_bitrate_kbps),
        ]);
    } else {
        pass2.arg("-an");
    }
    pass2.args(["-movflags", "+faststart"]).arg(output_mp4);

    let out2 = pass2.output().context("failed to run 2-pass step 2")?;
    cleanup_passlogs(&passlog_prefix);

    if !out2.status.success() {
        return Err(anyhow!(
            "Target-size pass 2 failed: {}",
            String::from_utf8_lossy(&out2.stderr)
        ));
    }

    info!(
        output = %output_mp4.display(),
        target_mb,
        video_kbps = plan.video_bitrate_kbps,
        audio_kbps = plan.audio_bitrate_kbps,
        "Target file size MP4 export complete"
    );
    Ok(output_mp4.to_path_buf())
}

fn cleanup_passlogs(prefix: &Path) {
    let base = prefix.to_string_lossy();
    for suffix in ["-0.log", "-0.log.mbtree"] {
        let _ = std::fs::remove_file(format!("{base}{suffix}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_size_plan_respects_budget_and_scales_low_bitrate() {
        // 10 MB for 30 seconds -> ~2.5 Mbps video, full res
        let short_clip = calculate_target_size_plan(30.0, 10.0, true);
        assert!(short_clip.video_bitrate_kbps > 2000);
        assert_eq!(short_clip.audio_bitrate_kbps, 128);
        assert_eq!(short_clip.max_height, None);

        // 10 MB for 5 minutes (300s) -> ~250 kbps total -> downscales to 480p & 64k audio
        let long_clip = calculate_target_size_plan(300.0, 10.0, true);
        assert!(long_clip.video_bitrate_kbps < 350);
        assert_eq!(long_clip.audio_bitrate_kbps, 64);
        assert_eq!(long_clip.max_height, Some(480));
    }
}
