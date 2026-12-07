// ============================================================================
// Screen-capture helper (macOS)
// ============================================================================
// Compiles capture/tamlil-capture.swift into binaries/tamlil-capture-<target>
// so Tauri bundles it as a sidecar (see tauri.macos.conf.json). ScreenCaptureKit
// can record a single window, which ffmpeg's avfoundation input cannot.

use std::path::PathBuf;
use std::process::Command;

pub fn ensure_capture_helper() {
    let target = std::env::var("TARGET")
        .or_else(|_| std::env::var("HOST"))
        .expect("Neither TARGET nor HOST environment variable set");
    if !target.contains("apple-darwin") {
        return;
    }

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR environment variable not set");
    let source = PathBuf::from(&manifest_dir).join("capture").join("tamlil-capture.swift");
    let binaries_dir = PathBuf::from(&manifest_dir).join("binaries");
    let output = binaries_dir.join(format!("tamlil-capture-{}", target));
    println!("cargo:rerun-if-changed={}", source.display());

    if let (Ok(src), Ok(out)) = (std::fs::metadata(&source), std::fs::metadata(&output)) {
        if let (Ok(src_time), Ok(out_time)) = (src.modified(), out.modified()) {
            if out_time >= src_time {
                println!("cargo:warning=✅ Screen-capture helper is up to date");
                return;
            }
        }
    }

    std::fs::create_dir_all(&binaries_dir).expect("Failed to create binaries directory");
    let arch = if target.starts_with("aarch64") { "arm64" } else { "x86_64" };
    println!("cargo:warning=🎥 Compiling the screen-capture helper for {}", target);
    let status = Command::new("xcrun")
        .arg("swiftc")
        .args(["-O", "-target", &format!("{}-apple-macos13.0", arch)])
        .arg("-o")
        .arg(&output)
        .arg(&source)
        .status();
    match status {
        Ok(s) if s.success() => println!("cargo:warning=✅ Screen-capture helper built: {}", output.display()),
        Ok(s) => panic!("Compiling capture/tamlil-capture.swift failed ({}). Xcode command line tools are required.", s),
        Err(e) => panic!("Cannot run swiftc ({}). Install the Xcode command line tools: xcode-select --install", e),
    }
}
