use std::sync::Arc;

use anyhow::{anyhow, Result};
use eframe::egui::IconData;
use image::imageops::FilterType;
use tray_icon::Icon as TrayIconImage;

use crate::ui::tray_hotkeys::TrayStatus;

const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/capstan-icon.png");

/// Loads the embedded Capstan PNG as an `egui::IconData` for the window & taskbar.
pub fn window_icon() -> Arc<IconData> {
    if let Ok(img) = image::load_from_memory(APP_ICON_PNG) {
        let resized = img.resize_exact(64, 64, FilterType::Lanczos3).to_rgba8();
        let (width, height) = resized.dimensions();
        return Arc::new(IconData {
            rgba: resized.into_raw(),
            width,
            height,
        });
    }
    Arc::new(IconData::default())
}

/// Builds a 32x32 RGBA system tray icon from the embedded Capstan PNG,
/// with a status badge dot when Recording (red) or Paused (amber).
pub fn tray_icon_for_status(status: TrayStatus) -> Result<TrayIconImage> {
    let img = image::load_from_memory(APP_ICON_PNG)
        .map_err(|e| anyhow!("failed to decode embedded icon: {e}"))?;
    let mut rgba = img.resize_exact(32, 32, FilterType::Lanczos3).to_rgba8();

    let badge_color: Option<[u8; 4]> = match status {
        TrayStatus::Idle => None,
        TrayStatus::Recording => Some([245, 55, 55, 255]),
        TrayStatus::Paused => Some([245, 195, 55, 255]),
    };

    if let Some(color) = badge_color {
        // Draw a crisp status dot in the bottom-right corner
        let cx = 25.0f32;
        let cy = 25.0f32;
        for y in 18..32u32 {
            for x in 18..32u32 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                if d <= 5.5 {
                    rgba.put_pixel(x, y, image::Rgba(color));
                } else if d <= 6.8 {
                    rgba.put_pixel(x, y, image::Rgba([16, 20, 28, 255]));
                }
            }
        }
    }

    TrayIconImage::from_rgba(rgba.into_raw(), 32, 32)
        .map_err(|e| anyhow!("TrayIconImage::from_rgba failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_icon_has_clear_corners_and_no_white_margin() {
        let icon = window_icon();
        let size = icon.width as usize;
        assert_eq!((icon.width, icon.height), (64, 64));
        let pixel = |x: usize, y: usize| {
            let start = 4 * (y * size + x);
            &icon.rgba[start..start + 4]
        };
        for edge in [0, size - 1] {
            assert_eq!(pixel(edge, 0)[3], 0);
            assert_eq!(pixel(edge, size - 1)[3], 0);
            for side in [pixel(edge, size / 2), pixel(size / 2, edge)] {
                assert_eq!(side[3], 255);
                assert!(side[..3].iter().all(|&channel| channel < 128));
            }
        }
    }
}
