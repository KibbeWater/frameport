//! Draws the icons that the programs and installers carry.

use resvg::tiny_skia::Pixmap;
use std::{fs, path::Path};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn draw(out: &Path) {
    let root = Path::new(ROOT);
    let svg = root.join("apps/desktop/assets/app-icon.svg");
    let side = root.join("packaging/windows/wizard.svg");
    frameport_packaging::icon::write(&svg, &side, out).unwrap();
}

/// The pictures in a PNG or ICO file.
fn pictures(file: &Path) -> Vec<Pixmap> {
    let file = fs::read(file).unwrap();
    if file.starts_with(b"\x89PNG") {
        return vec![Pixmap::decode_png(&file).unwrap()];
    }
    let number = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    (0..u16::from_le_bytes([file[4], file[5]]) as usize)
        .map(|n| 6 + 16 * n)
        .map(|entry| &file[number(entry + 12)..][..number(entry + 8)])
        .map(|png| Pixmap::decode_png(png).unwrap())
        .collect()
}

#[test]
fn the_icons_hold_every_size() {
    let out = tempfile::tempdir().unwrap();
    draw(out.path());

    let icns = fs::read(out.path().join("Frameport.icns")).unwrap();
    assert_eq!(u32::from_be_bytes(icns[4..8].try_into().unwrap()) as usize, icns.len());

    let ico = fs::read(out.path().join("Frameport.ico")).unwrap();
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut end = 6 + 16 * count;
    for entry in ico[6..end].chunks(16) {
        let number = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(number(12), end);
        assert!(ico[end..].starts_with(b"\x89PNG"));
        end += number(8);
    }
    assert_eq!(end, ico.len());
}

/// The repository holds these two, because the programs and the mod are built
/// without this tool. After a change of the logo, copy the new ones there.
#[test]
fn the_kept_icons_show_the_current_logo() {
    let out = tempfile::tempdir().unwrap();
    draw(out.path());
    for (name, place) in [
        ("Frameport.ico", "apps/desktop/assets/app-icon.ico"),
        ("Frameport.png", "bridge/mod/src/main/resources/assets/frameport-bridge/icon.png"),
    ] {
        let drawn = pictures(&out.path().join(name));
        let kept = pictures(&Path::new(ROOT).join(place));
        assert_eq!(drawn.len(), kept.len(), "{place}");
        for (drawn, kept) in drawn.iter().zip(&kept) {
            assert_eq!((drawn.width(), drawn.height()), (kept.width(), kept.height()), "{place}");
            // Processors round differently.
            let same = drawn.data().iter().zip(kept.data()).all(|(a, b)| a.abs_diff(*b) <= 8);
            assert!(same, "{place} shows an older logo");
        }
    }
}
