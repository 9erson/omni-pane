//! Local macOS Vision on the image canvas (#452): Remove Background and
//! Live Text. Both run on the background executor over the pixels the canvas
//! shows (session edits folded in) and never touch the network or the file.
//!
//! Remove Background records one undoable alpha edit. Live Text is transient
//! viewer state: recognized lines overlay the canvas, a drag selects, and
//! the shared Copy / Select All commands read the selection. Results are
//! tied to the exact pixels they were read from, so any edit, reload or
//! frame switch drops them.
//!
//! The framework calls sit behind [`segmenter`] and [`recognizer`]; under
//! `cfg(test)` an installed fixture stands in for Vision.

use super::ImageView;
#[cfg(test)]
use super::px_f64;
use crate::Workspace;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{AnyElement, ClipboardItem, Context, Pixels, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme, Sizable as _};
use image::RgbaImage;
use omni_core::image_edit::{ImageEditOp, ImageEdits};
use omni_core::image_vision::{AlphaMask, LiveText, TextRegion};
use omni_core::media_transforms::CropRect;
use std::path::PathBuf;

/// The pixels a Vision run was started on: a result is only applied, and an
/// overlay only shown, while the view still shows exactly these.
#[derive(Clone, PartialEq)]
pub(crate) struct Snapshot {
    path: PathBuf,
    generation: u64,
    representation: usize,
    edits: ImageEdits,
}

/// The open Live Text overlay.
pub(crate) struct LiveTextSession {
    snapshot: Snapshot,
    text: LiveText,
    /// The dragged (or Select All) area, in displayed image pixels.
    area: Option<CropRect>,
    /// The press point of a drag in flight.
    anchor: Option<(f64, f64)>,
}

type Segmenter = Box<dyn FnOnce(&RgbaImage) -> Result<Option<AlphaMask>, String> + Send>;
type Recognizer = Box<dyn FnOnce(&RgbaImage) -> Result<Vec<TextRegion>, String> + Send>;

