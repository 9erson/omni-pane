//! Finds the system Swift runtime used by omni-core's RealityKit shim, and
//! gives the Windows executable the icon the package script made.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=OMNI_PANE_ICON_RES");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo::rustc-link-arg=-Wl,-rpath,/usr/lib/swift"),
        // A compiled resource file; GPUI shows its icon 1 in the taskbar.
        Ok("windows") => {
            if let Ok(resource) = std::env::var("OMNI_PANE_ICON_RES") {
                println!("cargo::rerun-if-changed={resource}");
                println!("cargo::rustc-link-arg-bins={resource}");
            }
        }
        _ => {}
    }
}
