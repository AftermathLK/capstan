use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::Sender;
use tracing::{debug, info, warn};
use wasapi::{
    get_default_device, initialize_mta, DeviceCollection, Direction, SampleType, StreamMode,
    WaveFormat,
};

use crate::audio::{
    AudioBackend, AudioCaptureStream, AudioChunk, AudioDeviceInfo, AudioSourceKind,
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE,
};

pub struct WasapiAudioBackend;

impl AudioBackend for WasapiAudioBackend {
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        enumerate_devices(&Direction::Render)
    }

    fn list_input_devices(&self) -> Result<Vec<AudioDeviceInfo>> {
        enumerate_devices(&Direction::Capture)
    }

    fn start_stream(
        &self,
        kind: AudioSourceKind,
        device_id: Option<&str>,
        chunk_tx: Sender<AudioChunk>,
    ) -> Result<Box<dyn AudioCaptureStream>> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let device_id_owned = device_id.map(ToOwned::to_owned);

        // Use a rendezvous channel so we report initialization errors synchronously.
        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<String>>(1);

        let thread_name = match kind {
            AudioSourceKind::SystemLoopback => "capstan-wasapi-loopback",
            AudioSourceKind::Microphone => "capstan-wasapi-mic",
        };

        let worker = thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                run_wasapi_capture_thread(kind, device_id_owned, chunk_tx, stop_clone, init_tx);
            })
            .context("failed to spawn WASAPI capture thread")?;

        match init_rx.recv() {
            Ok(Ok(device_name)) => {
                info!(?kind, device = %device_name, "WASAPI audio stream started");
                Ok(Box::new(WasapiStreamHandle {
                    stop_flag,
                    worker: Some(worker),
                }))
            }
            Ok(Err(e)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = worker.join();
                Err(e)
            }
            Err(_) => Err(anyhow!("WASAPI capture thread exited during initialization")),
        }
    }
}

struct WasapiStreamHandle {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AudioCaptureStream for WasapiStreamHandle {
    fn stop(mut self: Box<Self>) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn enumerate_devices(direction: &Direction) -> Result<Vec<AudioDeviceInfo>> {
    // Run WASAPI enumeration on a short-lived MTA worker thread so we never
    // initialize COM as MTA on the UI main thread (which requires STA for
    // Win32 shell / system tray / drag-and-drop APIs).
    let dir = *direction;
    thread::Builder::new()
        .name("capstan-wasapi-enum".into())
        .spawn(move || enumerate_devices_on_mta_thread(&dir))
        .context("failed to spawn WASAPI enumeration thread")?
        .join()
        .map_err(|_| anyhow!("WASAPI enumeration thread panicked"))?
}

fn enumerate_devices_on_mta_thread(direction: &Direction) -> Result<Vec<AudioDeviceInfo>> {
    let _ = initialize_mta();

    let default_id = get_default_device(direction)
        .ok()
        .and_then(|d| d.get_id().ok());

    let collection = DeviceCollection::new(direction)
        .map_err(|e| anyhow!("WASAPI DeviceCollection::new failed: {e}"))?;

    let count = collection
        .get_nbr_devices()
        .map_err(|e| anyhow!("WASAPI get_nbr_devices failed: {e}"))?;

    let mut devices = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(dev) = collection.get_device_at_index(idx) else {
            continue;
        };
        let Ok(id) = dev.get_id() else {
            continue;
        };
        let name = dev
            .get_friendlyname()
            .unwrap_or_else(|_| format!("Audio Device {}", idx + 1));
        let is_default = default_id.as_deref() == Some(id.as_str());
        devices.push(AudioDeviceInfo {
            id,
            name,
            is_default,
        });
    }

