//! Signature capture, management and placement (#444): the capture panel
//! (draw in the box or type a name), the encrypted local library behind
//! it, and placed-signature interaction — selection, move, resize, delete
//! — mirroring the canvas shapes' story one cast over.
//!
//! The pure capture and placement models live in
//! `omni_core::pdf_signature`; the encrypted store in
//! `omni_core::signature_store` (Keychain-wrapped AES envelope, no
//! plain-text signature file on disk, nothing leaves the machine). This
//! module only feeds the models pointer points and routes the results
//! through the shared page-edit session, so placed signatures are
//! first-class undoable markup objects that survive ⌘S and bake into
//! Flatten PDF Copy as page content.

use super::device;
use super::*;
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_markup::baked_object_count;
use omni_core::pdf_signature::{
    SavedSignature, SignatureCapture, SignatureContent, SignatureFont, SignaturePlacement,
};
#[cfg(all(not(target_os = "macos"), test))]
use omni_core::signature_store::SyntheticKeyProvider;
use omni_core::signature_store::{SignatureKeyProvider, SignatureStore};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// The capture panel's two tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaptureMode {
    Draw,
    Type,
}

/// The capture panel's state (#444). The name and typed-text inputs live
/// on the view as entities; the panel carries everything else.
pub(super) struct SignaturePanel {
    pub mode: CaptureMode,
    pub capture: SignatureCapture,
    /// Strokes traced from an iPhone or iPad photo; they replace the drawn
    /// ink until the box is drawn in or cleared.
    pub imported: Option<SignatureContent>,
    pub font: SignatureFont,
    /// The panel's last status (save refusals), shown under the buttons.
    pub status: Option<String>,
}

impl Default for SignaturePanel {
    fn default() -> Self {
        Self {
            mode: CaptureMode::Draw,
            capture: SignatureCapture::new(),
            imported: None,
            font: SignatureFont::default(),
            status: None,
        }
    }
}

// Windowed tests install a synthetic key provider here so they never
// touch the real Keychain (thread-local: each test thread gets `None`).
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_KEY_PROVIDER: std::cell::RefCell<Option<Arc<dyn SignatureKeyProvider>>>
        = const { std::cell::RefCell::new(None) };
}

/// A live move or resize drag over a placed signature (#444): the press
/// point, the placement as it was, the drag mode, and the preview
/// geometry the overlay renders until release commits it.
pub(super) struct SignatureDrag {
    pub page: u32,
    pub index: usize,
    pub start: (f64, f64),
    pub original: SignaturePlacement,
    /// `Some(handle)` while resizing (`0` top-left … `3` bottom-right);
    /// `None` while moving.
    pub resize_handle: Option<usize>,
    pub preview: SignaturePlacement,
}

impl PdfView {
    // --- The encrypted library ---

    /// The signature store, created on first use: the macOS Keychain
    /// supplies the master key; the container in Application Support is
    /// always encrypted at rest.
    fn ensure_library(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.signature_store.is_some() {
            return Ok(());
        }
        #[cfg(test)]
        if let Some(provider) = TEST_KEY_PROVIDER.with(|slot| slot.borrow().clone()) {
            let store = SignatureStore::new(&crate::files::signatures_dir(), provider);
            match store.load() {
                Ok(signatures) => {
                    self.cache_signature_contents(&signatures);
                    self.saved_signatures = signatures;
                    self.signature_store = Some(Arc::new(store));
                    self.signature_error = None;
                    return Ok(());
                }
                Err(err) => {
                    self.signature_error = Some(err.to_string());
                    return Err(err.to_string());
                }
            }
        }
        #[cfg(target_os = "macos")]
        let provider: Arc<dyn SignatureKeyProvider> =
            Arc::new(omni_core::keychain::KeychainSignatureKeyProvider);
        #[cfg(all(not(target_os = "macos"), test))]
        let provider: Arc<dyn SignatureKeyProvider> = Arc::new(SyntheticKeyProvider([0u8; 32]));
        #[cfg(all(not(target_os = "macos"), not(test)))]
        {
            let reason = "Signature storage requires a platform keychain".to_owned();
            self.signature_error = Some(reason.clone());
            return Err(reason);
        }
        let _ = cx;
        let store = SignatureStore::new(&crate::files::signatures_dir(), provider);
        match store.load() {
            Ok(signatures) => {
                self.cache_signature_contents(&signatures);
                self.saved_signatures = signatures;
                self.signature_store = Some(Arc::new(store));
                self.signature_error = None;
                Ok(())
            }
            Err(err) => {
                self.signature_error = Some(err.to_string());
                Err(err.to_string())
            }
        }
    }

