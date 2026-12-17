#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod capture;
mod clock;
mod config;
mod encoder;
mod postprocess;
mod ui;

use std::path::PathBuf;

use anyhow::Result;
use eframe::egui;
use tracing_subscriber::EnvFilter;

use crate::capture::CropRect;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Optional headless verification mode:
    //   capstan --self-test [--duration 2] [--output file.mkv] [--crop x,y,w,h] [--with-audio] [--pause-test]
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-test") {
        let mut duration_secs = 2u64;
        let mut output = PathBuf::from("self_test_capture.mkv");
        let mut crop: Option<CropRect> = None;
        let mut with_audio = false;
        let mut pause_test = false;
        let mut test_postprocess = false;

        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--self-test" => {}
                "--with-audio" => with_audio = true,
                "--pause-test" => pause_test = true,
                "--test-postprocess" => test_postprocess = true,
                "--duration" if i + 1 < args.len() => {
                    i += 1;
                    duration_secs = args[i].parse().unwrap_or(2);
                }
                "--output" if i + 1 < args.len() => {
                    i += 1;
                    output = PathBuf::from(&args[i]);
                }
                "--crop" if i + 1 < args.len() => {
                    i += 1;
                    let parts: Vec<u32> = args[i]
                        .split(',')
                        .filter_map(|p| p.trim().parse().ok())
                        .collect();
                    if parts.len() == 4 {
                        crop = Some(CropRect {
                            x: parts[0],
                            y: parts[1],
                            width: parts[2],
                            height: parts[3],
                        });
                    }
                }
                _ => {}
            }
            i += 1;
        }

        return app::run_self_test(
            duration_secs,
            crop,
            output,
            with_audio,
            pause_test,
            test_postprocess,
        );
    }

    let config = config::AppConfig::load_or_default();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("Capstan")
            .with_icon(ui::icon::window_icon())
            .with_decorations(false)
            .with_always_on_top()
            // Native border resizing enforces Windows' minimum tracking width.
            // The dock handles its own bottom-left grip, even at widths under 136 px.
            .with_resizable(false)
            .with_maximize_button(false)
            .with_inner_size(ui::layout::window_size(&config, false)),
        ..Default::default()
    };

    eframe::run_native(
        "Capstan",
        options,
        Box::new(move |cc| Ok(Box::new(ui::CapstanApp::new(cc, config)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}
