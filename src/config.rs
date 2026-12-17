use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use directories::UserDirs;
use serde::{Deserialize, Serialize};

use crate::audio::AudioRecordingPlan;
use crate::capture::CropRect;
use crate::encoder::{EncoderPreference, VideoCodec};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub output_dir: PathBuf,
    pub fps: u32,
    pub codec: VideoCodec,
    pub encoder_preference: EncoderPreference,
    pub capture_cursor: bool,
    pub cursor_halo: bool,
    pub click_ripples: bool,
    pub countdown_enabled: bool,
    pub hide_dock_on_record: bool,
    pub exclude_dock_from_capture: bool,
    /// Logical window sizes, kept separately so opening Settings never resizes the dock.
    pub dock_size: [f32; 2],
    pub settings_size: [f32; 2],
    pub auto_remux_mp4: bool,
    /// Auto-stop failsafe in active recording minutes (0 = disabled / unlimited).
    pub max_recording_minutes: u32,
    pub hotkey_start_stop: String,
    pub hotkey_pause: String,
    pub hotkey_region: String,
    pub default_crop: CropRect,
    // Audio settings (Milestone 2)
    pub capture_system_audio: bool,
    pub system_device_id: Option<String>,
    pub system_volume: f32,
    pub system_muted: bool,
    pub capture_mic: bool,
    pub mic_device_id: Option<String>,
    pub mic_volume: f32,
    pub mic_muted: bool,
    pub multi_track_audio: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let output_dir = UserDirs::new()
            .and_then(|u| u.video_dir().map(|p| p.join("Capstan")))
            .unwrap_or_else(|| PathBuf::from("recordings"));

        Self {
            output_dir,
            fps: 60,
            codec: VideoCodec::H264,
            encoder_preference: EncoderPreference::Auto,
            capture_cursor: true,
            cursor_halo: false,
            click_ripples: true,
            countdown_enabled: true,
            hide_dock_on_record: false,
            exclude_dock_from_capture: true,
            dock_size: [52.0, 368.0],
            settings_size: [448.0, 468.0],
            auto_remux_mp4: true,
            max_recording_minutes: 30,
            hotkey_start_stop: "Ctrl+Shift+R".to_string(),
            hotkey_pause: "Ctrl+Shift+P".to_string(),
            hotkey_region: "Ctrl+Shift+S".to_string(),
            default_crop: CropRect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            capture_system_audio: true,
            system_device_id: None,
            system_volume: 1.0,
            system_muted: false,
            capture_mic: false,
            mic_device_id: None,
            mic_volume: 1.0,
            mic_muted: false,
            multi_track_audio: true,
        }
    }
}

impl AppConfig {
    pub fn max_recording_duration(&self) -> Option<Duration> {
        if self.max_recording_minutes == 0 {
            None
        } else {
            Some(Duration::from_secs(
                u64::from(self.max_recording_minutes) * 60,
            ))
        }
    }

    pub fn audio_plan(&self) -> AudioRecordingPlan {
        AudioRecordingPlan {
            system_enabled: self.capture_system_audio,
            system_device_id: self.system_device_id.clone(),
            mic_enabled: self.capture_mic,
            mic_device_id: self.mic_device_id.clone(),
            multi_track: self.multi_track_audio,
        }
    }

    pub fn config_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("io", "capstan", "Capstan")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    pub fn load_or_default() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(raw) => toml::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create config dir {}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self).context("failed to serialize config")?;
        fs::write(&path, body)
            .with_context(|| format!("failed to write config to {}", path.display()))?;
        Ok(())
    }

    pub fn next_output_path(&self) -> Result<PathBuf> {
        fs::create_dir_all(&self.output_dir).with_context(|| {
            format!(
                "failed to create output directory {}",
                self.output_dir.display()
            )
        })?;
        let ts = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        self.available_output_path(&ts)
    }

    fn available_output_path(&self, timestamp: &str) -> Result<PathBuf> {
        // Two quick starts can share a timestamp. Our FFmpeg commands allow overwrites,
        // so check both the recording and its automatic MP4 copy.
        let stem = format!("Capstan_{timestamp}");
        let mut path = self.output_dir.join(format!("{stem}.mkv"));
        let mut suffix = 2;
        while path.try_exists()? || path.with_extension("mp4").try_exists()? {
            path = self.output_dir.join(format!("{stem}_{suffix}.mkv"));
            suffix += 1;
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_restarts_do_not_reuse_recordings_or_mp4_copies() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("capstan-names-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let cfg = AppConfig {
            output_dir: dir.clone(),
            ..AppConfig::default()
        };
        let mkv = cfg.available_output_path("test")?;
        fs::write(&mkv, b"first")?;
        let mp4 = cfg.available_output_path("test")?.with_extension("mp4");
        fs::write(&mp4, b"second")?;
        let next = cfg.available_output_path("test")?;
        fs::remove_file(mkv)?;
        fs::remove_file(mp4)?;
        fs::remove_dir(&dir)?;
        assert_eq!(next, dir.join("Capstan_test_3.mkv"));
        Ok(())
    }

    #[test]
    fn max_recording_duration_respects_zero_and_minutes() {
        let mut cfg = AppConfig::default();
        assert_eq!(
            cfg.max_recording_duration(),
            Some(Duration::from_secs(30 * 60))
        );
        cfg.max_recording_minutes = 0;
        assert_eq!(cfg.max_recording_duration(), None);
        cfg.max_recording_minutes = 45;
        assert_eq!(
            cfg.max_recording_duration(),
            Some(Duration::from_secs(45 * 60))
        );
    }
}
