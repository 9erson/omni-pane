//! Screenshot, scanner and Continuity Camera import (#461): the GPUI-free
//! half of capturing the screen and importing camera/scanner files into
//! new untitled, saveable tabs, plus the device-delivery vocabulary shared by
//! every consumer of a scanner or iPhone/iPad. Everything here is pure model and file
//! work over the staging machinery #460 built; the macOS bridges (the
//! `screencapture` process, the TCC permission calls, the open panels)
//! live behind the pane's seam.

use std::path::Path;

use crate::clipboard_import::{self, MediaFlavor, StagedImport};

/// Serialize the staging directory's name-sensitive tests (#460's and
/// #461's alike): the directory is the app's real one, and parallel test
/// threads must never observe each other's `Untitled` names.
#[cfg(test)]
pub(crate) fn with_clean_staging_for_tests(rule_out: &[&str], run: impl FnOnce()) {
    static STAGING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = STAGING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for name in rule_out {
        let _ = std::fs::remove_file(crate::clipboard_import::staging_dir().join(name));
    }
    run();
}

/// Which screen region a Take Screenshot command captures. The three
/// ticket variants map onto `screencapture`'s modes: an interactive
/// crosshair selection, an interactive run that starts in window mode,
/// and an immediate silent full-screen shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CaptureTarget {
    Selection,
    Window,
    EntireScreen,
}

impl CaptureTarget {
    /// The menu and palette label for this variant's command row.
    pub fn label(self) -> &'static str {
        match self {
            Self::Selection => "Take Screenshot from Selection",
            Self::Window => "Take Screenshot from Window",
            Self::EntireScreen => "Take Screenshot from Entire Screen",
        }
    }

    /// The `screencapture` arguments for this target writing to
    /// `output`: the interactive modes run in the foreground (so a
    /// cancellation simply leaves no file), `-x` keeps the full-screen
    /// shot silent, and `-t png` pins the format the staging and viewer
    /// paths expect.
    pub fn arguments(self, output: &Path) -> Vec<String> {
        let mut arguments = match self {
            Self::Selection => vec!["-i".to_owned()],
            Self::Window => vec!["-i".to_owned(), "-W".to_owned()],
            Self::EntireScreen => vec!["-x".to_owned()],
        };
        arguments.push("-t".to_owned());
        arguments.push("png".to_owned());
        arguments.push(output.display().to_string());
        arguments
    }
}

/// The `screencapture` arguments for `target` writing to `output`.
pub fn capture_arguments(target: CaptureTarget, output: &Path) -> Vec<String> {
    target.arguments(output)
}

/// The outcome of a capture run, judged from the process exit code and
/// what it left on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureResult {
    /// Exit 0 with a decodable PNG: open the tab.
    Captured,
    /// The user backed out of an interactive capture (exit 1, no usable
    /// file): no tab and no error pill.
    Cancelled,
    /// The capture failed: report honestly, open nothing.
    Failed,
}

/// Judge a capture run: `status` is the `screencapture` exit code,
/// `output` the file it was asked to write. The PNG magic probe is the
/// honesty check — a zero exit with garbage on disk must not open a
/// broken tab.
pub fn classify_capture(status: i32, output: &Path) -> CaptureResult {
    let bytes = std::fs::read(output).unwrap_or_default();
    if !bytes.is_empty() && MediaFlavor::Png.accepts(&bytes) {
        if status == 0 {
            CaptureResult::Captured
        } else {
            CaptureResult::Failed
        }
    } else if status == 1 && bytes.is_empty() {
        // The interactive modes' documented cancellation: Esc exits 1 and
        // writes nothing. A missing file reads as empty here.
        CaptureResult::Cancelled
    } else {
        CaptureResult::Failed
    }
}

/// Whether the app may capture the screen, as TCC sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenCapturePermission {
    Granted,
    Denied,
}

/// The gate a Take Screenshot command must pass before any capture runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureGate {
    Ready,
    PermissionRequired,
}

/// The pure half of permission gating: only a denied preflight requires
/// the (single, on-invocation) system request.
pub fn capture_gate(permission: ScreenCapturePermission) -> CaptureGate {
    match permission {
        ScreenCapturePermission::Granted => CaptureGate::Ready,
        ScreenCapturePermission::Denied => CaptureGate::PermissionRequired,
    }
}

/// The transient pill a still-denied permission raises: names both the
/// permission and where to grant it.
pub fn capture_permission_pill() -> &'static str {
    "Screen Recording permission is required for screenshots — allow Omni Pane in System Settings › Privacy & Security › Screen Recording"
}