    /// Keep the id → content map in lockstep with the library, so already
    /// placed signatures keep baking even after their library entry is
    /// deleted.
    fn cache_signature_contents(&mut self, signatures: &[SavedSignature]) {
        for saved in signatures {
            self.signature_contents
                .insert(saved.id.clone(), saved.content.clone());
        }
    }

    /// Persist `signatures` as the whole library and refresh the caches.
    fn write_library(
        &mut self,
        signatures: Vec<SavedSignature>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.ensure_library(cx)?;
        let Some(store) = self.signature_store.clone() else {
            return Err("The signature library is unavailable".to_owned());
        };
        store.save(&signatures).map_err(|err| err.to_string())?;
        self.cache_signature_contents(&signatures);
        self.saved_signatures = signatures;
        self.signature_error = None;
        Ok(())
    }

    // --- The capture panel ---

    /// Open the capture panel (#444), loading the library first so the
    /// saved list is honest. The panel doubles as the manager.
    pub(super) fn open_signature_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        if !self.probed || self.error.is_some() {
            return;
        }
        if self.signature_capture.is_none() {
            if self.signature_name_input.is_none() {
                let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
                self.signature_name_input = Some(name);
            }
            if self.signature_typed_input.is_none() {
                let typed = cx.new(|cx| InputState::new(window, cx).placeholder("Type your name…"));
                self.signature_typed_input = Some(typed);
            }
            self.signature_capture = Some(SignaturePanel::default());
            self.signature_box_bounds = Rc::new(Cell::new(Bounds::default()));
        }
        if let Err(reason) = self.ensure_library(cx) {
            if let Some(panel) = &mut self.signature_capture {
                panel.status = Some(reason);
            }
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Close the panel and drop its draft.
    pub(super) fn close_signature_capture(&mut self, cx: &mut Context<Self>) {
        if self.signature_capture.take().is_some() {
            self.signature_capture_drawing = false;
            cx.notify();
        }
    }

    /// Switch the panel tab (Draw ⇄ Type).
    pub(super) fn set_capture_mode(&mut self, mode: CaptureMode, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.signature_capture {
            if panel.mode != mode {
                panel.mode = mode;
                panel.status = None;
                cx.notify();
            }
        }
    }

    /// Clear the capture box.
    pub(super) fn clear_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.signature_capture {
            panel.capture.clear();
            panel.imported = None;
            panel.status = None;
            cx.notify();
        }
    }

    /// Cycle the typed-signature font.
    pub(super) fn cycle_capture_font(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.signature_capture {
            panel.font = panel.font.cycle();
            cx.notify();
        }
    }

    /// Press inside the capture box: normalized into the box and handed
    /// to the pure capture model. Consumes nothing outside the box.
    pub(super) fn capture_press(&mut self, position: Point<Pixels>) {
        let Some(point) = self.capture_box_point(position) else {
            return;
        };
        if let Some(panel) = &mut self.signature_capture {
            panel.imported = None;
            panel.capture.press(point);
            self.signature_capture_drawing = true;
        }
    }

    /// Drag inside the capture box extends the current stroke.
    pub(super) fn capture_drag(&mut self, position: Point<Pixels>) {
        if !self.signature_capture_drawing {
            return;
        }
        let Some(point) = self.capture_box_point(position) else {
            return;
        };
        if let Some(panel) = &mut self.signature_capture {
            panel.capture.drag(point);
        }
    }

    /// Release commits the in-progress stroke.
    pub(super) fn capture_release(&mut self, cx: &mut Context<Self>) {
        if !self.signature_capture_drawing {
            return;
        }
        self.signature_capture_drawing = false;
        if let Some(panel) = &mut self.signature_capture {
            panel.capture.end_stroke();
        }
        cx.notify();
    }

