//! Static artwork for the region picker. Draw text and upload the outline
//! once. Each drag then changes only positions, clips and digit references,
//! committed to Windows together. No frame timer or window per edge.
use super::AspectPreset;
use windows::core::{w, Error, Interface, Result};
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11DeviceContext, ID3D11Resource, D3D11_BOX,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionSurface, IDCompositionTarget,
    IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::{
    Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
    IDXGIDevice, IDXGISurface,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_SEMIBOLD, HBITMAP, HDC, HFONT, TRANSPARENT,
};

const INK: u32 = 0xFF1C_2127;
const MINT: u32 = 0xFF7C_E4D0;
const WHITE: u32 = 0xFFFF_FFFF;
const STRIPE: [u32; 4] = [INK, MINT, MINT, WHITE];
const EDGE: i32 = STRIPE.len() as i32;
const HEIGHT: i32 = 34;
const CELL: i32 = 12;
const PLACES: usize = 5;
const EMPTY: usize = 10;
const BADGE: i32 = 184;

/// Only used during setup. Windows owns compositing after the upload.
struct Painter {
    device: IDCompositionDevice,
    context: ID3D11DeviceContext,
}

impl Painter {
    unsafe fn new(driver: D3D_DRIVER_TYPE) -> Result<Self> {
        let mut d3d = None;
        let mut context = None;
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            Some(&mut context),
        )?;
        let dxgi: IDXGIDevice = d3d.ok_or_else(Error::from_win32)?.cast()?;
        Ok(Self {
            device: DCompositionCreateDevice(&dxgi)?,
            context: context.ok_or_else(Error::from_win32)?,
        })
    }

    unsafe fn upload(
        &self,
        width: i32,
        height: i32,
        pixels: &[u32],
    ) -> Result<IDCompositionSurface> {
        // UpdateSubresource reads exactly the rows described by the box and pitch.
        assert_eq!(pixels.len(), width as usize * height as usize);
        let surface = self.device.CreateSurface(
            width as u32,
            height as u32,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?;
        let mut origin = POINT::default();
        let texture: IDXGISurface = surface.BeginDraw(None, &mut origin)?;
        let upload = texture.cast::<ID3D11Resource>().map(|resource| {
            // The compositor can allocate this surface within a larger texture.
            let area = D3D11_BOX {
                left: origin.x as u32,
                top: origin.y as u32,
                front: 0,
                right: (origin.x + width) as u32,
                bottom: (origin.y + height) as u32,
                back: 1,
            };
            self.context.UpdateSubresource(
                &resource,
                0,
                Some(&area),
                pixels.as_ptr().cast(),
                width as u32 * 4,
                0,
            );
        });
        drop(texture);
        surface.EndDraw()?;
        upload?;
        Ok(surface)
    }

    unsafe fn sprite(
        &self,
        parent: &IDCompositionVisual,
        image: &IDCompositionSurface,
        x: i32,
        y: i32,
    ) -> Result<IDCompositionVisual> {
        let v = self.device.CreateVisual()?;
        v.SetContent(image)?;
        position(&v, x, y)?;
        parent.AddVisual(&v, true, None)?;
        Ok(v)
    }
}

// Rasterize the instructions and individual digits once using the system font.
struct Label {
    dc: HDC,
    bitmap: HBITMAP,
    font: HFONT,
    bits: *mut u32,
    width: i32,
}

