//! Puts the icon into the program. Does nothing for other systems than Windows.

fn main() {
    println!("cargo::rerun-if-changed=assets/windows.rc");
    println!("cargo::rerun-if-changed=assets/app-icon.ico");
    embed_resource::compile("assets/windows.rc", embed_resource::NONE).manifest_required().unwrap();
}
