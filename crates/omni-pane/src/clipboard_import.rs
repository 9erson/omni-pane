//! The macOS pasteboard half of New from Clipboard (#460): read the
//! general pasteboard's flavor list, pick the one importable flavor with
//! [`omni_core::clipboard_import::detect`] (images before PDF), fetch its
//! payload and re-check the bytes before anything opens a tab. All the
//! decision logic is omni-core's; this module is only the thin AppKit
//! bridge plus the fixture seam the tests and the applicability gate read
//! through.
//!
//! Under `cfg(test)` the real pasteboard is never touched: automated runs
//! install a [`pasteboard_fixture`] whose flavor/data pairs stand in for a
//! clipboard snapshot, so palette gating and windowed dispatch tests are
//! deterministic regardless of what the developer's real clipboard holds.

use omni_core::clipboard_import::{self, MediaFlavor};

/// A clipboard snapshot: every flavor/data pair the source offers. The
/// real pasteboard is read through this same shape. Thread-local so
/// parallel tests never see each other's clipboard.
#[cfg(test)]
pub(crate) fn pasteboard_fixture(entries: Vec<(String, Vec<u8>)>) {
    FIXTURE.with_borrow_mut(|slot| *slot = Some(entries));
}

#[cfg(test)]
thread_local! {
    static FIXTURE: std::cell::RefCell<Option<Vec<(String, Vec<u8>)>>> =
        const { std::cell::RefCell::new(None) };
}

/// Read the general pasteboard as flavor/data pairs. Under `cfg(test)`
/// this is the installed fixture; a real run reads `NSPasteboard`.
fn snapshot() -> Vec<(String, Vec<u8>)> {
    #[cfg(test)]
    {
        return FIXTURE.with_borrow(Clone::clone).unwrap_or_default();
    }
    #[cfg(not(test))]
    {
        let pasteboard = objc2_app_kit::NSPasteboard::generalPasteboard();
        let Some(types) = pasteboard.types() else {
            return Vec::new();
        };
        types
            .to_vec()
            .into_iter()
            .filter_map(|flavor| {
                let flavor = flavor.to_string();
                pasteboard
                    .dataForType(&objc2_foundation::NSString::from_str(&flavor))
                    .map(|data| (flavor, data.to_vec()))
            })
            .collect()
    }
}

/// The importable media on the clipboard, if any: flavor choice by the
/// shared preference order, payload re-checked with the magic-number
/// probe (a flavor that advertises PNG but carries text must not open a
/// broken tab). Falls through flavors in preference order, so a PNG entry
/// with corrupted bytes can still land on a valid TIFF offering.
pub(crate) fn clipboard_media() -> Option<(MediaFlavor, Vec<u8>)> {
    let entries = snapshot();
    let flavors: Vec<&str> = entries.iter().map(|(flavor, _)| flavor.as_str()).collect();
    for flavor in clipboard_import::offered(&flavors) {
        if let Some((_, bytes)) = entries
            .iter()
            .find(|(name, _)| name == flavor.pasteboard_type())
            && clipboard_import::importable(flavor, bytes)
        {
            return Some((flavor, bytes.clone()));
        }
    }
    None
}

/// Whether the clipboard offers importable media: the palette gate and the
/// File menu read this so the command is honestly absent when the
/// clipboard holds no compatible image or PDF.
pub(crate) fn clipboard_has_media() -> bool {
    clipboard_media().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_entry() -> (String, Vec<u8>) {
        ("public.png".to_owned(), b"\x89PNG\r\n\x1a\npixels".to_vec())
    }

    fn pdf_entry() -> (String, Vec<u8>) {
        ("com.adobe.pdf".to_owned(), b"%PDF-1.7\npages".to_vec())
    }

    /// Every test in this module runs against the fixture, never the real
    /// pasteboard; clear it first so ordering cannot leak state.
    fn clear_fixture() {
        pasteboard_fixture(Vec::new());
    }

    #[test]
    fn an_empty_clipboard_offers_no_media() {
        clear_fixture();
        assert!(!clipboard_has_media());
        assert!(clipboard_media().is_none());
    }

    #[test]
    fn a_text_only_clipboard_offers_no_media() {
        clear_fixture();
        pasteboard_fixture(vec![(
            "public.utf8-plain-text".to_owned(),
            b"just words".to_vec(),
        )]);
        assert!(!clipboard_has_media());
    }

    #[test]
    fn a_png_clipboard_yields_the_png_payload() {
        clear_fixture();
        let entry = png_entry();
        pasteboard_fixture(vec![entry.clone()]);
        assert_eq!(clipboard_media(), Some((MediaFlavor::Png, entry.1)));
        assert!(clipboard_has_media());
    }

    #[test]
    fn image_and_pdf_offerings_together_prefer_the_image() {
        clear_fixture();
        pasteboard_fixture(vec![pdf_entry(), png_entry()]);
        let (flavor, _) = clipboard_media().expect("media");
        assert_eq!(flavor, MediaFlavor::Png);
    }

    #[test]
    fn a_pdf_only_clipboard_yields_the_pdf() {
        clear_fixture();
        let entry = pdf_entry();
        pasteboard_fixture(vec![entry.clone()]);
        assert_eq!(clipboard_media(), Some((MediaFlavor::Pdf, entry.1)));
    }

    #[test]
    fn corrupted_payload_falls_through_to_a_valid_lower_preference_flavor() {
        clear_fixture();
        pasteboard_fixture(vec![
            ("public.png".to_owned(), b"not really png".to_vec()),
            pdf_entry(),
        ]);
        let (flavor, _) = clipboard_media().expect("media");
        assert_eq!(flavor, MediaFlavor::Pdf);
    }

    #[test]
    fn all_flavors_advertised_but_all_payloads_corrupted_is_no_media() {
        clear_fixture();
        pasteboard_fixture(vec![
            ("public.png".to_owned(), b"junk".to_vec()),
            ("com.adobe.pdf".to_owned(), b"junk".to_vec()),
        ]);
        assert!(!clipboard_has_media());
    }
}