    /// Map a surface position into the capture box's normalized space.
    /// `None` outside the box or before its bounds are painted.
    fn capture_box_point(&self, position: Point<Pixels>) -> Option<(f64, f64)> {
        let bounds = self.signature_box_bounds.get();
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return None;
        }
        let x = f64::from(position.x - bounds.origin.x);
        let y = f64::from(position.y - bounds.origin.y);
        let w = f64::from(bounds.size.width);
        let h = f64::from(bounds.size.height);
        // A little grace outside the border, like a real drawing box.
        const SLACK: f64 = 8.0;
        if x < -SLACK || y < -SLACK || x > w + SLACK || y > h + SLACK {
            return None;
        }
        Some((x.clamp(0., w) / w, y.clamp(0., h) / h))
    }

    /// Commit the panel: build the signature content, save it encrypted,
    /// and place it centered on the page being viewed. The panel stays
    /// open on refusal (with the reason) and closes on success.
    pub(super) fn commit_signature_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.signature_capture else {
            return;
        };
        let content = match panel.mode {
            CaptureMode::Draw => panel
                .imported
                .clone()
                .or_else(|| panel.capture.finish_ink()),
            CaptureMode::Type => {
                let text = self
                    .signature_typed_input
                    .as_ref()
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default();
                SignatureCapture::finish_typed(&text, panel.font)
            }
        };
        let Some(content) = content else {
            panel.status = Some(match panel.mode {
                CaptureMode::Draw => "Draw your signature in the box first".to_owned(),
                CaptureMode::Type => "Type your name first".to_owned(),
            });
            cx.notify();
            return;
        };
        let name = self
            .signature_name_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let name = if name.trim().is_empty() {
            "Signature".to_owned()
        } else {
            name.trim().chars().take(64).collect()
        };
        let saved = SavedSignature::new(name, content);
        let mut library = self.saved_signatures.clone();
        library.push(saved.clone());
        if let Err(reason) = self.write_library(library, cx) {
            if let Some(panel) = &mut self.signature_capture {
                panel.status = Some(reason);
            }
            cx.notify();
            return;
        }
        // Save succeeded: place it on the page being viewed and close.
        let page = self.current_page as usize;
        if let Err(reason) = self.place_signature_at(
            &saved,
            page,
            omni_core::pdf_signature::default_placement_rect(&saved.content),
            window,
            cx,
        ) {
            if let Some(panel) = &mut self.signature_capture {
                panel.status = Some(reason);
            }
            cx.notify();
            return;
        }
        // The inputs keep their drafts for the next capture; the panel
        // closes and the signature is now on the page.
        self.signature_capture = None;
        cx.notify();
    }

    // --- Management: place and delete from the library ---

    /// Place library entry `index` centered on the page being viewed.
    pub(super) fn place_saved_signature(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = self.ensure_library(cx) {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        let Some(saved) = self.saved_signatures.get(index).cloned() else {
            return;
        };
        let page = self.current_page as usize;
        if let Err(reason) = self.place_signature_at(
            &saved,
            page,
            omni_core::pdf_signature::default_placement_rect(&saved.content),
            window,
            cx,
        ) {
            self.edit_status = Some(reason);
            cx.notify();
        }
    }

    /// Permanently delete library entry `index` from the encrypted store.
    /// Already-placed copies on pages are unaffected: their content is
    /// cached by id, exactly so an old placement never breaks a save.
    pub(super) fn delete_saved_signature(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Err(reason) = self.ensure_library(cx) {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        if index >= self.saved_signatures.len() {
            return;
        }
        let mut library = self.saved_signatures.clone();
        library.remove(index);
        if let Err(reason) = self.write_library(library, cx) {
            self.edit_status = Some(reason);
            cx.notify();
        }
    }

    /// Place one signature on `page` through the shared session.
    fn place_signature_at(
        &mut self,
        saved: &SavedSignature,
        page: usize,
        rect: (f64, f64, f64, f64),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let placement = SignaturePlacement::new(saved.id.clone(), rect)
            .ok_or("The signature box is too small or off the page".to_owned())?;
        self.signature_contents
            .entry(saved.id.clone())
            .or_insert_with(|| saved.content.clone());
        self.apply_baked_markup_op(PdfEditOp::AddSignature { page, placement }, window, cx);
        Ok(())
    }

    // --- Placed-signature interaction (mirrors the shapes) ---

    /// One page's session signature list, or an empty one.
    pub(super) fn signature_list(&self, page: usize) -> Vec<SignaturePlacement> {
        self.session
            .pages()
            .get(page)
            .map(|p| p.signatures.clone())
            .unwrap_or_default()
    }

    /// A page's session flat-form overlay list (#446), or an empty one
    /// for out-of-range pages.
    pub(super) fn overlay_list(&self, page: usize) -> Vec<omni_core::pdf_forms::FormFieldOverlay> {
        self.session
            .pages()
            .get(page)
            .map(|p| p.form_overlays.clone())
            .unwrap_or_default()
    }

    /// Press with no tool active: a press near a selected signature's
    /// handles arms a resize; a press inside any signature selects and
    /// arms a move (topmost wins). Returns `true` when consumed.
    pub(super) fn signature_press(&mut self, position: Point<Pixels>) -> bool {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return false;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, false) else {
            return false;
        };
        let page = page as u32;
        let point = (f64::from(x), f64::from(y));
        let signatures = self.signature_list(page as usize);
        let tolerance = self.hit_tolerance(page as usize);
        // Resize handles own the press when their signature is selected.
        if let Some((sel_page, sel_index)) = self.selected_signature
            && sel_page == page
            && let Some(placement) = signatures.get(sel_index)
            && let Some(handle) =
                rect_handle_at(&placement.rect, point, self.handle_radius(page as usize))
        {
            let original = placement.clone();
            self.clear_selection();
            self.selection_drag = Some(page);
            self.signature_drag = Some(SignatureDrag {
                page,
                index: sel_index,
                start: point,
                original: original.clone(),
                resize_handle: Some(handle),
                preview: original,
            });
            return true;
        }
        // Topmost (last-drawn) signature wins.
        for (index, placement) in signatures.iter().enumerate().rev() {
            if placement.hit(point, tolerance) {
                let original = placement.clone();
                self.selected_signature = Some((page, index));
                self.clear_selection();
                self.selection_drag = Some(page);
                self.signature_drag = Some(SignatureDrag {
                    page,
                    index,
                    start: point,
                    original: original.clone(),
                    resize_handle: None,
                    preview: original,
                });
                return true;
            }
        }
        // A miss deselects but does not consume.
        self.selected_signature = None;
        false
    }

    /// Press-drag move over the armed signature drag.
    pub(super) fn signature_drag_move(&mut self, position: Point<Pixels>) {
        let Some(mapped) = self.pdf_page_point(position, true) else {
            return;
        };
        if let Some(drag) = &mut self.signature_drag
            && let (p, x, y) = mapped
            && p as u32 == drag.page
        {
            let point = (f64::from(x), f64::from(y));
            drag.preview = match drag.resize_handle {
                Some(handle) => drag
                    .original
                    .resized(handle, point)
                    .unwrap_or_else(|| drag.original.clone()),
                None => drag
                    .original
                    .moved(point.0 - drag.start.0, point.1 - drag.start.1),
            };
        }
    }

    /// Release commits the drag: a move or resize that changed the
    /// placement becomes one undoable `EditSignature`.
    pub(super) fn signature_drag_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.signature_drag.take() else {
            return;
        };
        self.selection_drag = None;
        if drag.preview == drag.original {
            cx.notify();
            return;
        }
        self.apply_baked_markup_op(
            PdfEditOp::EditSignature {
                page: drag.page as usize,
                index: drag.index,
                placement: drag.preview,
            },
            window,
            cx,
        );
    }

    /// Delete one placed signature through the shared session; the
    /// selection and later indices on the page repair after it.
    pub(super) fn delete_placed_signature(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_signature
            .is_some_and(|(p, i)| p == page && i == index)
        {
            self.selected_signature = None;
        }
        if let Some((sel_page, sel_index)) = self.selected_signature
            && sel_page == page
            && sel_index > index
        {
            self.selected_signature = Some((page, sel_index - 1));
        }
        self.apply_baked_markup_op(
            PdfEditOp::DeleteSignature {
                page: page as usize,
                index,
            },
            window,
            cx,
        );
    }

    /// Apply one shape-, signature- or redaction op (#443/#444/#445)
    /// through the shared page-edit session: the pure `PdfEditOp` keeps
    /// the dirty flag and history honest while the worker mutation
    /// carries the page's full post-op shape, signature and redaction
    /// lists plus the pre-op tail count, so one staged write redraws
    /// exactly the baked region.
    pub(super) fn apply_baked_markup_op(
        &mut self,
        op: PdfEditOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (page, tail, shapes, signatures, contents, redactions, overlays) = match &op {
            PdfEditOp::AddShape { page, shape } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = shapes.clone();
                next.push(shape.clone());
                (
                    *page as u32,
                    tail,
                    next,
                    signatures,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::EditShape { page, index, shape } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = shapes.clone();
                if *index < next.len() {
                    next[*index] = shape.clone();
                }
                (
                    *page as u32,
                    tail,
                    next,
                    signatures,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::DeleteShape { page, index } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = shapes.clone();
                if *index < next.len() {
                    next.remove(*index);
                }
                (
                    *page as u32,
                    tail,
                    next,
                    signatures,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::AddSignature { page, placement } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = signatures.clone();
                next.push(placement.clone());
                let contents = match self.signature_contents_for(&next) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let overlays = self.overlay_list(*page);
                (
                    *page as u32,
                    tail,
                    shapes,
                    next,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::EditSignature {
                page,
                index,
                placement,
            } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = signatures.clone();
                if *index < next.len() {
                    next[*index] = placement.clone();
                }
                let contents = match self.signature_contents_for(&next) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let overlays = self.overlay_list(*page);
                (
                    *page as u32,
                    tail,
                    shapes,
                    next,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::DeleteSignature { page, index } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let overlays = self.overlay_list(*page);
                let tail = shapes.len() + signatures.len() + redactions.len() + overlays.len();
                let mut next = signatures.clone();
                if *index < next.len() {
                    next.remove(*index);
                }
                let contents = match self.signature_contents_for(&next) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let overlays = self.overlay_list(*page);
                (
                    *page as u32,
                    tail,
                    shapes,
                    next,
                    contents,
                    redactions,
                    overlays,
                )
            }
            PdfEditOp::AddRedaction { page, marks } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let overlays = self.overlay_list(*page);
                let tail = shapes.len()
                    + signatures.len()
                    + self.redaction_list(*page).len()
                    + overlays.len();
                let mut next = self.redaction_list(*page);
                // Mirrors the session: duplicates add no box.
                for mark in marks {
                    if !next.contains(mark) {
                        next.push(*mark);
                    }
                }
                (
                    *page as u32,
                    tail,
                    shapes,
                    signatures,
                    contents,
                    next,
                    overlays,
                )
            }
            PdfEditOp::DeleteRedaction { page, index } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let overlays = self.overlay_list(*page);
                let tail = shapes.len()
                    + signatures.len()
                    + self.redaction_list(*page).len()
                    + overlays.len();
                let mut next = self.redaction_list(*page);
                if *index < next.len() {
                    next.remove(*index);
                }
                (
                    *page as u32,
                    tail,
                    shapes,
                    signatures,
                    contents,
                    next,
                    overlays,
                )
            }
            // Flat-form overlay ops (#446) join the same baked tail: the
            // worker redraws the whole region in one staged write.
            PdfEditOp::AddFormOverlays {
                page,
                overlays: placed,
            } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len()
                    + signatures.len()
                    + redactions.len()
                    + self.overlay_list(*page).len();
                let mut next = self.overlay_list(*page);
                for overlay in placed {
                    if !next.contains(overlay) {
                        next.push(overlay.clone());
                    }
                }
                (
                    *page as u32,
                    tail,
                    shapes,
                    signatures,
                    contents,
                    redactions,
                    next,
                )
            }
            PdfEditOp::SetFormOverlayText { page, index, text } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len()
                    + signatures.len()
                    + redactions.len()
                    + self.overlay_list(*page).len();
                let mut next = self.overlay_list(*page);
                if *index < next.len() {
                    next[*index].text = text.clone();
                }
                (
                    *page as u32,
                    tail,
                    shapes,
                    signatures,
                    contents,
                    redactions,
                    next,
                )
            }
            PdfEditOp::DeleteFormOverlay { page, index } => {
                let shapes = self.shape_list(*page);
                let signatures = self.signature_list(*page);
                let redactions = self.redaction_list(*page);
                let contents = match self.signature_contents_for(&signatures) {
                    Ok(contents) => contents,
                    Err(reason) => {
                        self.edit_status = Some(reason);
                        cx.notify();
                        return;
                    }
                };
                let tail = shapes.len()
                    + signatures.len()
                    + redactions.len()
                    + self.overlay_list(*page).len();
                let mut next = self.overlay_list(*page);
                if *index < next.len() {
                    next.remove(*index);
                }
                (
                    *page as u32,
                    tail,
                    shapes,
                    signatures,
                    contents,
                    redactions,
                    next,
                )
            }
            _ => return,
        };
        // Text boxes and loupes are more than one object each.
        let baked = self.shape_list(page as usize);
        let (width, height) = self
            .page_sizes
            .get(page as usize)
            .copied()
            .unwrap_or((612., 792.));
        let tail = (tail
            + baked
                .iter()
                .map(|shape| baked_object_count(shape, width, height))
                .sum::<usize>())
        .saturating_sub(baked.len());
        let overlays_before = self.overlay_list(page as usize).len();
        self.draw_draft = None;
        if self
            .selected_shape
            .is_some_and(|(p, i)| p != page || i >= shapes.len())
        {
            self.selected_shape = None;
            self.shape_drag = None;
        }
        if self
            .selected_signature
            .is_some_and(|(p, i)| p != page || i >= signatures.len())
        {
            self.selected_signature = None;
            self.signature_drag = None;
        }
        self.apply_page_op(
            op,
            PageMutation::Shapes {
                page,
                tail,
                overlays_before,
                shapes,
                signatures,
                contents,
                redactions,
                overlays,
            },
            false,
            window,
            cx,
        );
    }

    /// The contents matching one page's signature list, in order. A
    /// missing entry (a library item deleted after placement without a
    /// cached copy) refuses honestly rather than baking empty ink.
    pub(super) fn signature_contents_for(
        &self,
        signatures: &[SignaturePlacement],
    ) -> Result<Vec<SignatureContent>, String> {
        signatures
            .iter()
            .map(|placement| {
                self.signature_contents
                    .get(&placement.signature_id)
                    .cloned()
                    .ok_or_else(|| {
                        format!(
                            "Signature \"{}\" is missing from the local cache and cannot be baked",
                            placement.signature_id
                        )
                    })
            })
            .collect()
    }
}

