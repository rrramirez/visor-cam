//! Links what whisper.cpp's checks of the macOS version call: a part of
//! clang that Rust doesn't link.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let dir = Command::new("xcrun")
        .args(["clang", "--print-runtime-dir"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|dir| dir.trim().to_string())
        .filter(|dir| !dir.is_empty())
        .expect("xcrun clang --print-runtime-dir (Xcode's command line tools)");
    println!("cargo:rustc-link-search=native={dir}");
    println!("cargo:rustc-link-lib=clang_rt.osx");
}
