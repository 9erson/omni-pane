//! Raw objc2 messaging into AVFoundation, the same style as the video tab's
//! native host. Runs on job worker threads only.

use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_core_foundation::{CFRetained, CFString, CFURL};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSError, NSString, NSURL};
use objc2_image_io::CGImageDestination;

use super::{VideoPlan, plan};
use crate::convert::{FormatId, OptionValues};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[
            Encoding::LongLong,
            Encoding::Int,
            Encoding::UInt,
            Encoding::LongLong,
        ],
    );
}

unsafe impl RefEncode for CMTime {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTimeRange {
    start: CMTime,
    duration: CMTime,
}
unsafe impl Encode for CMTimeRange {
    const ENCODING: Encoding = Encoding::Struct("?", &[CMTime::ENCODING, CMTime::ENCODING]);
}

unsafe extern "C" {
    fn CMTimeMake(value: i64, timescale: i32) -> CMTime;
    fn CMTimeGetSeconds(time: CMTime) -> f64;
}

fn millis(ms: u64) -> CMTime {
    // SAFETY: plain value constructor.
    unsafe { CMTimeMake(ms as i64, 1000) }
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

fn describe(error: Option<Retained<NSError>>) -> String {
    error.map_or_else(
        || "AVFoundation could not process this video".into(),
        |e| e.localizedDescription().to_string(),
    )
}

/// Whether the asset has a track of `media_type` (`vide` or `soun`).
fn has_track(asset: &AnyObject, media_type: &str) -> bool {
    let media_type = NSString::from_str(media_type);
    // SAFETY: plain getters returning autoreleased objects.
    unsafe {
        let tracks: Option<Retained<AnyObject>> =
            msg_send![asset, tracksWithMediaType: &*media_type];
        tracks.is_some_and(|tracks| {
            let count: usize = msg_send![&*tracks, count];
            count > 0
        })
    }
}

pub(super) fn execute(
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    autoreleasepool(|_| {
        if cancelled() {
            return Err("Cancelled".into());
        }
        if !source.is_file() {
            return Err("File not found".into());
        }
        if staged.symlink_metadata().is_ok() {
            return Err("Staged output already exists".into());
        }
        let url = file_url(source);
        // SAFETY: factory selector with nil options, autoreleased return.
        let asset: Option<Retained<AnyObject>> = unsafe {
            msg_send![class!(AVURLAsset), URLAssetWithURL: &*url, options: None::<&AnyObject>]
        };
        let asset = asset.ok_or("The video could not be opened")?;
        // SAFETY: plain struct getter and conversion.
        let seconds = unsafe { CMTimeGetSeconds(msg_send![&*asset, duration]) };
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err("The video is unreadable or has no duration".into());
        }
        let duration = (seconds * 1000.0).round() as u64;
        match plan(target, values, Some(duration))? {
            VideoPlan::Frame { at_ms, jpeg } => {
                if !has_track(&asset, "vide") {
                    return Err("The file has no video track".into());
                }
                // The very end has no frame of its own.
                frame(&asset, staged, at_ms.min(duration.saturating_sub(1)), jpeg)
            }
            VideoPlan::Export {
                preset,
                file_type,
                range_ms,
            } => {
                if target == FormatId::M4a && !has_track(&asset, "soun") {
                    return Err("The file has no audio track".into());
                }
                if target != FormatId::M4a && !has_track(&asset, "vide") {
                    return Err("The file has no video track".into());
                }
                export(
                    &asset, staged, preset, file_type, range_ms, cancelled, progress,
                )
            }
        }
    })
}

fn export(
    asset: &AnyObject,
    staged: &Path,
    preset: &str,
    file_type: &str,
    range_ms: Option<(u64, u64)>,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let preset = NSString::from_str(preset);
    // SAFETY: factory selector, autoreleased or nil return.
    let session: Option<Retained<AnyObject>> = unsafe {
        msg_send![class!(AVAssetExportSession), exportSessionWithAsset: asset, presetName: &*preset]
    };
    let session = session.ok_or("This Mac cannot export the video with these settings")?;
    let file_type = NSString::from_str(file_type);
    let url = file_url(staged);
    // SAFETY: documented AVAssetExportSession selectors. The file type is
    // checked first because setting an unsupported one raises.
    unsafe {
        let supported: Retained<AnyObject> = msg_send![&*session, supportedFileTypes];
        let ok: Bool = msg_send![&*supported, containsObject: &*file_type];
        if !ok.as_bool() {
            return Err("These settings cannot write the chosen container".into());
        }
        let _: () = msg_send![&*session, setOutputFileType: &*file_type];
        let _: () = msg_send![&*session, setOutputURL: &*url];
        let _: () = msg_send![&*session, setShouldOptimizeForNetworkUse: Bool::YES];
        if let Some((start, end)) = range_ms {
            let range = CMTimeRange {
                start: millis(start),
                duration: millis(end - start),
            };
            let _: () = msg_send![&*session, setTimeRange: range];
        }
        let done = block2::RcBlock::new(|| {});
        let _: () = msg_send![&*session, exportAsynchronouslyWithCompletionHandler: &*done];
    }
    let mut cancel_sent = false;
    loop {
        // AVAssetExportSessionStatus: 1 waiting, 2 exporting, 3 completed,
        // 4 failed, 5 cancelled.
        // SAFETY: plain getters.
        let status: isize = unsafe { msg_send![&*session, status] };
        match status {
            3 if !cancelled() => return Ok(()),
            3 | 5 => return Err("Cancelled".into()),
            4 => {
                // SAFETY: `error` is an NSError or nil.
                let error: Option<Retained<NSError>> = unsafe { msg_send![&*session, error] };
                return Err(describe(error));
            }
            _ => {}
        }
        if cancelled() && !cancel_sent {
            // SAFETY: plain method.
            let _: () = unsafe { msg_send![&*session, cancelExport] };
            cancel_sent = true;
        }
        let fraction: f32 = unsafe { msg_send![&*session, progress] };
        progress(fraction);
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn frame(asset: &AnyObject, staged: &Path, at_ms: u64, jpeg: bool) -> Result<(), String> {
    // SAFETY: factory selector, autoreleased return.
    let generator: Retained<AnyObject> =
        unsafe { msg_send![class!(AVAssetImageGenerator), assetImageGeneratorWithAsset: asset] };
    let mut error: Option<Retained<NSError>> = None;
    // SAFETY: documented selectors; `copyCGImageAtTime` returns +1 or nil.
    let image = unsafe {
        let _: () = msg_send![&*generator, setAppliesPreferredTrackTransform: Bool::YES];
        let _: () = msg_send![&*generator, setRequestedTimeToleranceBefore: millis(0)];
        let _: () = msg_send![&*generator, setRequestedTimeToleranceAfter: millis(0)];
        let image: *mut CGImage = msg_send![
            &*generator,
            copyCGImageAtTime: millis(at_ms),
            actualTime: std::ptr::null_mut::<CMTime>(),
            error: &mut error
        ];
        NonNull::new(image).map(|image| CFRetained::from_raw(image))
    };
    let Some(image) = image else {
        return Err(describe(error));
    };
    let url = CFURL::from_file_path(staged).ok_or("Invalid output path")?;
    let uti = CFString::from_str(if jpeg { "public.jpeg" } else { "public.png" });
    // SAFETY: standard single-image ImageIO write.
    unsafe {
        let destination = CGImageDestination::with_url(&url, &uti, 1, None)
            .ok_or("Could not create the image file")?;
        destination.add_image(&image, None);
        if !destination.finalize() {
            return Err("Could not write the image".into());
        }
    }
    Ok(())
}