/// Which of a rect's bounds corners a press grabs (`0` top-left … `3`
/// bottom-right), within `radius`.
fn rect_handle_at(rect: &(f64, f64, f64, f64), point: (f64, f64), radius: f64) -> Option<usize> {
    let (x, y, w, h) = *rect;
    let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)];
    corners
        .into_iter()
        .enumerate()
        .find(|(_, c)| (c.0 - point.0).hypot(c.1 - point.1) <= radius)
        .map(|(i, _)| i)
}

// --- The capture panel's rendering (#444) ---

const CAPTURE_BOX_W: f64 = 340.0;
const CAPTURE_BOX_H: f64 = 170.0;

impl PdfView {
    /// The capture panel's centered overlay card, or `None` while closed.
    /// Rendered above the page area on the viewer surface; the box's
    /// bounds are captured each paint for the pointer mapping.
    pub(super) fn render_signature_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.signature_capture.is_none() {
            return None;
        }
        let panel = self.signature_capture.as_ref()?;
        let mode = panel.mode;
        let font_label = SharedString::from(panel.font.label().to_owned());
        let stroke_color = gpui::rgb(0x111111);
        let strokes: Vec<Vec<(f64, f64)>> = match &panel.imported {
            Some(imported) => device::preview_strokes(imported, CAPTURE_BOX_W / CAPTURE_BOX_H),
            None => panel.capture.strokes().iter().map(|s| s.to_vec()).collect(),
        };
        let current: Vec<(f64, f64)> = panel
            .capture
            .current()
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let box_bounds = self.signature_box_bounds.clone();
        let status = panel
            .status
            .clone()
            .or_else(|| self.signature_error.clone());
        let saved = self.saved_signatures.clone();
        let saved_count = saved.len();

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .w(px(CAPTURE_BOX_W as f32 + 48.))
            .p_3()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_lg()
            .shadow_lg();

