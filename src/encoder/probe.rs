use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use tracing::{debug, info};

use crate::encoder::{DetectedEncoder, EncoderPreference, HardwareVendor, VideoCodec};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ProbeReport {
    pub ffmpeg_path: PathBuf,
    pub ffprobe_path: Option<PathBuf>,
    pub ffmpeg_version: String,
    pub available: Vec<DetectedEncoder>,
}

impl ProbeReport {
    /// Picks the best encoder for the requested codec and user preference.
    pub fn select_encoder(
        &self,
        codec: VideoCodec,
        pref: EncoderPreference,
    ) -> Option<&DetectedEncoder> {
        let matching: Vec<&DetectedEncoder> = self
            .available
            .iter()
            .filter(|e| e.codec == codec)
            .collect();

        match pref {
            EncoderPreference::Auto => {
                // Prefer hardware encoders in NVENC -> QSV -> AMF order, then software.
                matching
                    .iter()
                    .find(|e| e.vendor == Some(HardwareVendor::Nvenc))
                    .or_else(|| matching.iter().find(|e| e.vendor == Some(HardwareVendor::Qsv)))
                    .or_else(|| matching.iter().find(|e| e.vendor == Some(HardwareVendor::Amf)))
                    .or_else(|| matching.iter().find(|e| e.vendor.is_none()))
                    .copied()
            }
            EncoderPreference::Hardware(vendor) => matching
                .iter()
                .find(|e| e.vendor == Some(vendor))
                .or_else(|| matching.iter().find(|e| e.vendor.is_none()))
                .copied(),
            EncoderPreference::Software => matching
                .iter()
                .find(|e| e.vendor.is_none())
                .or_else(|| matching.first())
                .copied(),
        }
    }
}

/// Resolves `ffmpeg.exe` (or `ffmpeg` on non-Windows), checking next to
/// `std::env::current_exe()` first before falling back to `PATH`.
pub fn resolve_ffmpeg_path() -> Result<PathBuf> {
    resolve_binary("ffmpeg")
        .ok_or_else(|| anyhow!("ffmpeg not found next to executable or on PATH"))
}

pub fn resolve_ffprobe_path() -> Option<PathBuf> {
    resolve_binary("ffprobe")
}

fn resolve_binary(base_name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{base_name}.exe")
    } else {
        base_name.to_string()
    };

    // 1. Check sibling of current_exe() first.
    if let Ok(current_exe) = env::current_exe() {
        if let Some(exe_dir) = current_exe.parent() {
            let candidate = exe_dir.join(&exe_name);
            if candidate.is_file() {
                debug!(path = %candidate.display(), "Resolved binary next to current_exe");
                return Some(candidate);
            }
        }
    }

    // 2. Fall back to PATH.
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                debug!(path = %candidate.display(), "Resolved binary from PATH");
                return Some(candidate);
            }
        }
    }

    // 3. Windows convenience fallback: WinGet Links & Packages folders (in case the
    //    current process inherited PATH from before `winget install Gyan.FFmpeg`).
    #[cfg(windows)]
    if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
        let winget_root = PathBuf::from(local_app_data)
            .join("Microsoft")
            .join("WinGet");
        let winget_link = winget_root.join("Links").join(&exe_name);
        if winget_link.is_file() {
            debug!(path = %winget_link.display(), "Resolved binary from WinGet Links");
            return Some(winget_link);
        }
        let packages_dir = winget_root.join("Packages");
        if let Ok(pkgs) = std::fs::read_dir(&packages_dir) {
            for pkg in pkgs.flatten() {
                let pkg_name = pkg.file_name().to_string_lossy().to_ascii_lowercase();
                if !pkg_name.contains("ffmpeg") {
                    continue;
                }
                if let Ok(subs) = std::fs::read_dir(pkg.path()) {
                    for sub in subs.flatten() {
                        let candidate = sub.path().join("bin").join(&exe_name);
                        if candidate.is_file() {
                            debug!(path = %candidate.display(), "Resolved binary from WinGet Packages");
                            return Some(candidate);
                        }
                    }
                }
            }
        }
    }

    None
}

/// Probes FFmpeg version and tests which hardware/software video encoders actually
/// initialize on this machine.
pub fn probe_encoders() -> Result<ProbeReport> {
    let ffmpeg_path = resolve_ffmpeg_path()?;
    let ffprobe_path = resolve_ffprobe_path();

    let version_out = hidden_command(&ffmpeg_path)
        .args(["-hide_banner", "-version"])
        .output()
        .with_context(|| format!("failed to execute {}", ffmpeg_path.display()))?;
    let version_str = String::from_utf8_lossy(&version_out.stdout)
        .lines()
        .next()
        .unwrap_or("ffmpeg (unknown version)")
        .to_string();

    let enc_out = hidden_command(&ffmpeg_path)
        .args(["-hide_banner", "-encoders"])
        .output()
        .context("failed to query ffmpeg encoders")?;
    let encoders_text = String::from_utf8_lossy(&enc_out.stdout);

    let candidates: &[(&str, VideoCodec, Option<HardwareVendor>, &str)] = &[
        ("h264_nvenc", VideoCodec::H264, Some(HardwareVendor::Nvenc), "NVIDIA NVENC H.264"),
        ("hevc_nvenc", VideoCodec::Hevc, Some(HardwareVendor::Nvenc), "NVIDIA NVENC HEVC"),
        ("h264_qsv", VideoCodec::H264, Some(HardwareVendor::Qsv), "Intel QuickSync H.264"),
        ("hevc_qsv", VideoCodec::Hevc, Some(HardwareVendor::Qsv), "Intel QuickSync HEVC"),
        ("h264_amf", VideoCodec::H264, Some(HardwareVendor::Amf), "AMD AMF H.264"),
        ("hevc_amf", VideoCodec::Hevc, Some(HardwareVendor::Amf), "AMD AMF HEVC"),
        ("libx264", VideoCodec::H264, None, "Software x264 H.264"),
        ("libx265", VideoCodec::Hevc, None, "Software x265 HEVC"),
    ];

    let mut available = Vec::new();
    for &(name, codec, vendor, desc) in candidates {
        if !encoders_text.contains(name) {
            continue;
        }
        // Hardware encoders may be compiled into FFmpeg without matching GPU/driver support,
        // so run a quick 1-frame smoke test to verify real hardware availability.
        let usable = if vendor.is_some() {
            smoke_test_encoder(&ffmpeg_path, name)
        } else {
            true
        };
        if usable {
            info!(encoder = name, "Detected usable video encoder");
            available.push(DetectedEncoder {
                name: name.to_string(),
                codec,
                vendor,
                description: desc.to_string(),
            });
        } else {
            debug!(encoder = name, "Hardware encoder listed but unavailable on this GPU");
        }
    }

    if available.is_empty() {
        return Err(anyhow!(
            "No supported H.264/HEVC video encoders found in {}",
            ffmpeg_path.display()
        ));
    }

    Ok(ProbeReport {
        ffmpeg_path,
        ffprobe_path,
        ffmpeg_version: version_str,
        available,
    })
}

fn smoke_test_encoder(ffmpeg_path: &Path, encoder_name: &str) -> bool {
    let status = hidden_command(ffmpeg_path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:r=30:d=0.05",
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            encoder_name,
            "-f",
            "null",
            "-",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    matches!(status, Ok(s) if s.success())
}

pub(crate) fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}
