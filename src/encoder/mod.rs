use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::Receiver;
use serde::{Deserialize, Serialize};

use crate::capture::{FrameBufferPool, RawVideoFrame};
use crate::clock::RecordingClock;

pub mod ffmpeg;
pub mod probe;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC (H.265)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareVendor {
    Nvenc,
    Qsv,
    Amf,
}

impl HardwareVendor {
    pub fn label(self) -> &'static str {
        match self {
            HardwareVendor::Nvenc => "NVIDIA NVENC",
            HardwareVendor::Qsv => "Intel QuickSync",
            HardwareVendor::Amf => "AMD AMF",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderPreference {
    Auto,
    Hardware(HardwareVendor),
    Software,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DetectedEncoder {
    pub name: String,
    pub codec: VideoCodec,
    pub vendor: Option<HardwareVendor>,
    pub description: String,
}

impl DetectedEncoder {
    pub fn display_label(&self) -> String {
        match self.vendor {
            Some(v) => format!("{} ({} - {})", self.name, self.codec.label(), v.label()),
            None => format!("{} ({} - Software)", self.name, self.codec.label()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioTrackSpec {
    pub label: String,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct EncoderConfig {
    pub ffmpeg_path: PathBuf,
    pub output_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub encoder_name: String,
    pub audio_tracks: Vec<AudioTrackSpec>,
}

#[derive(Debug, Clone)]
pub struct EncoderSummary {
    pub output_path: PathBuf,
    pub frames_encoded: u64,
    pub active_duration: Duration,
    pub file_size_bytes: u64,
}

pub trait EncoderSession: Send {
    fn finish(self: Box<Self>) -> Result<EncoderSummary>;
}

pub trait EncoderBackend: Send + Sync {
    fn start(
        &self,
        config: EncoderConfig,
        video_rx: Receiver<RawVideoFrame>,
        frame_pool: FrameBufferPool,
        audio_rxs: Vec<Receiver<Vec<u8>>>,
        clock: Arc<RecordingClock>,
    ) -> Result<Box<dyn EncoderSession>>;
}