        // Tab row: Draw ⇄ Type, plus the close affordance.
        let tabs = div()
            .flex()
            .gap_2()
            .child(
                crate::ui::labeled_button("sig-tab-draw", gpui_component::Size::Small)
                    .label(if mode == CaptureMode::Draw {
                        "● Draw"
                    } else {
                        "Draw"
                    })
                    .accessibility_label("Draw")
                    .toggled(mode == CaptureMode::Draw)
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.set_capture_mode(CaptureMode::Draw, cx);
                    })),
            )
            .child(
                crate::ui::labeled_button("sig-tab-type", gpui_component::Size::Small)
                    .label(if mode == CaptureMode::Type {
                        "● Type"
                    } else {
                        "Type"
                    })
                    .accessibility_label("Type")
                    .toggled(mode == CaptureMode::Type)
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.set_capture_mode(CaptureMode::Type, cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                crate::ui::labeled_button("sig-close", gpui_component::Size::Small)
                    .label("Close")
                    .on_press(cx.listener(|this, _, _, cx| this.close_signature_capture(cx))),
            );
        card = card.child(tabs);

        if mode == CaptureMode::Draw {
            // The capture box: border, painted bounds, and the live ink
            // layer. Presses on the box feed the pure capture model.
            let ink_layer = canvas(
                move |bounds, _, _| box_bounds.set(bounds),
                move |bounds, _, window, _| {
                    let mut builder = gpui::PathBuilder::stroke(px(1.6));
                    for subpath in strokes.iter().chain(std::iter::once(&current)) {
                        for (i, p) in subpath.iter().enumerate() {
                            let pt = gpui::point(
                                bounds.origin.x + px((p.0 * f64::from(bounds.size.width)) as f32),
                                bounds.origin.y + px((p.1 * f64::from(bounds.size.height)) as f32),
                            );
                            if i == 0 {
                                builder.move_to(pt);
                            } else {
                                builder.line_to(pt);
                            }
                        }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, stroke_color);
                    }
                },
            )
            .absolute()
            .size_full();
            let draw_box = div()
                .id("sig-capture-box")
                .relative()
                .w(px(CAPTURE_BOX_W as f32))
                .h(px(CAPTURE_BOX_H as f32))
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .cursor_crosshair()
                .child(ink_layer)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, _| {
                        this.capture_press(event.position);
                    }),
                );
            card = card.child(draw_box).child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        crate::ui::labeled_button("sig-clear", gpui_component::Size::Small)
                            .label("Clear")
                            .on_press(cx.listener(|this, _, _, cx| this.clear_capture(cx))),
                    )
                    .child(
                        crate::ui::labeled_button("sig-device", gpui_component::Size::Small)
                            .label("From iPhone or iPad…")
                            .on_press(cx.listener(|this, _, window, cx| {
                                this.capture_signature_from_device(
                                    omni_core::device_import::DeviceSource::Device,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        crate::ui::labeled_button("sig-camera", gpui_component::Size::Small)
                            .label("From Camera…")
                            .on_press(cx.listener(|this, _, window, cx| {
                                this.capture_signature_from_device(
                                    omni_core::device_import::DeviceSource::Camera,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );
        } else {
            // The typed tab: a text field and the font cycler.
            let typed_input = self
                .signature_typed_input
                .clone()
                .expect("typed input exists while the panel is open");
            card = card
                .child(
                    Input::new(&typed_input)
                        .aria_label("Signature text")
                        .small(),
                )
                .child(
                    crate::ui::labeled_button("sig-font", gpui_component::Size::Small)
                        .label(format!("Font: {font_label}"))
                        .on_press(cx.listener(|this, _, _, cx| this.cycle_capture_font(cx))),
                );
        }

        // Name field + save.
        let name_input = self
            .signature_name_input
            .clone()
            .expect("name input exists while the panel is open");
        card = card
            .child(Input::new(&name_input).aria_label("Signature name").small())
            .child(
                crate::ui::labeled_button("sig-save", gpui_component::Size::Small)
                    .label("Save & Place")
                    .on_press(cx.listener(|this, _, window, cx| {
                        this.commit_signature_capture(window, cx);
                    })),
            );
        if let Some(status) = status {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(LiveRegion::new("sig-status", status).assertive()),
            );
        }

        // The saved library: place or delete each entry.
        card = card.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(gpui::text!(format!("Saved signatures ({saved_count})"))),
        );
        for (index, entry) in saved.iter().enumerate() {
            let name = SharedString::from(entry.name.clone());
            let preview = SharedString::from(entry.preview(24));
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_sm().child(gpui::Text::new(
                        ("sig-saved", index).into(),
                        format!("{name} — {preview}").into(),
                    )))
                    .child(
                        crate::ui::labeled_button(
                            ("sig-place", index),
                            gpui_component::Size::Small,
                        )
                        .label("Place")
                        .accessibility_label(format!("Place {name}"))
                        .on_press(cx.listener(
                            move |this, _, window, cx| {
                                this.place_saved_signature(index, window, cx);
                            },
                        )),
                    )
                    .child(
                        crate::ui::labeled_button(
                            ("sig-delete", index),
                            gpui_component::Size::Small,
                        )
                        .label("Delete")
                        .accessibility_label(format!("Delete {name}"))
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.delete_saved_signature(index, cx);
                        })),
                    ),
            );
        }

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000066))
                .child(card)
                .into_any_element(),
        )
    }
}

