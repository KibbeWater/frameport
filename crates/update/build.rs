//! Embeds the pinned TUF root named by `FRAMEPORT_UPDATE_ROOT`.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo::rerun-if-env-changed=FRAMEPORT_UPDATE_ROOT");
    let out = env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let out = Path::new(&out);

    let code = match env::var("FRAMEPORT_UPDATE_ROOT") {
        Ok(path) if !path.is_empty() => {
            // Relative paths start at the workspace root, not at this crate.
            let manifest = env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
            let path = Path::new(&manifest).join("../..").join(path);
            println!("cargo::rerun-if-changed={}", path.display());
            fs::copy(&path, out.join("root.json"))
                .expect("FRAMEPORT_UPDATE_ROOT must name a readable TUF root.json");
            r#"Some(include_bytes!(concat!(env!("OUT_DIR"), "/root.json")))"#
        }
        _ => "None",
    };
    fs::write(out.join("root.rs"), format!("const EMBEDDED_ROOT: Option<&[u8]> = {code};\n"))
        .expect("OUT_DIR is writable");
}
