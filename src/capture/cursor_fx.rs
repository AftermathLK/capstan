use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct CursorFxConfig {
    pub halo_enabled: bool,
    pub click_ripples_enabled: bool,
}

#[derive(Debug, Clone, Copy)]
struct Ripple {
    x: i32,
    y: i32,
    started_at: Instant,
    is_right_click: bool,
}

const RIPPLE_DURATION: Duration = Duration::from_millis(360);

/// Composites an optional translucent cursor highlight halo and expanding
/// click-ripple rings onto BGRA video frames in-place.
pub struct CursorFxCompositor {
    config: CursorFxConfig,
    prev_left_down: bool,
    prev_right_down: bool,
    ripples: Vec<Ripple>,
}

impl CursorFxCompositor {
    pub fn new(config: CursorFxConfig) -> Self {
        Self {
            config,
            prev_left_down: false,
            prev_right_down: false,
            ripples: Vec::with_capacity(8),
        }
    }

    pub fn is_active(&self) -> bool {
        self.config.halo_enabled || self.config.click_ripples_enabled
    }

    /// Samples current cursor position & click edges and draws active visual cues
    /// into `bgra` (tightly packed `width * height * 4` BGRA buffer).
    ///
    /// `origin_x` / `origin_y` are the desktop coordinates corresponding to pixel `(0, 0)`
    /// of the output frame (monitor origin + crop offset, or window client origin).
    pub fn apply(
        &mut self,
        bgra: &mut [u8],
        width: u32,
        height: u32,
        origin_x: i32,
        origin_y: i32,
    ) {
        if !self.is_active() {
            return;
        }

        let now = Instant::now();
        let (screen_x, screen_y, left_down, right_down) = sample_cursor_state();
        let rel_x = screen_x - origin_x;
        let rel_y = screen_y - origin_y;

        if self.config.click_ripples_enabled {
            if left_down && !self.prev_left_down {
                self.ripples.push(Ripple {
                    x: rel_x,
                    y: rel_y,
                    started_at: now,
                    is_right_click: false,
                });
            }
            if right_down && !self.prev_right_down {
                self.ripples.push(Ripple {
                    x: rel_x,
                    y: rel_y,
                    started_at: now,
                    is_right_click: true,
                });
            }
            self.prev_left_down = left_down;
            self.prev_right_down = right_down;

            self.ripples
                .retain(|r| now.saturating_duration_since(r.started_at) < RIPPLE_DURATION);
        }

        // Draw cursor highlight halo (warm golden soft disc)
        if self.config.halo_enabled
            && rel_x >= -32
            && rel_y >= -32
            && rel_x < (width as i32 + 32)
            && rel_y < (height as i32 + 32)
        {
            draw_filled_circle_bgra(bgra, width, height, rel_x, rel_y, 22, [40, 215, 255], 0.30);
            draw_ring_bgra(bgra, width, height, rel_x, rel_y, 22.0, 2.0, [70, 225, 255], 0.55);
        }

        // Draw active click ripples (cyan for left-click, coral-orange for right-click)
        for ripple in &self.ripples {
            let t = now
                .saturating_duration_since(ripple.started_at)
                .as_secs_f32()
                / RIPPLE_DURATION.as_secs_f32();
            let radius = 8.0 + t * 34.0;
            let alpha = (1.0 - t).powf(1.4) * 0.85;
            let color_bgr = if ripple.is_right_click {
                [80, 145, 255] // warm orange in BGR
            } else {
                [255, 185, 65] // bright sky-blue in BGR
            };
            draw_ring_bgra(
                bgra,
                width,
                height,
                ripple.x,
                ripple.y,
                radius,
                3.0,
                color_bgr,
                alpha,
            );
        }
    }
}

#[cfg(windows)]
fn sample_cursor_state() -> (i32, i32, bool, bool) {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let left_down = unsafe { (GetAsyncKeyState(i32::from(VK_LBUTTON.0)) as u16 & 0x8000) != 0 };
    let right_down = unsafe { (GetAsyncKeyState(i32::from(VK_RBUTTON.0)) as u16 & 0x8000) != 0 };
    (pt.x, pt.y, left_down, right_down)
}

#[cfg(not(windows))]
fn sample_cursor_state() -> (i32, i32, bool, bool) {
    (0, 0, false, false)
}

#[allow(clippy::too_many_arguments)]
fn draw_filled_circle_bgra(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: i32,
    bgr: [u8; 3],
    alpha: f32,
) {
    let min_x = (cx - radius).max(0);
    let max_x = (cx + radius).min(width as i32 - 1);
    let min_y = (cy - radius).max(0);
    let max_y = (cy + radius).min(height as i32 - 1);
    let r2 = (radius * radius) as f32;

    for y in min_y..=max_y {
        let dy = (y - cy) as f32;
        let row_offset = (y as usize) * (width as usize) * 4;
        for x in min_x..=max_x {
            let dx = (x - cx) as f32;
            let dist2 = dx * dx + dy * dy;
            if dist2 <= r2 {
                // Soft radial falloff near the edge
                let edge_fade = (1.0 - (dist2 / r2).sqrt()).clamp(0.0, 1.0);
                let a = alpha * (0.45 + 0.55 * edge_fade);
                blend_pixel(bgra, row_offset + (x as usize) * 4, bgr, a);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ring_bgra(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: f32,
    thickness: f32,
    bgr: [u8; 3],
    alpha: f32,
) {
    let outer = (radius + thickness).ceil() as i32;
    let min_x = (cx - outer).max(0);
    let max_x = (cx + outer).min(width as i32 - 1);
    let min_y = (cy - outer).max(0);
    let max_y = (cy + outer).min(height as i32 - 1);
    let half_t = (thickness * 0.5).max(0.75);

    for y in min_y..=max_y {
        let dy = (y - cy) as f32;
        let row_offset = (y as usize) * (width as usize) * 4;
        for x in min_x..=max_x {
            let dx = (x - cx) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            let diff = (dist - radius).abs();
            if diff <= half_t {
                let aa = 1.0 - (diff / half_t);
                blend_pixel(bgra, row_offset + (x as usize) * 4, bgr, alpha * aa);
            }
        }
    }
}

#[inline]
fn blend_pixel(bgra: &mut [u8], idx: usize, bgr: [u8; 3], alpha: f32) {
    if idx + 3 >= bgra.len() || alpha <= 0.001 {
        return;
    }
    let inv = 1.0 - alpha;
    bgra[idx] = (f32::from(bgra[idx]) * inv + f32::from(bgr[0]) * alpha) as u8;
    bgra[idx + 1] = (f32::from(bgra[idx + 1]) * inv + f32::from(bgr[1]) * alpha) as u8;
    bgra[idx + 2] = (f32::from(bgra[idx + 2]) * inv + f32::from(bgr[2]) * alpha) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filled_circle_blends_center_pixel() {
        let mut buf = vec![0u8; 64 * 64 * 4];
        draw_filled_circle_bgra(&mut buf, 64, 64, 32, 32, 10, [100, 200, 250], 0.5);
        let center = (32 * 64 + 32) * 4;
        assert!(buf[center] > 40);
        assert!(buf[center + 1] > 80);
        assert!(buf[center + 2] > 100);
        assert_eq!(buf[0], 0);
    }
}