impl PdfView {
    /// The live signature layer (#444) for one page card: session
    /// placements with their cached content, the selection outline with
    /// handles, and any drag preview. `None` when the page has none.
    pub(super) fn signature_overlay(
        &self,
        index: usize,
        width: f64,
        height: f64,
        page_width: f64,
    ) -> Option<AnyElement> {
        let signatures = self.signature_list(index);
        let drag = self
            .signature_drag
            .as_ref()
            .filter(|d| d.page as usize == index);
        if signatures.is_empty() && drag.is_none() {
            return None;
        }
        let stroke_px = (2.0 * width / page_width.max(1.)).max(1.2) as f32;
        let selected = self
            .selected_signature
            .filter(|(page, _)| *page as usize == index);
        let mut layer = div().absolute().inset_0();
        for (i, placement) in signatures.iter().enumerate() {
            let drawn = drag
                .filter(|d| d.index == i)
                .map(|d| &d.preview)
                .unwrap_or(placement);
            let is_selected = selected == Some((index as u32, i));
            layer = layer.child(signature_element(
                drawn,
                &self.signature_contents,
                width,
                height,
                stroke_px,
                is_selected,
            ));
        }
        Some(layer.into_any_element())
    }
}

/// Map a normalized signature stroke point `(sx, sy)` (`y = 0` at top) into
/// top-down GPUI canvas pixels inside `px_box = (x, y, w, h)`.
pub(super) fn signature_stroke_point_in_canvas(
    px_box: (f32, f32, f32, f32),
    point: (f64, f64),
) -> (f64, f64) {
    (
        f64::from(px_box.0) + point.0 * f64::from(px_box.2),
        f64::from(px_box.1) + point.1 * f64::from(px_box.3),
    )
}

