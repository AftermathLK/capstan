use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use anyhow::Result;
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

pub mod mixer;
#[cfg(windows)]
pub mod wasapi_win;

/// Canonical internal audio bus format: 48 kHz, 2-channel interleaved f32le.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSourceKind {
    SystemLoopback,
    Microphone,
}

/// Chunk of canonical 48 kHz stereo interleaved f32 samples.
#[derive(Debug)]
pub struct AudioChunk {
    pub samples: Vec<f32>,
}

/// Lock-free real-time gain, mute, and peak VU metering shared between the
/// audio mixer thread and the UI thread.
#[derive(Debug)]
pub struct AudioChannelControls {
    volume_bits: AtomicU32,
    muted: AtomicBool,
    peak_bits: AtomicU32,
}

impl AudioChannelControls {
    pub fn new(volume: f32, muted: bool) -> Self {
        Self {
            volume_bits: AtomicU32::new(volume.clamp(0.0, 2.0).to_bits()),
            muted: AtomicBool::new(muted),
            peak_bits: AtomicU32::new(0.0f32.to_bits()),
        }
    }

    #[inline]
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    #[inline]
    pub fn peak_level(&self) -> f32 {
        f32::from_bits(self.peak_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_peak_level(&self, peak: f32) {
        self.peak_bits
            .store(peak.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

/// Shared controls for both System Audio and Microphone during recording.
#[derive(Debug)]
pub struct AudioControls {
    pub system: AudioChannelControls,
    pub mic: AudioChannelControls,
}

impl AudioControls {
    pub fn new(sys_vol: f32, sys_muted: bool, mic_vol: f32, mic_muted: bool) -> Arc<Self> {
        Arc::new(Self {
            system: AudioChannelControls::new(sys_vol, sys_muted),
            mic: AudioChannelControls::new(mic_vol, mic_muted),
        })
    }
}

#[derive(Debug, Clone)]
pub struct AudioRecordingPlan {
    pub system_enabled: bool,
    pub system_device_id: Option<String>,
    pub mic_enabled: bool,
    pub mic_device_id: Option<String>,
    /// When true, records Track 0 = Mixed Stereo plus separate System / Mic tracks.
    pub multi_track: bool,
}

impl AudioRecordingPlan {
    pub fn any_enabled(&self) -> bool {
        self.system_enabled || self.mic_enabled
    }

    /// Returns the ordered list of output audio track labels to mux into the container.
    pub fn track_labels(&self) -> Vec<String> {
        if !self.any_enabled() {
            return Vec::new();
        }
        let mut labels = vec!["Mixed Audio".to_string()];
        if self.multi_track {
            if self.system_enabled {
                labels.push("System Audio".to_string());
            }
            if self.mic_enabled {
                labels.push("Microphone".to_string());
            }
        }
        labels
    }
}

pub trait AudioCaptureStream: Send {
    fn stop(self: Box<Self>);
}

pub trait AudioBackend: Send + Sync {
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>>;
    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>>;
    fn start_stream(
        &self,
        kind: AudioSourceKind,
        device_id: Option<&str>,
        chunk_tx: Sender<AudioChunk>,
    ) -> Result<Box<dyn AudioCaptureStream>>;
}

pub fn default_backend() -> Box<dyn AudioBackend> {
    #[cfg(windows)]
    {
        Box::new(wasapi_win::WasapiAudioBackend)
    }
    #[cfg(not(windows))]
    {
        compile_error!("Only Windows WASAPI audio backend is implemented so far")
    }
}