impl Label {
    unsafe fn new(width: i32) -> Result<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -HEIGHT,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let font = CreateFontW(
            18,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(4),
            0,
            w!("Segoe UI"),
        );
        let mut label = Self {
            dc,
            bitmap,
            font,
            bits: bits.cast(),
            width,
        };
        if dc.is_invalid() || bits.is_null() || font.is_invalid() {
            return Err(Error::from_win32());
        }
        SelectObject(dc, bitmap.into());
        SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        label.pixels().fill(INK);
        Ok(label)
    }

    fn pixels(&mut self) -> &mut [u32] {
        // The top-down BGRA bitmap is tightly packed and lives until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * HEIGHT) as usize) }
    }

    unsafe fn text(&self, text: &str, left: i32, right: i32) {
        let mut chars: Vec<_> = text.encode_utf16().collect();
        let mut rect = RECT {
            left,
            top: 0,
            right,
            bottom: HEIGHT,
        };
        let _ = DrawTextW(
            self.dc,
            &mut chars,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }

    unsafe fn image(&mut self, painter: &Painter, accent: bool) -> Result<IDCompositionSurface> {
        let _ = GdiFlush();
        let w = self.width;
        for row in self.pixels().chunks_exact_mut(w as usize) {
            for pixel in row.iter_mut() {
                *pixel |= 0xff00_0000;
            }
            if accent {
                row[..3].fill(MINT);
            }
        }
        painter.upload(w, HEIGHT, self.pixels())
    }
}

impl Drop for Label {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteObject(self.font.into());
        }
    }
}

unsafe fn position(v: &IDCompositionVisual, x: i32, y: i32) -> Result<()> {
    v.SetOffsetX2(x as f32)?;
    v.SetOffsetY2(y as f32)
}

struct Badge {
    group: IDCompositionVisual,
    cells: Vec<IDCompositionVisual>,
    glyphs: Vec<IDCompositionSurface>,
    digits: [usize; PLACES * 2],
}

