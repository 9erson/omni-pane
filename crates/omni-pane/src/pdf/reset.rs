//! The one reset (#711): opening, reloading, reverting and failing to open
//! all leave the view as if no document had been here. What belongs to the
//! person or the window stays: zoom, the page to return to, layout,
//! personal bookmarks, open rails and an unsaved keyword draft.

use super::*;

impl PdfView {
    /// Drop everything that belonged to the document. Answers still on
    /// their way for it change nothing from here on.
    pub(super) fn reset_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        self.session.reset();
        self.bump_raster_generation();

        // The document itself.
        self.probed = false;
        // The reload restarts the loading clock (#776): a stale one would
        // flash "Loading…" on the first frame.

        self.error = None;
        self.info = DocumentInfo::default();
        self.title = None;
        self.author = None;
        self.file_size = 0;
        self.page_sizes.clear();
        self.page_labels = Default::default();
        self.reset_inspector();

        // What was drawn or read from its pages.
        for image in self.thumbnails.clear() {
            cx.drop_image(image, Some(window));
        }
        for image in self.page_cache.clear() {
            cx.drop_image(image, Some(window));
        }
        loupe::invalidate(self, Some(window), cx);
        self.zoom_debounce = None;
        self.settled_scale_key = None;
        self.settled_display_scale = None;
        self.page_info.clear();
        self.text_cache.clear();
        self.text_in_flight.clear();
        self.link_cache.clear();
        self.clear_selection();
        self.last_press_point = None;
        self.clear_search(window, cx);

        // Panels over it. A dialog whose write is running has to stay to
        // show the result.
        if !self.is_saving() {
            self.permission_dialog = None;
            self.sign_panel = None;
        }
        self.stamp_panel = None;
        self.organize = None;
        self.search_panel = None;
        self.redaction_queue = Default::default();
        self.redaction_confirm = None;
        self.exporting = None;
        self.export_format = None;
        self.next_batch = None;
        self.ocr.review = None;
        self.crop = None;
        self.bookmark_editing = None;

        // What was being said about it.
        self.export_message = None;
        self.edit_status = None;
        self.kept_reason = None;
        self.reloaded_status = None;

        // Edits in the making.
        self.rail_selection.clear();
        self.rail_drag = None;
        self.rail_did_drag = false;
        self.markup.clear();
        self.markup_request = None;
        self.note_editing = None;
        self.pending_note_page = None;
        self.draw_tool = None;
        self.redact_tool = false;
        self.draw_draft = None;
        self.poly_points.clear();
        self.selected_shape = None;
        self.shape_drag = None;
        self.shape_text_editing = None;
        self.shape_text_draft = false;
        self.selected_signature = None;
        self.signature_drag = None;
        self.forms.reset();
    }

    /// Clear the matches and close the find bar.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = false;
        self.search_generation += 1;
        self.active_search_gen
            .store(self.search_generation, Ordering::Relaxed);
        self.search_matches.clear();
        self.matches_by_page.clear();
        self.active_match = None;
        if self.search_open {
            self.search_open = false;
            self.search_input
                .update(cx, |input, cx| input.set_text("", window, cx));
            window.focus(&self.shell.focus, cx);
        }
    }
}
