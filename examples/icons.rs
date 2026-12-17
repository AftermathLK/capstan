//! Regenerate the GitHub and Windows icons with `cargo run --example icons`.
use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::imageops::{resize, FilterType};
use image::{ExtendedColorType, Rgba, RgbaImage};

const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn main() -> anyhow::Result<()> {
    let source = image::open("assets/source/capstan.png")?.into_rgba8();
    anyhow::ensure!(
        source.dimensions() == (256, 256),
        "Expected the original 256 px tile"
    );

    // The artwork starts at 25.6 px. Inset just past the white antialiasing
    // and clip the tile to its original rounded silhouette at native resolution.
    const INSET: u32 = 27;
    const SIZE: u32 = 256 - INSET * 2;
    const RADIUS: f32 = 46.0;
    let corner = |v: u32| {
        let from_edge = v.min(SIZE - 1 - v) as f32 + 0.5;
        (RADIUS - from_edge).max(0.0)
    };
    let tile = RgbaImage::from_fn(SIZE, SIZE, |x, y| {
        let coverage = (RADIUS + 0.5 - corner(x).hypot(corner(y))).clamp(0.0, 1.0);
        if coverage == 0.0 {
            // Keep white out of the resampling kernel, even under zero alpha.
            return Rgba([27, 41, 59, 0]);
        }
        let mut pixel = *source.get_pixel(x + INSET, y + INSET);
        pixel[3] = (coverage * 255.0).round() as u8;
        pixel
    });

    let mut frames = Vec::new();
    for size in SIZES {
        let mut frame = resize(&tile, size, size, FilterType::Lanczos3);
        // Lanczos can introduce faint alpha outside the rounded corners.
        for pixel in frame.pixels_mut() {
            if pixel[3] < 5 {
                pixel[3] = 0;
            }
        }
        frames.push(IcoFrame::as_png(
            &frame,
            size,
            size,
            ExtendedColorType::Rgba8,
        )?);
    }
    let mut ico = Vec::new();
    IcoEncoder::new(&mut ico).encode_images(&frames)?;
    tile.save("assets/capstan-icon.png")?;
    std::fs::write("assets/capstan.ico", ico)?;
    Ok(())
}
