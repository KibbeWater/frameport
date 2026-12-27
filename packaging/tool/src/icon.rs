use anyhow::{Context, Result};
use resvg::{tiny_skia, usvg};
use std::{fs, path::Path};

/// Type codes and pixel sizes. The small sizes come from the @2x entries,
/// because macOS does not read PNG data in the old small ones reliably.
const ICNS: &[(&[u8; 4], u32)] = &[
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic07", 128),
    (b"ic13", 256),
    (b"ic08", 256),
    (b"ic14", 512),
    (b"ic09", 512),
    (b"ic10", 1024),
];
const ICO: &[u32] = &[16, 20, 24, 32, 40, 48, 64, 256];

pub fn write(svg: &Path, out: &Path) -> Result<()> {
    let source = fs::read(svg).context("the SVG cannot be read")?;
    let tree = usvg::Tree::from_data(&source, &usvg::Options::default(), &usvg::Resolvers::default())?;
    fs::create_dir_all(out)?;
    fs::write(out.join("Frameport.icns"), icns(&tree)?)?;
    fs::write(out.join("Frameport.ico"), ico(&tree)?)?;
    Ok(())
}

fn png(tree: &usvg::Tree, size: u32) -> Result<Vec<u8>> {
    let mut pixels = tiny_skia::Pixmap::new(size, size).context("the icon size is not valid")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixels.as_mut());
    Ok(pixels.encode_png()?)
}

fn icns(tree: &usvg::Tree) -> Result<Vec<u8>> {
    let mut entries = Vec::new();
    for (code, size) in ICNS {
        let image = png(tree, *size)?;
        entries.extend_from_slice(*code);
        entries.extend_from_slice(&u32::try_from(image.len() + 8)?.to_be_bytes());
        entries.extend_from_slice(&image);
    }
    let mut file = b"icns".to_vec();
    file.extend_from_slice(&u32::try_from(entries.len() + 8)?.to_be_bytes());
    file.extend_from_slice(&entries);
    Ok(file)
}

fn ico(tree: &usvg::Tree) -> Result<Vec<u8>> {
    // Reserved, type 1 for icons, count.
    let mut file: Vec<u8> = [0, 1, ICO.len() as u16].iter().flat_map(|n| n.to_le_bytes()).collect();
    let mut images = Vec::new();
    let start = file.len() + 16 * ICO.len();
    for size in ICO {
        let image = png(tree, *size)?;
        // 0 stands for 256.
        let side = (*size % 256) as u8;
        file.extend_from_slice(&[side, side, 0, 0]);
        // Planes, bits per pixel.
        file.extend([1u16, 32].iter().flat_map(|n| n.to_le_bytes()));
        file.extend_from_slice(&u32::try_from(image.len())?.to_le_bytes());
        file.extend_from_slice(&u32::try_from(start + images.len())?.to_le_bytes());
        images.extend_from_slice(&image);
    }
    file.extend_from_slice(&images);
    Ok(file)
}
