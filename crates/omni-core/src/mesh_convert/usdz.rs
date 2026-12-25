//! USDZ through macOS ModelIO. ModelIO reads USDZ but only writes USDC, so
//! the package (an uncompressed, 64-byte aligned ZIP) is assembled here.

use std::path::Path;

pub const AVAILABLE: bool = cfg!(target_os = "macos");
pub const UNAVAILABLE: &str = "USDZ conversion requires macOS ModelIO";

/// Write the USDZ or other asset at `source` as OBJ.
pub(super) fn export_obj(source: &Path, out: &Path) -> Result<(), String> {
    model_io(source, out)
}

/// Package the mesh at `obj` as the USDZ file `out`.
pub(super) fn package(obj: &Path, out: &Path) -> Result<(), String> {
    let usdc = obj.with_extension("usdc");
    model_io(obj, &usdc)?;
    let bytes = std::fs::read(&usdc).map_err(|e| e.to_string())?;
    let file = std::fs::File::create_new(out).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .with_alignment(64);
    zip.start_file("model.usdc", options)
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut zip, &bytes).map_err(|e| e.to_string())?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn model_io(source: &Path, out: &Path) -> Result<(), String> {
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSString, NSURL};

    #[link(name = "ModelIO", kind = "framework")]
    unsafe extern "C" {}

    let url = |path: &Path| {
        path.to_str()
            .map(|p| NSURL::fileURLWithPath(&NSString::from_str(p)))
            .ok_or_else(|| "Path is not valid UTF-8".to_owned())
    };
    autoreleasepool(|_| {
        let (source, target) = (url(source)?, url(out)?);
        // SAFETY: documented MDLAsset selectors with matching signatures.
        let asset: Option<Retained<AnyObject>> = unsafe {
            let empty: Allocated<AnyObject> = msg_send![class!(MDLAsset), alloc];
            msg_send![empty, initWithURL: &*source]
        };
        let asset = asset.ok_or("ModelIO could not open the model")?;
        // SAFETY: as above; the error out-parameter is handled by objc2.
        let exported: Result<(), Retained<NSError>> =
            unsafe { msg_send![&asset, exportAssetToURL: &*target, error: _] };
        exported.map_err(|e| format!("ModelIO export failed: {}", e.localizedDescription()))?;
        out.is_file()
            .then_some(())
            .ok_or_else(|| "ModelIO wrote no output".into())
    })
}

#[cfg(not(target_os = "macos"))]
fn model_io(_: &Path, _: &Path) -> Result<(), String> {
    Err(UNAVAILABLE.into())
}
