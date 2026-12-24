//! New from Clipboard (#460): the GPUI-free half of reading image or PDF
//! data off the macOS pasteboard and staging it as an unsaved, saveable
//! tab's content.
//!
//! [`detect`] maps a pasteboard flavor list to the one flavor the command
//! imports — image flavors first (PNG, TIFF, JPEG, in the ticket's listing
//! order), then PDF — so a copy that offers several flavors always lands
//! deterministically. [`MediaFlavor::accepts`] re-checks the bytes with a
//! magic-number probe: pasteboard flavors advertise intent, and a flavor
//! whose payload cannot possibly decode must not open a broken tab.
//! [`stage`] writes the accepted bytes to a uniquely named file in a
//! dedicated staging directory so a normal path-backed viewer tab can
//! display them while the tab still counts as unsaved. Everything here is
//! pure file/model work: the pasteboard access itself lives behind the
//! pane's seam.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::viewer::ViewerKind;

/// A pasteboard flavor the New from Clipboard command can import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFlavor {
    Png,
    Tiff,
    Jpeg,
    Pdf,
}

impl MediaFlavor {
    /// The macOS uniform type identifier this flavor reads from the
    /// pasteboard.
    pub fn pasteboard_type(self) -> &'static str {
        match self {
            Self::Png => "public.png",
            Self::Tiff => "public.tiff",
            Self::Jpeg => "public.jpeg",
            Self::Pdf => "com.adobe.pdf",
        }
    }

    /// The file extension the staged file (and the suggested Save As name)
    /// carries.
    pub fn file_extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Tiff => "tiff",
            Self::Jpeg => "jpg",
            Self::Pdf => "pdf",
        }
    }

    /// The viewer kind a tab over this flavor's staged file opens as.
    pub fn viewer_kind(self) -> ViewerKind {
        match self {
            Self::Png | Self::Tiff | Self::Jpeg => ViewerKind::Image,
            Self::Pdf => ViewerKind::Pdf,
        }
    }

    /// Whether `bytes` plausibly is this flavor's content: every format
    /// here has a magic number at offset 0, so the probe is exact enough
    /// to refuse flavor payloads that would only decode as garbage.
    pub fn accepts(self, bytes: &[u8]) -> bool {
        let starts_with = |magic: &[u8]| bytes.starts_with(magic);
        match self {
            Self::Png => starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => starts_with(b"\xff\xd8\xff"),
            // TIFF: little-endian ("II", 49 49) or big-endian ("MM", 4d 4d)
            // byte order mark, each followed by the fixed magic 42.
            Self::Tiff => {
                (starts_with(b"II") && bytes.get(2) == Some(&42))
                    || (starts_with(b"MM") && bytes.get(2) == Some(&0))
            }
            Self::Pdf => starts_with(b"%PDF-"),
        }
    }
}

/// The flavors a pasteboard offering `flavors` could import, in the
/// ticket's preference order: images (PNG, TIFF, JPEG) before PDF.
pub fn offered(flavors: &[&str]) -> Vec<MediaFlavor> {
    const PREFERENCE: [MediaFlavor; 4] = [
        MediaFlavor::Png,
        MediaFlavor::Tiff,
        MediaFlavor::Jpeg,
        MediaFlavor::Pdf,
    ];
    PREFERENCE
        .into_iter()
        .filter(|flavor| flavors.contains(&flavor.pasteboard_type()))
        .collect()
}

/// The flavor to import from a pasteboard offering `flavors` — the first
/// in [`offered`]'s preference order. `None` when the clipboard holds no
/// compatible media at all — the honest absent/disabled state the command
/// reports.
pub fn detect(flavors: &[&str]) -> Option<MediaFlavor> {
    offered(flavors).into_iter().next()
}

/// A flavor's data read off the pasteboard, judged importable.
pub fn importable(flavor: MediaFlavor, bytes: &[u8]) -> bool {
    !bytes.is_empty() && flavor.accepts(bytes)
}

/// A staged clipboard import: the on-disk file a viewer tab opens over
/// while the tab itself still counts as unsaved. The file lives until the
/// tab is saved elsewhere (the destination then owns the bytes) or
/// discarded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedImport {
    pub path: PathBuf,
    pub flavor: MediaFlavor,
}

/// The directory staged imports live in; a dedicated sibling of the
/// system temp dir so folder-scoped viewer behaviors never see arbitrary
/// temp files.
pub fn staging_dir() -> PathBuf {
    std::env::temp_dir().join("omni-clipboard")
}