/// Ask the system whether the app already holds Screen Recording
/// permission — a pure preflight that never prompts. Non-macOS builds
/// have no TCC and report ready.
pub fn preflight_screen_capture_permission() -> ScreenCapturePermission {
    #[cfg(target_os = "macos")]
    {
        if objc2_core_graphics::CGPreflightScreenCaptureAccess() {
            ScreenCapturePermission::Granted
        } else {
            ScreenCapturePermission::Denied
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        ScreenCapturePermission::Granted
    }
}

/// Request Screen Recording permission — the one-time system prompt,
/// raised only when a Take Screenshot command is actually invoked.
pub fn request_screen_capture_permission() -> ScreenCapturePermission {
    #[cfg(target_os = "macos")]
    {
        if objc2_core_graphics::CGRequestScreenCaptureAccess() {
            ScreenCapturePermission::Granted
        } else {
            ScreenCapturePermission::Denied
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        ScreenCapturePermission::Granted
    }
}

/// The staged import flavor a file extension promises. Extension case is
/// irrelevant; suffixes cover the scanner, camera and phone spellings.
pub fn flavor_for_file(path: &Path) -> Option<MediaFlavor> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(MediaFlavor::Png),
        "tif" | "tiff" => Some(MediaFlavor::Tiff),
        "jpg" | "jpeg" => Some(MediaFlavor::Jpeg),
        "pdf" => Some(MediaFlavor::Pdf),
        _ => None,
    }
}

/// Import a scanner or camera file the way a clipboard import lands:
/// the extension picks the flavor, the magic-number probe re-checks the
/// bytes, and the payload is staged under a unique Untitled name for a
/// new saveable tab. A suffix with no flavor, junk bytes, or an empty
/// file all refuse — the caller reports the honest error.
pub fn import_file(path: &Path) -> std::io::Result<StagedImport> {
    let Some(flavor) = flavor_for_file(path) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not an importable image or PDF", path.display()),
        ));
    };
    let bytes = std::fs::read(path)?;
    if bytes.is_empty() || !flavor.accepts(&bytes) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} does not contain readable {} data",
                path.display(),
                flavor.file_extension().to_uppercase()
            ),
        ));
    }
    clipboard_import::stage(flavor, &bytes)
}

/// Which hardware an import asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSource {
    /// An ImageCaptureCore scanner.
    Scanner,
    /// An iPhone or iPad through Continuity Camera.
    Device,
    /// The Mac's own (or an attached) camera.
    Camera,
}

/// Whether the app may use the camera, as TCC sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraAccess {
    NotDetermined,
    Authorized,
    Denied,
    Restricted,
}

/// What a camera command does before any capture session exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraGate {
    Open,
    Ask,
    Refused,
}

/// Only an authorized camera opens; only an undecided one raises the system
/// prompt, and only because the user invoked a camera command.
pub fn camera_gate(access: CameraAccess) -> CameraGate {
    match access {
        CameraAccess::Authorized => CameraGate::Open,
        CameraAccess::NotDetermined => CameraGate::Ask,
        CameraAccess::Denied | CameraAccess::Restricted => CameraGate::Refused,
    }
}

/// Whether a still may be asked for. AVFoundation raises an Objective-C
/// exception when the session is stopped or has no active video connection.
pub fn camera_ready(running: bool, video_connected: bool) -> Result<(), &'static str> {
    if running && video_connected {
        Ok(())
    } else {
        Err("The camera is not ready to take a photo")
    }
}

/// The pill for a refused camera: names the permission and where to grant it.
pub fn camera_permission_notice() -> &'static str {
    "Camera permission is required — allow Omni Pane in System Settings › Privacy & Security › Camera"
}

impl DeviceSource {
    /// The pill raised when the system offers no such hardware.
    pub fn unavailable_notice(self) -> &'static str {
        match self {
            Self::Scanner => {
                "No scanner found — connect one, or add it in System Settings › Printers & Scanners"
            }
            Self::Device => {
                "No iPhone or iPad available — Continuity Camera needs a nearby device on the same Apple Account with Wi-Fi and Bluetooth on"
            }
            Self::Camera => "No camera found — connect one or use Import from iPhone or iPad",
        }
    }
}

/// What a device import came back with. Delivered files are temporary
/// copies the consumer owns. An iPhone or iPad delivery stays in memory, so
/// a consumer that must not leave plain copies (signatures) never does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceOutcome {
    Files(Vec<std::path::PathBuf>),
    Data {
        bytes: Vec<u8>,
        extension: &'static str,
    },
    Unavailable(&'static str),
    Failed(String),
    Cancelled,
}

