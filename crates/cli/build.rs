//! Gives the command the icon of the app. Does nothing for other systems than Windows.

fn main() {
    println!("cargo::rerun-if-changed=../../apps/desktop/assets/windows.rc");
    println!("cargo::rerun-if-changed=../../apps/desktop/assets/app-icon.ico");
    embed_resource::compile("../../apps/desktop/assets/windows.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
