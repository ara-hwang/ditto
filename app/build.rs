use std::env;

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        embed_icon();
    }
}

#[cfg(windows)]
fn embed_icon() {
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=resources/icon.ico");
    println!("cargo:rerun-if-changed=../res/Ditto2_NoCopyCb.ico");
    let _ = embed_resource::compile("resources/app.rc", embed_resource::NONE).manifest_optional();
}

#[cfg(not(windows))]
fn embed_icon() {}