impl DeviceOutcome {
    /// Write an in-memory delivery to a temporary file, for consumers that
    /// open files. Other outcomes pass through.
    pub fn into_files(self) -> Self {
        let Self::Data { bytes, extension } = self else {
            return self;
        };
        let written = new_delivery_dir().and_then(|dir| {
            let path = dir.join(format!("Import.{extension}"));
            std::fs::write(&path, bytes)?;
            Ok(path)
        });
        match written {
            Ok(path) => Self::Files(vec![path]),
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

/// A fresh temporary folder for one delivery, so concurrent imports never
/// share file names.
pub fn new_delivery_dir() -> std::io::Result<std::path::PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default();
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir()
        .join("omni-device-import")
        .join(format!("{}-{nanos}-{next}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Turn delivered scans and photos into one PDF whose pages can be inserted
/// elsewhere, in delivery order. A single delivered PDF passes through.
pub fn delivery_as_pdf(files: &[std::path::PathBuf]) -> Result<std::path::PathBuf, String> {
    let is_pdf = |path: &std::path::PathBuf| flavor_for_file(path) == Some(MediaFlavor::Pdf);
    if let [only] = files
        && is_pdf(only)
    {
        return Ok(only.clone());
    }
    // A scanner set to PDF output writes one document; mixing it with loose
    // images would silently drop pages, so refuse.
    if files.iter().any(is_pdf) {
        return Err("Choose either PDF or image output for one scan".to_owned());
    }
    let layout = crate::images_to_pdf::Layout::from_values(&Default::default());
    let bytes = crate::images_to_pdf::write(files, &layout, &|| false)?;
    let path = new_delivery_dir()
        .map_err(|error| error.to_string())?
        .join("Scanned Pages.pdf");
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_output(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn each_capture_target_builds_the_screencapture_arguments() {
        let output = temp_output("omni-461-shot.png");
        // Selection: interactive crosshair (cancel with Esc), no sound.
        assert_eq!(
            capture_arguments(CaptureTarget::Selection, &output),
            vec![
                "-i".to_owned(),
                "-t".to_owned(),
                "png".to_owned(),
                output.display().to_string(),
            ]
        );
        // Window: interactive, starting in window-selection mode.
        assert_eq!(
            capture_arguments(CaptureTarget::Window, &output),
            vec![
                "-i".to_owned(),
                "-W".to_owned(),
                "-t".to_owned(),
                "png".to_owned(),
                output.display().to_string(),
            ]
        );
        // Entire screen: immediate and silent, no interaction.
        assert_eq!(
            capture_arguments(CaptureTarget::EntireScreen, &output),
            vec![
                "-x".to_owned(),
                "-t".to_owned(),
                "png".to_owned(),
                output.display().to_string(),
            ]
        );
    }

    #[test]
    fn every_target_has_a_menu_label() {
        assert_eq!(
            CaptureTarget::Selection.label(),
            "Take Screenshot from Selection"
        );
        assert_eq!(CaptureTarget::Window.label(), "Take Screenshot from Window");
        assert_eq!(
            CaptureTarget::EntireScreen.label(),
            "Take Screenshot from Entire Screen"
        );
    }

    #[test]
    fn classification_accepts_only_a_real_png_output() {
        // A clean run: exit 0 and a PNG on disk.
        let output = temp_output("omni-461-classify-ok.png");
        std::fs::write(&output, b"\x89PNG\r\n\x1a\npixels").unwrap();
        assert!(matches!(
            classify_capture(0, &output),
            CaptureResult::Captured
        ));
        std::fs::remove_file(&output).unwrap();
    }

    #[test]
    fn classification_treats_exit_one_without_output_as_a_cancellation() {
        // The user pressed Esc in the interactive modes: exit 1, no file —
        // no stray tab and no error pill must follow.
        let missing = temp_output("omni-461-classify-cancel.png");
        let _ = std::fs::remove_file(&missing);
        assert!(matches!(
            classify_capture(1, &missing),
            CaptureResult::Cancelled
        ));
    }

    #[test]
    fn classification_refuses_junk_or_missing_output() {
        let missing = temp_output("omni-461-classify-missing.png");
        let _ = std::fs::remove_file(&missing);
        assert!(matches!(
            classify_capture(1, &missing),
            CaptureResult::Cancelled
        ));
        assert!(matches!(
            classify_capture(0, &missing),
            CaptureResult::Failed
        ));
        let junk = temp_output("omni-461-classify-junk.png");
        std::fs::write(&junk, b"not a png").unwrap();
        assert!(matches!(classify_capture(0, &junk), CaptureResult::Failed));
        std::fs::remove_file(&junk).unwrap();
    }

    #[test]
    fn the_permission_gate_requites_only_denied_preflight() {
        assert!(matches!(
            capture_gate(ScreenCapturePermission::Granted),
            CaptureGate::Ready
        ));
        assert!(matches!(
            capture_gate(ScreenCapturePermission::Denied),
            CaptureGate::PermissionRequired
        ));
    }

    #[test]
    fn the_denied_pill_names_the_settings_pane() {
        let pill = capture_permission_pill();
        assert!(pill.contains("Screen Recording"));
        assert!(pill.contains("System Settings"));
    }

    #[test]
    fn flavor_from_extension_maps_the_importable_suffixes() {
        assert_eq!(
            flavor_for_file(Path::new("scan.PNG")),
            Some(MediaFlavor::Png)
        );
        assert_eq!(
            flavor_for_file(Path::new("photo.jpeg")),
            Some(MediaFlavor::Jpeg)
        );
        assert_eq!(
            flavor_for_file(Path::new("photo.jpg")),
            Some(MediaFlavor::Jpeg)
        );
        assert_eq!(
            flavor_for_file(Path::new("scan.tiff")),
            Some(MediaFlavor::Tiff)
        );
        assert_eq!(
            flavor_for_file(Path::new("scan.tif")),
            Some(MediaFlavor::Tiff)
        );
        assert_eq!(
            flavor_for_file(Path::new("scan.pdf")),
            Some(MediaFlavor::Pdf)
        );
        assert_eq!(flavor_for_file(Path::new("notes.txt")), None);
        assert_eq!(flavor_for_file(Path::new("no-extension")), None);
    }

    #[test]
    fn import_file_stages_only_probe_valid_files() {
        // Staging uses the shared directory's Untitled names, so this
        // runs under the same serialization lock as #460's staging tests.
        crate::device_import::with_clean_staging_for_tests(&["Untitled.png"], || {
            // A real PNG payload under a .png name stages like a clipboard
            // import: unique Untitled name, bytes intact.
            let dir = std::env::temp_dir().join(format!("omni-461-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let source = dir.join("capture.png");
            std::fs::write(&source, b"\x89PNG\r\n\x1a\npixels").unwrap();
            let staged = import_file(&source).expect("stage");
            assert_eq!(staged.flavor, MediaFlavor::Png);
            assert_eq!(
                staged.path.parent(),
                Some(crate::clipboard_import::staging_dir().as_path())
            );
            assert_eq!(
                std::fs::read(&staged.path).unwrap(),
                b"\x89PNG\r\n\x1a\npixels"
            );
            crate::clipboard_import::remove_staged(&staged.path);

            // A .png name carrying junk is refused: the bytes decide.
            let junk = dir.join("junk.png");
            std::fs::write(&junk, b"not really png").unwrap();
            assert!(import_file(&junk).is_err());

            // A suffix with no flavor is refused before any read.
            let text = dir.join("notes.txt");
            std::fs::write(&text, b"words").unwrap();
            assert!(import_file(&text).is_err());

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn a_still_needs_a_running_session_and_a_live_video_connection() {
        assert_eq!(camera_ready(true, true), Ok(()));
        for (running, connected) in [(false, true), (true, false), (false, false)] {
            assert!(camera_ready(running, connected).is_err());
        }
    }

    #[test]
    fn only_an_authorized_camera_opens_and_only_an_undecided_one_asks() {
        use CameraAccess::*;
        assert_eq!(camera_gate(Authorized), CameraGate::Open);
        assert_eq!(camera_gate(NotDetermined), CameraGate::Ask);
        for refused in [Denied, Restricted] {
            assert_eq!(camera_gate(refused), CameraGate::Refused);
        }
        assert!(camera_permission_notice().contains("Privacy & Security › Camera"));
        assert!(DeviceSource::Camera.unavailable_notice().contains("camera"));
    }

    #[test]
    fn delivered_images_become_one_pdf_page_each() {
        let dir = new_delivery_dir().unwrap();
        let pages: Vec<_> = ["a.png", "b.png"]
            .iter()
            .map(|name| {
                let path = dir.join(name);
                image::RgbaImage::from_pixel(10, 20, image::Rgba([0, 0, 0, 255]))
                    .save(&path)
                    .unwrap();
                path
            })
            .collect();
        let pdf = delivery_as_pdf(&pages).unwrap();
        let document = lopdf::Document::load(&pdf).unwrap();
        assert_eq!(document.get_pages().len(), 2);
    }

    #[test]
    fn a_single_delivered_pdf_passes_through_and_mixtures_refuse() {
        let pdf = std::path::PathBuf::from("scan.pdf");
        assert_eq!(delivery_as_pdf(std::slice::from_ref(&pdf)).unwrap(), pdf);
        assert!(delivery_as_pdf(&[pdf, "a.png".into()]).is_err());
    }
}
