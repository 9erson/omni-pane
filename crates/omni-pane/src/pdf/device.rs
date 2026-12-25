//! Insert Pages from Scanner (#423): scans from the shared device import
//! become PDF pages and go through the same probe and undoable edit as
//! Insert Pages from File.

use super::*;
use omni_core::device_import::{DeviceOutcome, DeviceSource, delivery_as_pdf};

impl PdfView {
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
                Ok(DeviceOutcome::Cancelled) | Err(_) => Ok(None),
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
        h.settle(|view| !view.page_mutation && view.page_sizes.len() == 3);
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