/// Render one placed signature over a page card of `width` × `height`
/// display pixels. Ink strokes draw through the low-level path painter;
/// typed signatures draw as a fitted italic text label; a placement whose
/// content is missing (a library entry deleted after placement — its
/// content should be cached, this is the honest fallback) draws as a
/// dimmed box. Selected placements gain the grab handles.
fn signature_element(
    placement: &SignaturePlacement,
    contents: &HashMap<String, SignatureContent>,
    width: f64,
    height: f64,
    stroke_px: f32,
    selected: bool,
) -> AnyElement {
    let (x, y, w, h) = placement.rect;
    let px_box = (
        (x * width) as f32,
        (y * height) as f32,
        ((w * width) as f32).max(1.),
        ((h * height) as f32).max(1.),
    );
    let content = contents.get(&placement.signature_id);
    let inner: AnyElement = match content {
        Some(SignatureContent::Ink { strokes, .. }) if !strokes.is_empty() => {
            let subpaths: Vec<Vec<(f64, f64)>> = strokes.clone();
            let color = 0x111111;
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _| {
                    let mut builder = gpui::PathBuilder::stroke(px(stroke_px));
                    for subpath in &subpaths {
                        for (i, p) in subpath.iter().enumerate() {
                            // Stroke space maps directly into the top-down GPUI
                            // canvas rect (y = 0 at top, matching capture and
                            // panel preview); only PDF point baking flips y.
                            let (px_x, px_y) = signature_stroke_point_in_canvas(px_box, *p);
                            let pt = gpui::point(
                                bounds.origin.x + px(px_x as f32),
                                bounds.origin.y + px(px_y as f32),
                            );
                            if i == 0 {
                                builder.move_to(pt);
                            } else {
                                builder.line_to(pt);
                            }
                        }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, gpui::rgb(color));
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element()
        }
        Some(SignatureContent::Typed { text, .. }) => div()
            .absolute()
            .left(px(px_box.0))
            .top(px(px_box.1))
            .w(px(px_box.2))
            .h(px(px_box.3))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .text_color(gpui::rgb(0x111111))
            .italic()
            .child(text.clone())
            .into_any_element(),
        _ => div()
            .absolute()
            .left(px(px_box.0))
            .top(px(px_box.1))
            .w(px(px_box.2))
            .h(px(px_box.3))
            .border_1()
            .border_color(gpui::rgb(0x999999))
            .bg(gpui::rgba(0x00000010))
            .into_any_element(),
    };
    if !selected {
        return inner;
    }
    let accent = gpui::rgb(0x147aff);
    let (rx, ry, rw, rh) = px_box;
    let mut layer = div().absolute().inset_0().child(inner);
    for (hx, hy) in [(rx, ry), (rx + rw, ry), (rx, ry + rh), (rx + rw, ry + rh)] {
        layer = layer.child(
            div()
                .absolute()
                .left(px((hx - 5.).clamp(-5., width as f32 - 5.)))
                .top(px((hy - 5.).clamp(-5., height as f32 - 5.)))
                .size(px(10.))
                .rounded_sm()
                .border_1()
                .border_color(gpui::white())
                .bg(accent),
        );
    }
    layer.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_canvas_y_matches_top_down_coordinates() {
        let px_box = (100.0_f32, 50.0_f32, 200.0_f32, 80.0_f32);
        let top = signature_stroke_point_in_canvas(px_box, (0.0, 0.0));
        let mid = signature_stroke_point_in_canvas(px_box, (0.5, 0.25));
        let bottom = signature_stroke_point_in_canvas(px_box, (1.0, 1.0));
        assert_eq!(top, (100.0, 50.0), "y = 0 stays at top edge");
        assert_eq!(mid, (200.0, 70.0), "y increases downward");
        assert_eq!(bottom, (300.0, 130.0), "y = 1 lands at bottom edge");
    }

    #[gpui::test]
    fn missing_signature_content_returns_error(cx: &mut gpui::TestAppContext) {
        let (_path, window, _dispatched, _worker) =
            crate::pdf::tests::edit_test_view(cx, "missing-sig");
        let _ = window.update(cx, |this, _, _| {
            let placement =
                SignaturePlacement::new("deadbeef01234567".to_owned(), (0.1, 0.2, 0.3, 0.1))
                    .expect("valid placement");
            let err = this
                .signature_contents_for(&[placement])
                .expect_err("missing signature id must return Err");
            assert!(err.contains("deadbeef01234567"), "{err}");
        });
    }
}
