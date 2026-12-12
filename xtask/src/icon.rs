//! `cargo xtask icon`: renders the logo (§7.8) at 16, 20, 24, 32, 48, 64 and 256 px
//! with Direct2D into WIC bitmaps, encodes PNGs and packs them into `res/lorem.ico`.

use std::path::Path;

use lorem::geom::Color;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::icons;

pub const SIZES: [u32; 7] = [16, 20, 24, 32, 48, 64, 256];

/// Renders the logo at `size` px and returns PNG bytes.
pub fn render_png(gfx: &Gfx, size: u32, square: Color, letter: Color) -> Result<Vec<u8>, String> {
    let t = gfx.bitmap_target(size, size).map_err(|e| e.to_string())?;
    let scale = size as f32 / 16.0;
    t.draw(gfx, |c| {
        c.clear(Color::TRANSPARENT);
        c.shapes(icons::LOGO_SQUARE, 0.0, 0.0, scale, square);
        c.shapes(icons::LOGO_L, 0.0, 0.0, scale, letter);
    })
    .map_err(|e| e.to_string())?;
    t.png(gfx).map_err(|e| e.to_string())
}

pub fn pack_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, png) in images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}

pub fn run(root: &Path, _args: &[String]) -> Result<(), String> {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().map_err(|e| e.to_string())?;
    let mut images = Vec::new();
    for s in SIZES {
        let png = render_png(&gfx, s, Color::hex(0x1F1F1F), Color::hex(0xFFFFFF))?;
        images.push((s, png));
    }
    let ico = pack_ico(&images);
    let path = root.join("res").join("lorem.ico");
    std::fs::write(&path, &ico).map_err(|e| e.to_string())?;
    println!(
        "wrote {} ({} bytes, {} sizes)",
        path.display(),
        ico.len(),
        images.len()
    );
    Ok(())
}
