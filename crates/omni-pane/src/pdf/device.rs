//! The PDF viewer's consumers of the shared device import. Insert Pages from
//! Scanner (#423): scans become PDF pages and go through the same probe and
//! undoable edit as Insert Pages from File. Signature capture (#444): an
//! iPhone or iPad photo is traced in memory into the capture panel.

use super::*;
use omni_core::device_import::{DeviceOutcome, DeviceSource, delivery_as_pdf};
use omni_core::pdf_signature::SignatureContent;

/// A traced signature's strokes in the capture box's normalized space,
/// fitted and centred without distortion.
pub(super) fn preview_strokes(content: &SignatureContent, box_aspect: f64) -> Vec<Vec<(f64, f64)>> {
    let SignatureContent::Ink { strokes, aspect } = content else {
        return Vec::new();
    };
    let (w, h) = if *aspect > box_aspect {
        (1., box_aspect / aspect)
    } else {
        (aspect / box_aspect, 1.)
    };
    strokes
        .iter()
        .map(|stroke| {
            stroke
                .iter()
                .map(|(x, y)| ((1. - w) / 2. + x * w, (1. - h) / 2. + y * h))
                .collect()
        })
        .collect()
}

impl PdfView {
    /// Open the capture panel and fill it from a camera, iPhone or iPad
    /// photo. The user still reviews it and chooses Save & Place.
    pub(super) fn capture_signature_from_device(
        &mut self,
        source: DeviceSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_signature_capture(window, cx);
        if self.signature_capture.is_none() {
            return;
        }
        self.set_capture_mode(signatures::CaptureMode::Draw, cx);
        let outcome = crate::device_import::request(source, false, window, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let result = match outcome.await {
                Ok(DeviceOutcome::Data { bytes, .. }) => cx
                    .background_executor()
                    .spawn(async move { omni_core::signature_photo::ink_from_photo(&bytes) })
                    .await
                    .map(Some)
                    .ok_or_else(|| {
                        "No signature found · photograph dark ink on plain paper".to_owned()
                    }),
                Ok(DeviceOutcome::Unavailable(notice)) => Err(notice.to_owned()),
                Ok(DeviceOutcome::Failed(reason)) => Err(format!("Capture failed: {reason}")),
                // Photos arrive in memory.
                Ok(DeviceOutcome::Cancelled | DeviceOutcome::Files(_)) | Err(_) => Ok(None),
            };
            let _ = weak.update_in(cx, |this, _, cx| {
                // A panel closed in the meantime drops the photo.
                let Some(panel) = &mut this.signature_capture else {
                    return;
                };
                match result {
                    Ok(Some(content)) => {
                        panel.capture.clear();
                        panel.imported = Some(content);
                        panel.status = None;
                    }
                    Ok(None) => {}
                    Err(reason) => panel.status = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn scan_and_insert_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            self.rail = Some(Rail::Thumbnails);
            cx.notify();
            return;
        }
        let at = self.insert_position();
        let generation = self.shell.watch.generation();
        self.edit_status = Some("Looking for scanners…".to_owned());
        cx.notify();
        let outcome = crate::device_import::request(DeviceSource::Scanner, false, window, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let result = match outcome.await {
                Ok(DeviceOutcome::Files(files)) => cx
                    .background_executor()
                    .spawn(async move { delivery_as_pdf(&files) })
                    .await
                    .map(Some),
                Ok(DeviceOutcome::Unavailable(notice)) => Err(notice.to_owned()),
                Ok(DeviceOutcome::Failed(reason)) => Err(format!("Scan failed: {reason}")),
                // Scanners deliver files.
                Ok(DeviceOutcome::Cancelled | DeviceOutcome::Data { .. }) | Err(_) => Ok(None),
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                this.edit_status = None;
                match result {
                    // The pages were scanned for the document as it was.
                    Ok(Some(_)) if !this.shell.watch.fresh(generation) => {
                        this.edit_status =
                            Some("The PDF changed · scan the pages again".to_owned());
                    }
                    // The edit session keeps reading this file, so it stays.
                    Ok(Some(path)) => this.insert_pages_from_file(path, at, window, cx),
                    Ok(None) => {}
                    Err(reason) => this.edit_status = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::form_window_tests::Harness;
    use super::*;
    use crate::device_import::{device_fixture, device_requests};
    use crate::viewer_commands::PdfCommand;
    use gpui::TestAppContext;
    use omni_core::device_import::new_delivery_dir;

    #[gpui::test]
    fn a_phone_photo_fills_the_panel_and_saves_as_encrypted_strokes(cx: &mut TestAppContext) {
        use omni_core::signature_store::{SignatureKeyProvider, SignatureStore};
        struct TestKey;
        impl SignatureKeyProvider for TestKey {
            fn master_key(&self) -> Result<[u8; 32], String> {
                Ok([7; 32])
            }
        }
        let Some(mut h) = Harness::open(
            cx,
            "photo",
            &super::super::form_window_tests::build_flat_test_pdf(),
        ) else {
            return;
        };
        h.settle(|view| view.probed && view.page_sizes.len() == 1);
        let store = tempfile::tempdir().unwrap();
        crate::files::set_test_signatures_dir(store.path().to_path_buf());
        let key = std::sync::Arc::new(TestKey);
        signatures::TEST_KEY_PROVIDER.with(|slot| *slot.borrow_mut() = Some(key.clone()));

        let photo = image::GrayImage::from_fn(200, 100, |x, y| {
            let ink = (20..180).contains(&x) && (47..53).contains(&y);
            image::Luma([if ink { 0 } else { 255 }])
        });
        let mut bytes = Vec::new();
        photo
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        for (command, source) in [
            (PdfCommand::CaptureSignatureFromCamera, DeviceSource::Camera),
            (PdfCommand::CaptureSignatureFromDevice, DeviceSource::Device),
        ] {
            device_fixture(DeviceOutcome::Data {
                bytes: bytes.clone(),
                extension: "png",
            });
            h.update(|view, window, cx| view.apply_pdf_command(command, window, cx));
            h.settle(|view| {
                view.signature_capture
                    .as_ref()
                    .is_some_and(|panel| panel.imported.is_some())
            });
            assert_eq!(device_requests().last(), Some(&(source, false)));
        }

        h.update(|view, window, cx| view.commit_signature_capture(window, cx));
        h.settle(|view| !view.session.is_busy() && view.session.pages()[0].signatures.len() == 1);
        let saved = SignatureStore::new(store.path(), key).load().unwrap();
        assert!(matches!(saved[0].content, SignatureContent::Ink { .. }));

        crate::files::clear_test_signatures_dir();
        signatures::TEST_KEY_PROVIDER.with(|slot| *slot.borrow_mut() = None);
    }

    fn scans(count: usize) -> Vec<PathBuf> {
        let dir = new_delivery_dir().unwrap();
        (0..count)
            .map(|index| {
                let path = dir.join(format!("Scan {index}.png"));
                image::RgbaImage::from_pixel(20, 30, image::Rgba([0, 0, 0, 255]))
                    .save(&path)
                    .unwrap();
                path
            })
            .collect()
    }

    #[gpui::test]
    fn scanned_pages_insert_as_one_undoable_edit(cx: &mut TestAppContext) {
        let Some(mut h) = Harness::open(
            cx,
            "scan",
            &super::super::form_window_tests::build_flat_test_pdf(),
        ) else {
            return;
        };
        h.settle(|view| view.probed && view.page_sizes.len() == 1);
        device_fixture(DeviceOutcome::Files(scans(2)));
        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::InsertPagesFromScanner, window, cx)
        });
        h.settle(|view| !view.session.is_busy() && view.page_sizes.len() == 3);
        assert!(h.read(|view| view.is_dirty() && view.can_undo()));
        assert_eq!(device_requests(), [(DeviceSource::Scanner, false)]);
    }

    #[gpui::test]
    fn no_scanner_shows_the_notice_and_changes_nothing(cx: &mut TestAppContext) {
        let Some(mut h) = Harness::open(
            cx,
            "noscan",
            &super::super::form_window_tests::build_flat_test_pdf(),
        ) else {
            return;
        };
        h.settle(|view| view.probed && view.page_sizes.len() == 1);
        let notice = DeviceSource::Scanner.unavailable_notice();
        device_fixture(DeviceOutcome::Unavailable(notice));
        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::InsertPagesFromScanner, window, cx)
        });
        h.settle(|view| view.edit_status.as_deref() == Some(notice));
        assert!(!h.read(|view| view.is_dirty()));
    }
}