/// The untitled file name a staged import carries: `Untitled.png`, or
/// `Untitled-2.png` when that name is taken (Preview's own convention).
pub fn staged_file_name(flavor: MediaFlavor, taken: &dyn Fn(&str) -> bool) -> String {
    let base = "Untitled";
    let extension = flavor.file_extension();
    if !taken(&format!("{base}.{extension}")) {
        return format!("{base}.{extension}");
    }
    for n in 2.. {
        let name = format!("{base}-{n}.{extension}");
        if !taken(&name) {
            return name;
        }
    }
    unreachable!("the natural numbers do not run out")
}

/// Write `bytes` for `flavor` to a unique file in the staging directory.
/// Fails honestly when the write itself fails; the caller decides what the
/// pill says.
pub fn stage(flavor: MediaFlavor, bytes: &[u8]) -> std::io::Result<StagedImport> {
    let dir = staging_dir();
    std::fs::create_dir_all(&dir)?;
    let name = staged_file_name(flavor, &|name: &str| dir.join(name).exists());
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(StagedImport { path, flavor })
}

/// Delete a staged file left behind by a discarded or promoted import.
/// Missing files are already gone — a successful cleanup either way.
pub fn remove_staged(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            note_cleanup_failure(path, &error);
        }
    }
}

/// A leftover staged file that would not delete is only worth an
/// observability note (user data stays local; a stray temp file is not a
/// user-facing failure).
fn note_cleanup_failure(path: &Path, error: &std::io::Error) {
    crate::observability::error(
        "omni_core::clipboard_import",
        "staged_import_cleanup_error",
        format!("Failed to remove staged clipboard import: {error}"),
        Some(serde_json::json!({ "path": path.display().to_string() })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nrest-of-image";
    const TIFF_BYTES: &[u8] = b"II\x2a\x00rest";
    const JPEG_BYTES: &[u8] = b"\xff\xd8\xff\xe0rest";
    const PDF_BYTES: &[u8] = b"%PDF-1.7\nrest";

    #[test]
    fn detection_prefers_images_over_pdf_in_the_ticket_order() {
        // A copy that offers everything lands on the first listed image
        // flavor (PNG), never the PDF.
        assert_eq!(
            detect(&["com.adobe.pdf", "public.tiff", "public.png", "public.jpeg"]),
            Some(MediaFlavor::Png)
        );
        // Within images the ticket lists PNG, then TIFF, then JPEG.
        assert_eq!(
            detect(&["public.tiff", "public.jpeg"]),
            Some(MediaFlavor::Tiff)
        );
        assert_eq!(detect(&["public.jpeg"]), Some(MediaFlavor::Jpeg));
        // PDF only when no image flavor exists.
        assert_eq!(detect(&["com.adobe.pdf"]), Some(MediaFlavor::Pdf));
    }

    #[test]
    fn detection_is_honestly_absent_for_incompatible_clipboards() {
        assert_eq!(detect(&[]), None);
        assert_eq!(detect(&["public.utf8-plain-text"]), None);
        assert_eq!(detect(&["public.rtf", "public.html"]), None);
    }

    #[test]
    fn offered_lists_every_compatible_flavor_in_preference_order() {
        assert_eq!(
            offered(&["com.adobe.pdf", "public.jpeg", "public.tiff", "public.png"]),
            vec![
                MediaFlavor::Png,
                MediaFlavor::Tiff,
                MediaFlavor::Jpeg,
                MediaFlavor::Pdf,
            ]
        );
        assert_eq!(offered(&["public.utf8-plain-text"]), Vec::new());
        assert_eq!(
            detect(&["com.adobe.pdf"]),
            offered(&["com.adobe.pdf"]).into_iter().next()
        );
    }

    #[test]
    fn every_flavor_knows_its_type_extension_and_viewer() {
        let cases = [
            (MediaFlavor::Png, "public.png", "png"),
            (MediaFlavor::Tiff, "public.tiff", "tiff"),
            (MediaFlavor::Jpeg, "public.jpeg", "jpg"),
            (MediaFlavor::Pdf, "com.adobe.pdf", "pdf"),
        ];
        for (flavor, uti, extension) in cases {
            assert_eq!(flavor.pasteboard_type(), uti);
            assert_eq!(flavor.file_extension(), extension);
            let kind = flavor.viewer_kind();
            assert_eq!(
                matches!(kind, ViewerKind::Image) != matches!(kind, ViewerKind::Pdf),
                true
            );
        }
        assert_eq!(MediaFlavor::Pdf.viewer_kind(), ViewerKind::Pdf);
    }

    #[test]
    fn magic_bytes_gate_each_flavor() {
        assert!(MediaFlavor::Png.accepts(PNG_BYTES));
        assert!(MediaFlavor::Tiff.accepts(TIFF_BYTES));
        assert!(MediaFlavor::Tiff.accepts(b"MM\x00\x2a"));
        assert!(MediaFlavor::Jpeg.accepts(JPEG_BYTES));
        assert!(MediaFlavor::Pdf.accepts(PDF_BYTES));
        // Cross-flavor payloads are refused: the flavor list advertises
        // intent, the bytes decide.
        assert!(!MediaFlavor::Png.accepts(PDF_BYTES));
        assert!(!MediaFlavor::Pdf.accepts(PNG_BYTES));
        assert!(!MediaFlavor::Jpeg.accepts(TIFF_BYTES));
        assert!(!MediaFlavor::Tiff.accepts(PNG_BYTES));
        // Truncated headers and empty payloads are refused too.
        assert!(!MediaFlavor::Png.accepts(b"\x89PNG"));
        assert!(!MediaFlavor::Tiff.accepts(b"IIxx"));
        assert!(!MediaFlavor::Jpeg.accepts(&[]));
        assert!(!MediaFlavor::Pdf.accepts(b"%PDF"));
    }

    #[test]
    fn importable_refuses_empty_payloads() {
        assert!(importable(MediaFlavor::Pdf, PDF_BYTES));
        assert!(importable(MediaFlavor::Png, PNG_BYTES));
        assert!(!importable(MediaFlavor::Pdf, &[]));
        assert!(!importable(MediaFlavor::Png, &[]));
    }

    /// The staging directory is shared (it is the app's real one), so the
    /// two name-sensitive staging tests hold a lock against each other and
    /// clear stale "Untitled" names a crashed earlier run may have left.
    fn with_clean_staging(rule_out: &[&str], run: impl FnOnce()) {
        static STAGING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = STAGING_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for name in rule_out {
            let _ = std::fs::remove_file(staging_dir().join(name));
        }
        run();
    }

    #[test]
    fn staging_writes_bytes_under_the_untitled_name() {
        with_clean_staging(&["Untitled.png"], || {
            let staged = stage(MediaFlavor::Png, PNG_BYTES).expect("stage");
            assert_eq!(staged.flavor, MediaFlavor::Png);
            assert_eq!(staged.path.parent(), Some(staging_dir().as_path()));
            assert_eq!(
                staged.path.file_name().and_then(|n| n.to_str()),
                Some("Untitled.png")
            );
            assert_eq!(std::fs::read(&staged.path).unwrap(), PNG_BYTES);
            remove_staged(&staged.path);
            assert!(!staged.path.exists());
        });
    }

    #[test]
    fn staging_picks_the_next_free_untitled_number_and_keeps_extension() {
        with_clean_staging(&["Untitled.pdf", "Untitled-2.pdf", "Untitled.png"], || {
            let first = stage(MediaFlavor::Pdf, PDF_BYTES).unwrap();
            assert_eq!(
                first.path.file_name().and_then(|n| n.to_str()),
                Some("Untitled.pdf")
            );
            let second = stage(MediaFlavor::Pdf, PDF_BYTES).unwrap();
            assert_eq!(
                second.path.file_name().and_then(|n| n.to_str()),
                Some("Untitled-2.pdf"),
                "an occupied name numbers the next staged copy"
            );
            // A different flavor never collides with another's numbering.
            let png = stage(MediaFlavor::Png, PNG_BYTES).unwrap();
            assert_eq!(
                png.path.file_name().and_then(|n| n.to_str()),
                Some("Untitled.png")
            );
            for path in [&first.path, &second.path, &png.path] {
                remove_staged(path);
                assert!(!path.exists());
            }
        });
    }

    #[test]
    fn removing_a_missing_staged_file_is_not_an_error() {
        let missing = staging_dir().join("omni-460-does-not-exist.tmp");
        remove_staged(&missing);
    }

    #[test]
    fn staged_naming_skips_taken_names() {
        let taken = |name: &str| name == "Untitled.png" || name == "Untitled-2.png";
        assert_eq!(staged_file_name(MediaFlavor::Png, &taken), "Untitled-3.png");
        let none = |_: &str| false;
        assert_eq!(staged_file_name(MediaFlavor::Tiff, &none), "Untitled.tiff");
    }
}