fn digits(mut value: i32) -> [usize; PLACES] {
    let mut output = [EMPTY; PLACES];
    for slot in output.iter_mut().rev() {
        *slot = (value % 10) as usize;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    output
}

impl Badge {
    unsafe fn new(p: &Painter, parent: &IDCompositionVisual) -> Result<Self> {
        let mut bg = Label::new(BADGE)?;
        bg.text("×", 72, 92);
        bg.text("px", 154, 180);
        let group = p.sprite(parent, &bg.image(p, true)?, 0, 0)?;
        let mut glyphs = Vec::with_capacity(EMPTY + 1);
        for digit in 0..=EMPTY {
            let mut cell = Label::new(CELL)?;
            if digit != EMPTY {
                cell.text(&digit.to_string(), 0, CELL);
            }
            glyphs.push(cell.image(p, false)?);
        }
        let mut cells = Vec::with_capacity(PLACES * 2);
        for start in [12, 92] {
            for i in 0..PLACES {
                cells.push(p.sprite(&group, &glyphs[EMPTY], start + i as i32 * CELL, 0)?);
            }
        }
        Ok(Self {
            group,
            cells,
            glyphs,
            digits: [EMPTY; PLACES * 2],
        })
    }

    unsafe fn place(&mut self, rect: RECT, width: i32, height: i32) -> Result<()> {
        // Show the raw pixel bounds. Even dimensions are an encoder constraint
        // and apply only when the mouse is released.
        let values = digits(rect.right - rect.left)
            .into_iter()
            .chain(digits(rect.bottom - rect.top));
        for (i, digit) in values.enumerate() {
            if self.digits[i] != digit {
                self.cells[i].SetContent(&self.glyphs[digit])?;
                self.digits[i] = digit;
            }
        }
        let x = rect.left.clamp(8, width - BADGE - 8);
        let y = if rect.bottom + HEIGHT + 10 <= height {
            rect.bottom + 8
        } else {
            (rect.top - HEIGHT - 8).max(60)
        };
        position(&self.group, x, y)
    }
}

pub(super) struct Preview {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    banner: IDCompositionVisual,
    hints: Vec<IDCompositionSurface>,
    selection: IDCompositionVisual,
    edges: Vec<IDCompositionVisual>,
    badge: Badge,
    bounds: (i32, i32),
    visible: bool,
}

impl Preview {
    pub(super) unsafe fn new(hwnd: HWND, width: i32, height: i32) -> Result<Self> {
        // Use the Windows software device when hardware acceleration is unavailable.
        let p = Painter::new(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|_| Painter::new(D3D_DRIVER_TYPE_WARP))?;
        let target = p.device.CreateTargetForHwnd(hwnd, true)?;
        let root = p.device.CreateVisual()?;
        target.SetRoot(&root)?;

        let wide = width >= 800;
        let banner_width = if wide { 776 } else { (width - 16).min(304) };
        let mut hints = Vec::new();
        for preset in [
            AspectPreset::Freeform,
            AspectPreset::Ratio16x9,
            AspectPreset::Ratio9x16,
            AspectPreset::Ratio1x1,
        ] {
            let mode = preset.label();
            let hint = if wide {
                format!("Drag to select   •   {mode}      [1] Free   [2] 16:9   [3] 9:16   [4] 1:1      Esc or right-click to cancel")
            } else {
                format!("Drag   •   {mode}   •   Esc to cancel")
            };
            let mut label = Label::new(banner_width)?;
            label.text(&hint, 0, banner_width);
            hints.push(label.image(&p, true)?);
        }
        let banner = p.sprite(&root, &hints[0], (width - banner_width) / 2, 16)?;
        let selection = p.device.CreateVisual()?;
        let mut edges = Vec::with_capacity(4);
        for (w, h, reversed) in [
            (width, EDGE, false),
            (width, EDGE, true),
            (EDGE, height, false),
            (EDGE, height, true),
        ] {
            let mut stripe = STRIPE;
            if reversed {
                stripe.reverse();
            }
            let mut pixels = vec![0u32; (w * h) as usize];
            for (y, row) in pixels.chunks_exact_mut(w as usize).enumerate() {
                if h == EDGE {
                    row.fill(stripe[y]);
                } else {
                    row.copy_from_slice(&stripe);
                }
            }
            let image = p.upload(w, h, &pixels)?;
            edges.push(p.sprite(&selection, &image, 0, 0)?);
        }
        let badge = Badge::new(&p, &selection)?;
        p.device.Commit()?;
        Ok(Self {
            device: p.device,
            _target: target,
            root,
            banner,
            hints,
            selection,
            edges,
            badge,
            bounds: (width, height),
            visible: false,
        })
    }

    pub(super) unsafe fn set_preset(&self, preset: AspectPreset) -> Result<()> {
        self.banner.SetContent(&self.hints[preset as usize])?;
        self.device.Commit()
    }

    pub(super) unsafe fn hide_selection(&mut self) -> Result<()> {
        if self.visible {
            self.root.RemoveVisual(&self.selection)?;
            self.device.Commit()?;
            self.visible = false;
        }
        Ok(())
    }

    pub(super) unsafe fn show(&mut self, r: RECT) -> Result<()> {
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        if width < 2 * EDGE || height < 2 * EDGE {
            return self.hide_selection();
        }
        // Each static stripe is as long as the corresponding display axis.
        // Clip to the selection in local coordinates, then move it into place.
        let sides = [
            (r.left, r.top, width, EDGE),
            (r.left, r.bottom - EDGE, width, EDGE),
            (r.left, r.top, EDGE, height),
            (r.right - EDGE, r.top, EDGE, height),
        ];
        for (edge, (x, y, w, h)) in self.edges.iter().zip(sides) {
            position(edge, x, y)?;
            edge.SetClip2(&D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: w as f32,
                bottom: h as f32,
            })?;
        }
        self.badge.place(r, self.bounds.0, self.bounds.1)?;
        if !self.visible {
            self.root.AddVisual(&self.selection, true, None)?;
            self.visible = true;
        }
        self.device.Commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_tracks_single_pixels_and_clears_unused_places() {
        assert_eq!(digits(399), [EMPTY, EMPTY, 3, 9, 9]);
        assert_eq!(digits(400), [EMPTY, EMPTY, 4, 0, 0]);
        assert_eq!(digits(401), [EMPTY, EMPTY, 4, 0, 1]);
        assert_eq!(digits(99), [EMPTY, EMPTY, EMPTY, 9, 9]);
    }
}
