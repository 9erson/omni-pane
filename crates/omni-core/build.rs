//! Compiles the RealityKit and Metal ray tracing shim with the Swift compiler
//! that ships with Apple's developer tools. Without one the crate still
//! builds; those two renderers then report themselves unavailable.
use std::path::{Path, PathBuf};
use std::process::Command;

fn xcrun(args: &[&str]) -> Option<String> {
    let output = Command::new("xcrun").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn main() {
    const SOURCE: &str = "swift/OmniRenderers.swift";
    println!("cargo::rerun-if-changed={SOURCE}");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(omni_swift)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    match compile(SOURCE) {
        Ok(()) => println!("cargo::rustc-cfg=omni_swift"),
        Err(reason) => {
            println!("cargo::warning=RealityKit and ray tracing renderers are left out: {reason}")
        }
    }
}

fn compile(source: &str) -> Result<(), String> {
    let out = PathBuf::from(std::env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok(arch) => arch,
        Err(_) => return Err("unknown architecture".into()),
    }
    .to_owned();
    let swiftc = xcrun(&["-f", "swiftc"]).ok_or("no Swift compiler")?;
    let sdk = xcrun(&["--sdk", "macosx", "--show-sdk-path"])
        .or_else(|| xcrun(&["--show-sdk-path"]))
        .ok_or("no macOS SDK")?;
    // Newer frameworks are weakly linked behind `#available`, so the app
    // still launches on macOS 12.
    let output = Command::new(&swiftc)
        .args(["-parse-as-library", "-emit-library", "-static", "-O"])
        .args(["-swift-version", "5", "-module-name", "OmniRenderers"])
        .args(["-target", &format!("{arch}-apple-macosx12.0"), "-sdk", &sdk])
        .arg("-module-cache-path")
        .arg(out.join("swift-cache"))
        .arg("-o")
        .arg(out.join("libomni_renderers.a"))
        .arg(source)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr);
        return Err(text
            .lines()
            .find(|line| line.contains("error:"))
            .unwrap_or("swiftc failed")
            .to_owned());
    }
    println!("cargo::rustc-link-search=native={}", out.display());
    println!("cargo::rustc-link-lib=static=omni_renderers");
    println!("cargo::rustc-link-search=native={sdk}/usr/lib/swift");
    // Rust links for macOS 11, where the concurrency runtime was not yet at a
    // fixed place. Applies to this crate only; omni-pane has the same line.
    println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    // Compatibility shims the compiler links for the older target.
    if let Some(usr) = Path::new(&swiftc).ancestors().nth(2) {
        println!(
            "cargo::rustc-link-search=native={}",
            usr.join("lib/swift/macosx").display()
        );
    }
    Ok(())
}