/// A recognized line as Vision reports it: text, confidence and the box
/// normalized to the image with a bottom-left origin.
#[cfg(test)]
pub(crate) type FixtureLine = (&'static str, f32, [f64; 4]);

#[cfg(test)]
thread_local! {
    static MASK: std::cell::RefCell<Result<Option<AlphaMask>, String>> =
        const { std::cell::RefCell::new(Ok(None)) };
    static LINES: std::cell::RefCell<Result<Vec<FixtureLine>, String>> =
        const { std::cell::RefCell::new(Ok(Vec::new())) };
}

#[cfg(test)]
pub(crate) fn mask_fixture(result: Result<Option<AlphaMask>, String>) {
    MASK.with_borrow_mut(|slot| *slot = result);
}

#[cfg(test)]
pub(crate) fn text_fixture(result: Result<Vec<FixtureLine>, String>) {
    LINES.with_borrow_mut(|slot| *slot = result);
}

/// The foreground segmentation to run off the main thread.
fn segmenter() -> Segmenter {
    #[cfg(test)]
    {
        let fixture = MASK.with_borrow(Clone::clone);
        Box::new(move |_| fixture)
    }
    #[cfg(not(test))]
    {
        Box::new(native::foreground_mask)
    }
}

/// The text recognition to run off the main thread.
fn recognizer() -> Recognizer {
    #[cfg(test)]
    {
        let fixture = LINES.with_borrow(Clone::clone);
        Box::new(move |pixels| {
            let dims = pixels.dimensions();
            Ok(fixture?
                .into_iter()
                .map(|(text, confidence, [x, y, w, h])| {
                    omni_core::image_vision::region_from_normalized(
                        text.into(),
                        confidence,
                        x,
                        y,
                        w,
                        h,
                        dims,
                    )
                })
                .collect())
        })
    }
    #[cfg(not(test))]
    {
        Box::new(native::recognize_text)
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod native {
    use super::*;
    use objc2::{
        class,
        encode::{Encoding, RefEncode},
        msg_send,
        rc::{Allocated, Retained, autoreleasepool},
        runtime::{AnyClass, AnyObject},
        sel,
    };
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRect, NSString};

    #[repr(C)]
    struct CVBuffer {
        _opaque: [u8; 0],
    }

    // SAFETY: matches the `^{__CVBuffer=}` encoding of `CVPixelBufferRef`.
    unsafe impl RefEncode for CVBuffer {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
    }

    #[link(name = "Vision", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferLockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buffer: *mut CVBuffer) -> *const u8;
        fn CVPixelBufferGetBytesPerRow(buffer: *mut CVBuffer) -> usize;
        fn CVPixelBufferGetWidth(buffer: *mut CVBuffer) -> usize;
        fn CVPixelBufferGetHeight(buffer: *mut CVBuffer) -> usize;
        fn CVPixelBufferGetPixelFormatType(buffer: *mut CVBuffer) -> u32;
        fn CVPixelBufferRelease(buffer: *mut CVBuffer);
    }

    const READ_ONLY: u64 = 1;
    const ONE_COMPONENT_8: u32 = u32::from_be_bytes(*b"L008");
    const ONE_COMPONENT_32_FLOAT: u32 = u32::from_be_bytes(*b"L00f");

    /// Format an Objective-C out-error, if Vision populated one.
    ///
    /// # Safety
    /// If non-null, `error` must point to a valid `NSError` in the current
    /// autorelease pool.
    unsafe fn format_ns_error(error: *mut NSError, fallback: &str) -> String {
        if error.is_null() {
            return fallback.to_owned();
        }
        // SAFETY: caller guarantees `error` is a live autoreleased `NSError`.
        let description = unsafe { (*error).localizedDescription() }.to_string();
        if description.is_empty() {
            fallback.to_owned()
        } else {
            format!("{fallback}: {description}")
        }
    }

    /// A request handler over an in-memory PNG of `pixels`.
    ///
    /// # Safety
    /// Call inside an autorelease pool; the handler stays on this thread.
    unsafe fn handler(pixels: &RgbaImage) -> Result<Retained<AnyObject>, String> {
        let png = omni_core::media_transforms::encode_png(pixels.clone())?;
        let data = NSData::with_bytes(&png);
        let options = NSDictionary::<NSString, AnyObject>::new();
        unsafe {
            let allocated: Allocated<AnyObject> = msg_send![class!(VNImageRequestHandler), alloc];
            let handler: Option<Retained<AnyObject>> =
                msg_send![allocated, initWithData: &*data, options: &*options];
            handler.ok_or_else(|| "Vision could not open this image".into())
        }
    }

    /// Run one request synchronously and return its observations.
    ///
    /// # Safety
    /// `request` must be a `VNRequest`; call inside an autorelease pool.
    unsafe fn perform(
        handler: &AnyObject,
        request: &AnyObject,
    ) -> Result<Vec<Retained<AnyObject>>, String> {
        unsafe {
            let requests = NSArray::from_slice(&[request]);
            let mut error: *mut NSError = std::ptr::null_mut();
            let ok: bool = msg_send![
                handler,
                performRequests: &*requests,
                error: std::ptr::from_mut(&mut error)
            ];
            if !ok {
                return Err(format_ns_error(
                    error,
                    "Vision could not analyze this image",
                ));
            }
            let results: Option<Retained<NSArray<AnyObject>>> = msg_send![request, results];
            Ok(results.map(|results| results.to_vec()).unwrap_or_default())
        }
    }

    /// Foreground instance segmentation; `None` when Vision finds no subject.
    pub(crate) fn foreground_mask(pixels: &RgbaImage) -> Result<Option<AlphaMask>, String> {
        let class = AnyClass::get(c"VNGenerateForegroundInstanceMaskRequest")
            .ok_or("Remove Background requires macOS 14 or newer")?;
        // SAFETY: synchronous Vision calls on the worker; only owned Rust
        // values leave the pool, and the returned pixel buffer (retained for
        // the caller) is released after it is copied out.
        autoreleasepool(|_| unsafe {
            let handler = handler(pixels)?;
            let request: Retained<AnyObject> = msg_send![class, new];
            let Some(observation) = perform(&handler, &request)?.into_iter().next() else {
                return Ok(None);
            };
            let instances: Retained<AnyObject> = msg_send![&*observation, allInstances];
            let count: usize = msg_send![&*instances, count];
            if count == 0 {
                return Ok(None);
            }
            let mut error: *mut NSError = std::ptr::null_mut();
            let buffer: *mut CVBuffer = msg_send![
                &*observation,
                generateScaledMaskForImageForInstances: &*instances,
                fromRequestHandler: &*handler,
                error: std::ptr::from_mut(&mut error)
            ];
            if buffer.is_null() {
                return Err(format_ns_error(
                    error,
                    "Vision could not build the foreground mask",
                ));
            }
            let mask = copy_mask(buffer);
            CVPixelBufferRelease(buffer);
            mask.map(Some)
        })
    }

    /// Copy a one-component pixel buffer out as 8-bit coverage.
    ///
    /// # Safety
    /// `buffer` must be a live `CVPixelBufferRef`.
    unsafe fn copy_mask(buffer: *mut CVBuffer) -> Result<AlphaMask, String> {
        unsafe {
            if CVPixelBufferLockBaseAddress(buffer, READ_ONLY) != 0 {
                return Err("Cannot read the foreground mask".into());
            }
            let base = CVPixelBufferGetBaseAddress(buffer);
            let stride = CVPixelBufferGetBytesPerRow(buffer);
            let width = CVPixelBufferGetWidth(buffer);
            let height = CVPixelBufferGetHeight(buffer);
            let format = CVPixelBufferGetPixelFormatType(buffer);
            let coverage = (!base.is_null()
                && matches!(format, ONE_COMPONENT_8 | ONE_COMPONENT_32_FLOAT))
            .then(|| {
                let mut coverage = Vec::with_capacity(width * height);
                for y in 0..height {
                    let row = base.add(y * stride);
                    for x in 0..width {
                        coverage.push(if format == ONE_COMPONENT_8 {
                            *row.add(x)
                        } else {
                            let value = row.add(x * 4).cast::<f32>().read_unaligned();
                            (value.clamp(0.0, 1.0) * 255.0).round() as u8
                        });
                    }
                }
                coverage
            });
            CVPixelBufferUnlockBaseAddress(buffer, READ_ONLY);
            coverage
                .and_then(|coverage| AlphaMask::new(width as u32, height as u32, coverage))
                .ok_or_else(|| "Unsupported foreground mask".into())
        }
    }

    /// Recognized text lines in Vision's reading order.
    pub(crate) fn recognize_text(pixels: &RgbaImage) -> Result<Vec<TextRegion>, String> {
        let dims = pixels.dimensions();
        // SAFETY: as in `foreground_mask`.
        autoreleasepool(|_| unsafe {
            let handler = handler(pixels)?;
            let request: Retained<AnyObject> = msg_send![class!(VNRecognizeTextRequest), new];
            // Follow the image's own language where the system can (macOS 13+).
            let detect = sel!(setAutomaticallyDetectsLanguage:);
            let supported: bool = msg_send![&*request, respondsToSelector: detect];
            if supported {
                let _: () = msg_send![&*request, setAutomaticallyDetectsLanguage: true];
            }
            let mut regions = Vec::new();
            for observation in perform(&handler, &request)? {
                let candidates: Retained<NSArray<AnyObject>> =
                    msg_send![&*observation, topCandidates: 1usize];
                let Some(candidate) = candidates.firstObject() else {
                    continue;
                };
                let string: Retained<NSString> = msg_send![&*candidate, string];
                let confidence: f32 = msg_send![&*candidate, confidence];
                let bounds: NSRect = msg_send![&*observation, boundingBox];
                regions.push(omni_core::image_vision::region_from_normalized(
                    string.to_string(),
                    confidence,
                    bounds.origin.x,
                    bounds.origin.y,
                    bounds.size.width,
                    bounds.size.height,
                    dims,
                ));
            }
            Ok(regions)
        })
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) mod native {
    use super::*;

    pub(crate) fn foreground_mask(_: &RgbaImage) -> Result<Option<AlphaMask>, String> {
        Err("Remove Background requires macOS Vision".into())
    }

    pub(crate) fn recognize_text(_: &RgbaImage) -> Result<Vec<TextRegion>, String> {
        Err("Live Text requires macOS Vision".into())
    }
}

/// Which Vision feature a command asked for.
#[derive(Clone, Copy)]
pub(crate) enum VisionJob {
    RemoveBackground,
    LiveText,
}

enum VisionResult {
    Mask(Option<AlphaMask>),
    Text(Vec<TextRegion>),
}

impl Workspace {
    /// Run a Vision feature over the active image tab's shown pixels and
    /// report anything that stops it in a transient pill.
    pub(crate) fn run_image_vision(
        &mut self,
        job: VisionJob,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(crate::tab_view::TabView::Image(view)) = self.views.get(&self.state.current())
        else {
            return;
        };
        let view = view.clone();
        // The Live Text row is a toggle: an open overlay just closes.
        if matches!(job, VisionJob::LiveText)
            && view.update(cx, |view, cx| view.close_live_text(cx))
        {
            return;
        }
        let image = view.read(cx);
        let command = match job {
            VisionJob::RemoveBackground => ImageViewCommand::RemoveBackground,
            VisionJob::LiveText => ImageViewCommand::ToggleLiveText,
        };
        if !image.offers(command, cx) {
            return;
        }
        let Some(pixels) = image.pixel_job() else {
            return;
        };
        let (width, height) = pixels.dimensions;
        if omni_core::media_transforms::exceeds_pixel_cap(u64::from(width), u64::from(height)) {
            self.report_toast("Image exceeds the 50-megapixel limit; not analyzed", cx);
            return;
        }
        let snapshot = image.vision_snapshot();
        let edits = snapshot.edits.clone();
        let (segment, recognize) = (segmenter(), recognizer());
        view.update(cx, |view, _| view.vision_busy = true);
        let work = cx.background_executor().spawn(async move {
            let shown = edits.apply_to_pixels((pixels.decode)()?, 1.0);
            match job {
                VisionJob::RemoveBackground => segment(&shown).map(VisionResult::Mask),
                VisionJob::LiveText => recognize(&shown).map(VisionResult::Text),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let notice = view.update(cx, |view, cx| {
                    view.vision_busy = false;
                    cx.notify();
                    // The tab moved on; a result for other pixels is dropped.
                    if view.vision_snapshot() != snapshot {
                        return Some("The image changed; run the command again".to_owned());
                    }
                    match result {
                        Ok(VisionResult::Mask(mask)) => view.commit_mask(mask, window, cx),
                        Ok(VisionResult::Text(regions)) => view.open_live_text(regions, window, cx),
                        Err(reason) => Some(reason),
                    }
                });
                if let Some(notice) = notice {
                    this.report_toast(notice, cx);
                }
            });
        })
        .detach();
    }
}

impl ImageView {
    fn vision_snapshot(&self) -> Snapshot {
        Snapshot {
            path: self.path.clone(),
            generation: self.shell.watch.generation(),
            representation: self.selected_rep,
            edits: self.edits.clone(),
        }
    }

    /// Whether Live Text can read this source: any loaded still raster,
    /// including decode-only formats, since nothing is written.
    pub(super) fn can_recognize(&self) -> bool {
        self.can_proof() && !self.is_animated()
    }

    /// Record the segmentation as one undoable edit. Returns the pill text
    /// when there is something the user should know.
    fn commit_mask(
        &mut self,
        mask: Option<AlphaMask>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let Some(mask) = mask.filter(|mask| !mask.is_empty()) else {
            return Some("No subject found; the image is unchanged".into());
        };
        if mask.is_full() {
            return Some("No background found; the image is unchanged".into());
        }
        self.apply_edit(ImageEditOp::RemoveBackground { mask }, window, cx);
        (!omni_core::image_edit::alpha_writable(&self.format)).then(|| {
            format!(
                "{} can't hold transparency; Save Image Copy writes a PNG",
                self.format
            )
        })
    }

    /// Show the overlay over the recognized lines, or say there are none.
    fn open_live_text(
        &mut self,
        regions: Vec<TextRegion>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let Some(text) = LiveText::new(regions) else {
            return Some("No text found in this image".into());
        };
        // One canvas drag owner: crop and the selection tools step aside.
        self.cancel_crop(cx);
        self.selection = Default::default();
        self.drag_last = None;
        let notice = text.quality_notice().map(str::to_owned);
        self.live_text = Some(LiveTextSession {
            snapshot: self.vision_snapshot(),
            text,
            area: None,
            anchor: None,
        });
        window.focus(&self.shell.focus);
        notice
    }

    /// The overlay, while it still describes the shown pixels.
    pub(super) fn live_text(&self) -> Option<&LiveTextSession> {
        self.live_text
            .as_ref()
            .filter(|session| session.snapshot == self.vision_snapshot())
    }

    fn live_text_mut(&mut self) -> Option<&mut LiveTextSession> {
        self.live_text()?;
        self.live_text.as_mut()
    }

    pub(crate) fn live_text_active(&self) -> bool {
        self.live_text().is_some()
    }

    /// The text the current Live Text selection reads.
    pub(crate) fn live_text_selection(&self) -> Option<String> {
        let session = self.live_text()?;
        session.text.selected_text(session.area?)
    }

    /// Close the overlay; `false` when none was showing.
    pub(super) fn close_live_text(&mut self, cx: &mut Context<Self>) -> bool {
        let was_showing = self.live_text_active();
        if self.live_text.take().is_some() {
            cx.notify();
        }
        was_showing
    }

    /// Esc: the text selection drops first, then the overlay.
    pub(super) fn dismiss_live_text(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.live_text_mut() else {
            return false;
        };
        if session.area.take().is_some() {
            cx.notify();
            return true;
        }
        self.close_live_text(cx)
    }

    pub(super) fn select_all_live_text(&mut self, cx: &mut Context<Self>) {
        let Some(dims) = self.display_dimensions() else {
            return;
        };
        if let Some(session) = self.live_text_mut() {
            session.area = Some(session.text.full_bounds(dims));
            cx.notify();
        }
    }

    pub(super) fn copy_live_text(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.live_text_selection() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn live_text_drag_start(
        &mut self,
        point: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.image_point(point) else {
            return;
        };
        if let Some(session) = self.live_text_mut() {
            session.anchor = Some(at);
            session.area = Some(drag_area(at, at));
            cx.notify();
        }
    }

    pub(super) fn live_text_drag_move(
        &mut self,
        point: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.image_point(point) else {
            return;
        };
        if let Some(session) = self.live_text_mut()
            && let Some(anchor) = session.anchor
        {
            session.area = Some(drag_area(anchor, at));
            cx.notify();
        }
    }

    pub(super) fn live_text_drag_end(&mut self) {
        if let Some(session) = &mut self.live_text {
            session.anchor = None;
        }
    }

    /// The line boxes (selected ones filled) and the Live Text bar.
    pub(super) fn live_text_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.live_text()?;
        let dims = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (sx, sy) = (dw / f64::from(dims.0), dh / f64::from(dims.1));
        let accent = cx.theme().primary;
        let boxes: Vec<_> = session
            .text
            .regions()
            .iter()
            .map(|region| {
                let rect = region.rect;
                let selected = session.area.is_some_and(|area| {
                    rect.x < area.x + area.width
                        && area.x < rect.x + rect.width
                        && rect.y < area.y + area.height
                        && area.y < rect.y + rect.height
                });
                div()
                    .absolute()
                    .left(px((x + f64::from(rect.x) * sx) as f32))
                    .top(px((y + f64::from(rect.y) * sy) as f32))
                    .w(px((f64::from(rect.width) * sx) as f32))
                    .h(px((f64::from(rect.height) * sy) as f32))
                    .border_1()
                    .border_color(accent.opacity(0.6))
                    .when(selected, |d| d.bg(accent.opacity(0.3)))
            })
            .collect();
        let label = session.text.quality_notice().map_or_else(
            || format!("Live Text · {} lines", session.text.regions().len()),
            str::to_owned,
        );
        let run = self.shell.workspace_run.clone();
        let button = |id: &'static str, label: &'static str, command: ImageViewCommand| {
            let run = run.clone();
            gpui_component::button::Button::new(id)
                .xsmall()
                .label(label)
                .on_click(move |_, window, cx| {
                    if let Some(run) = run.clone() {
                        let command =
                            crate::commands::Command::Viewer(ViewerCommand::Image(command));
                        window.defer(cx, move |window, cx| run(command, window, cx));
                    }
                })
        };
        let bar = div()
            .id("image-live-text-bar")
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .child(label)
            .child(button(
                "image-live-text-all",
                "Select All",
                ImageViewCommand::SelectAllText,
            ))
            .child(button(
                "image-live-text-done",
                "Done",
                ImageViewCommand::ToggleLiveText,
            ));
        Some(
            div()
                .absolute()
                .inset_0()
                .cursor_text()
                .children(boxes)
                .child(
                    div()
                        .absolute()
                        .bottom_2()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(bar),
                )
                .into_any_element(),
        )
    }

    /// A window point over displayed image pixel `at`, for dispatch tests.
    #[cfg(test)]
    pub(crate) fn window_point_for_test(&self, at: (f64, f64)) -> gpui::Point<Pixels> {
        let dims = self.display_dimensions().expect("loaded image");
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let origin = self.viewport_bounds.origin;
        gpui::point(
            px((px_f64(origin.x) + x + at.0 * dw / f64::from(dims.0)) as f32),
            px((px_f64(origin.y) + y + at.1 * dh / f64::from(dims.1)) as f32),
        )
    }
}

/// The pixel area between two drag corners; a plain click is one pixel, so
/// it selects the line under it.
fn drag_area(a: (f64, f64), b: (f64, f64)) -> CropRect {
    let px = |v: f64| v.max(0.0).floor() as u32;
    let (left, top) = (px(a.0.min(b.0)), px(a.1.min(b.1)));
    CropRect {
        x: left,
        y: top,
        width: (px(a.0.max(b.0)) - left).max(1),
        height: (px(a.1.max(b.1)) - top).max(1),
    }
}