    // Put the default device first for convenience.
    devices.sort_by_key(|d| (!d.is_default, d.name.clone()));
    Ok(devices)
}

fn find_device_by_id(direction: &Direction, target_id: &str) -> Option<wasapi::Device> {
    let collection = DeviceCollection::new(direction).ok()?;
    let count = collection.get_nbr_devices().ok()?;
    for idx in 0..count {
        if let Ok(dev) = collection.get_device_at_index(idx) {
            if dev.get_id().ok().as_deref() == Some(target_id) {
                return Some(dev);
            }
        }
    }
    None
}

fn run_wasapi_capture_thread(
    kind: AudioSourceKind,
    device_id: Option<String>,
    chunk_tx: Sender<AudioChunk>,
    stop_flag: Arc<AtomicBool>,
    init_tx: Sender<Result<String>>,
) {
    let _ = initialize_mta();

    let setup = (|| -> Result<(String, wasapi::AudioClient, wasapi::AudioCaptureClient, wasapi::Handle, usize)> {
        let endpoint_dir = match kind {
            AudioSourceKind::SystemLoopback => Direction::Render,
            AudioSourceKind::Microphone => Direction::Capture,
        };

        let device = match device_id.as_deref() {
            Some(id) if !id.is_empty() => find_device_by_id(&endpoint_dir, id)
                .or_else(|| get_default_device(&endpoint_dir).ok())
                .ok_or_else(|| anyhow!("failed to open WASAPI device {id}"))?,
            _ => get_default_device(&endpoint_dir)
                .map_err(|e| anyhow!("failed to open default WASAPI device: {e}"))?,
        };

        let friendly_name = device
            .get_friendlyname()
            .unwrap_or_else(|_| "Default Audio Device".to_string());

        let mut audio_client = device
            .get_iaudioclient()
            .map_err(|e| anyhow!("WASAPI get_iaudioclient failed: {e}"))?;

        let desired_format = WaveFormat::new(
            32,
            32,
            &SampleType::Float,
            AUDIO_SAMPLE_RATE as usize,
            AUDIO_CHANNELS as usize,
            None,
        );

        let block_align = desired_format.get_blockalign() as usize;
        let (_def_time, min_time) = audio_client
            .get_device_period()
            .unwrap_or((100_000, 100_000));

        // Passing Direction::Capture on a Render device automatically enables
        // WASAPI Loopback; autoconvert=true lets Windows handle resampling and
        // channel downmixing into our canonical 48 kHz stereo f32 bus.
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: min_time.max(200_000),
        };

        audio_client
            .initialize_client(&desired_format, &Direction::Capture, &mode)
            .map_err(|e| anyhow!("WASAPI initialize_client failed for {friendly_name}: {e}"))?;

        let h_event = audio_client
            .set_get_eventhandle()
            .map_err(|e| anyhow!("WASAPI set_get_eventhandle failed: {e}"))?;

        let capture_client = audio_client
            .get_audiocaptureclient()
            .map_err(|e| anyhow!("WASAPI get_audiocaptureclient failed: {e}"))?;

        audio_client
            .start_stream()
            .map_err(|e| anyhow!("WASAPI start_stream failed: {e}"))?;

        Ok((friendly_name, audio_client, capture_client, h_event, block_align))
    })();

    let (friendly_name, audio_client, capture_client, h_event, block_align) = match setup {
        Ok(parts) => {
            let _ = init_tx.send(Ok(parts.0.clone()));
            parts
        }
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let mut byte_queue: VecDeque<u8> = VecDeque::with_capacity(block_align * 2048);

    while !stop_flag.load(Ordering::Acquire) {
        // 50ms timeout ensures prompt shutdown even when WASAPI loopback is silent.
        let _ = h_event.wait_for_event(50);
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        loop {
            match capture_client.get_next_packet_size() {
                Ok(Some(0)) | Ok(None) => break,
                Ok(Some(_)) => {
                    if let Err(e) = capture_client.read_from_device_to_deque(&mut byte_queue) {
                        warn!(device = %friendly_name, "WASAPI read error: {e}");
                        break;
                    }
                }
                Err(e) => {
                    warn!(device = %friendly_name, "WASAPI packet size error: {e}");
                    break;
                }
            }
        }

        let complete_bytes = byte_queue.len() - (byte_queue.len() % 4);
        if complete_bytes >= 4 {
            let mut samples = Vec::with_capacity(complete_bytes / 4);
            for _ in 0..(complete_bytes / 4) {
                let b0 = byte_queue.pop_front().unwrap_or(0);
                let b1 = byte_queue.pop_front().unwrap_or(0);
                let b2 = byte_queue.pop_front().unwrap_or(0);
                let b3 = byte_queue.pop_front().unwrap_or(0);
                samples.push(f32::from_le_bytes([b0, b1, b2, b3]));
            }

            if chunk_tx.try_send(AudioChunk { samples }).is_err() {
                // Bounded channel full or disconnected; drop rather than stall WASAPI.
            }
        }
    }

    let _ = audio_client.stop_stream();
    debug!(?kind, device = %friendly_name, "WASAPI capture stream stopped");
}
