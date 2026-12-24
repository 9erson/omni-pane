//! Unified native macOS printing (#459): one pipeline behind the shared
//! `Command::Print` for the printable surfaces — browser tabs forward to
//! WebKit's own print pipeline, image tabs print the decoded pixels at
//! print quality, PDF tabs print the document through PDFKit. The native
//! `NSPrintOperation` launches from a deferred task with no GPUI App
//! borrow held (the same re-entrancy hygiene as
//! [`crate::native_menu::present_deferred`]: the print panel runs its own
//! loop on the main thread while GPUI tasks keep polling), with a print
//! accessory exposing Scale to Fit / Fill Entire Paper, Copies per Page
//! (images), Auto Rotate, Show Notes (PDFs) and a page range (PDFs; the
//! standard panel's own from/to also applies). Option values live in a
//! shared [`omni_core::print_options::PrintSettings`] that the print view
//! reads at draw time, so accessory edits land before any page renders.
//! Under `cfg(test)` the AppKit stage is skipped: windowed tests prove the
//! unified dispatch and the pixel decode without opening a real print
//! panel or requiring a live main-thread AppKit context.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::Context;
#[cfg(not(test))]
use gpui::Timer;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSBezierPath, NSBitmapImageRep, NSButton,
    NSCalibratedRGBColorSpace, NSColor, NSCompositingOperation, NSControl, NSControlStateValueOn,
    NSGraphicsContext, NSImage, NSPopUpButton, NSPrintInfo, NSPrintOperation,
    NSPrintingPaginationMode, NSStringDrawing, NSView, NSViewController,
};
use objc2_foundation::{NSAffineTransform, NSPoint, NSRange, NSRect, NSSize, NSString};

use omni_core::print_options::{
    PrintScale, PrintSettings, copies_grid, fit_rect, parse_page_range, should_auto_rotate,
};

/// Which surface a printable tab resolves to before any AppKit work.
pub(crate) enum PrintTarget {
    /// Forward to the browser view's WebKit print pipeline.
    Browser,
    /// Decode and print the shown image.
    Image,
    /// Print the PDF document at this path (loaded fresh through PDFKit,
    /// independent of the pdfium viewer worker).
    Pdf(PathBuf),
}

/// Classify the active tab; the same gate `CommandScope::Printable` draws
/// from, kept side-by-side with the dispatch arm.
pub(crate) fn print_target(tab: Option<&omni_core::Tab>) -> Option<PrintTarget> {
    use omni_core::{Resource, ViewerKind};
    match tab? {
        omni_core::Tab {
            resource: Resource::Browser(_),
            ..
        } => Some(PrintTarget::Browser),
        omni_core::Tab {
            resource: Resource::Media { path, state },
            ..
        } => match state.kind() {
            ViewerKind::Image => Some(PrintTarget::Image),
            ViewerKind::Pdf => Some(PrintTarget::Pdf(path.to_path_buf())),
            _ => None,
        },
        _ => None,
    }
}

/// Launch printing for the shown image: decode off the main thread, then
/// present the native print sheet deferred (no App borrow held).
pub(crate) fn print_image<E: 'static>(
    w: &mut gpui::Window,
    cx: &mut Context<E>,
    job: crate::viewer::PixelJob,
) {
    let window_ns = printable_window(w);
    let settings: SharedSettings = Rc::new(RefCell::new(PrintSettings::default()));
    #[cfg(test)]
    mark_stage(1);
    cx.spawn(async move |_, cx| {
        let decoded = cx
            .background_executor()
            .spawn(async move { (job.decode)() })
            .await
            .ok();
        #[cfg(test)]
        mark_stage(2);
        // One-tick yield so the launch is a fresh main-queue block (the
        // established #274/#337 hygiene); skipped under cfg(test), where
        // the deferred task must run inside `run_until_parked`.
        #[cfg(not(test))]
        Timer::after(std::time::Duration::from_millis(1)).await;
        unsafe {
            print_pixels_main_thread(decoded, settings, window_ns);
        }
    })
    .detach();
}

/// Launch printing for the PDF document at `path`.
pub(crate) fn print_pdf<E: 'static>(w: &mut gpui::Window, cx: &mut Context<E>, path: PathBuf) {
    let window_ns = printable_window(w);
    let settings: SharedSettings = Rc::new(RefCell::new(PrintSettings::default()));
    cx.spawn(async move |_, _cx| {
        #[cfg(not(test))]
        Timer::after(std::time::Duration::from_millis(1)).await;
        unsafe {
            print_pdf_main_thread(path, settings, window_ns);
        }
    })
    .detach();
}

#[cfg(test)]
pub(crate) fn test_pipeline_runs() -> usize {
    PIPELINE_RUNS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn test_stage() -> usize {
    TEST_STAGE.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
static PIPELINE_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
static TEST_STAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn mark_stage(stage: usize) {
    TEST_STAGE.store(stage, std::sync::atomic::Ordering::SeqCst);
}

type SharedSettings = Rc<RefCell<PrintSettings>>;

/// The presenting window for the print sheet. Test windows are not backed
/// by a real platform window (querying the handle would panic), and under
/// `cfg(test)` the sheet is suppressed anyway, so capture only in real runs.
fn printable_window(w: &mut gpui::Window) -> Option<Retained<objc2_app_kit::NSWindow>> {
    #[cfg(test)]
    {
        let _ = w;
        None
    }
    #[cfg(not(test))]
    {
        crate::ui::native_window_view(w).and_then(|v| v.window())
    }
}

/// Accessory control tags (one shared action sink distinguishes senders).
const TAG_SCALE: isize = 0;
const TAG_COPIES: isize = 1;
const TAG_AUTO_ROTATE: isize = 2;
const TAG_SHOW_NOTES: isize = 3;
const TAG_PAGE_RANGE: isize = 4;

/// One drawable page: a decoded image, or a PDFKit page with its media-box
/// dimensions (points).
enum PageItem {
    Image(Retained<NSImage>),
    Pdf(Retained<objc2_pdf_kit::PDFPage>, (f64, f64)),
}

struct PrintState {
    pages: Vec<PageItem>,
    settings: SharedSettings,
    /// Page indices (0-based) the accessory's range selects, computed in
    /// `knowsPageRange:`; invalid range text falls back to every page.
    plan: Vec<usize>,
    /// The page `rectForPage:` last asked for; `drawRect:` draws it.
    current: usize,
    /// The printable area in the view's bottom-left-origin coordinates:
    /// paper minus margins.
    area: NSRect,
}

define_class!(
    // SAFETY: NSView subclassing with an explicit `initWithFrame:` override
    // calling the superclass; the ivars are only touched from the main
    // thread (the view is MainThreadOnly) by the AppKit pagination/drawing
    // protocol and the accessory's action sink.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPanePrintPagesView"]
    #[ivars = RefCell<PrintState>]
    struct PrintPagesView;

    impl PrintPagesView {
        /// The pagination protocol: announce how many pages the current
        /// accessory range selects; AppKit numbers pages 1-based afterwards.
        #[unsafe(method(knowsPageRange:))]
        fn knows_page_range(&self, range: *mut NSRange) -> Bool {
            let mut st = self.ivars().borrow_mut();
            let count = st.pages.len() as u32;
            let text = st.settings.borrow().page_range.clone();
            st.plan = parse_page_range(&text, count)
                .unwrap_or_else(|_| (1..=count).collect())
                .into_iter()
                .map(|page| (page - 1) as usize)
                .collect();
            let selected = st.plan.len();
            unsafe {
                *range = NSRange::new(1, selected);
            }
            Bool::YES
        }

        #[unsafe(method(rectForPage:))]
        fn rect_for_page(&self, page_number: isize) -> NSRect {
            let mut st = self.ivars().borrow_mut();
            let index = (page_number - 1).max(0) as usize;
            if let Some(&page) = st.plan.get(index) {
                st.current = page;
            }
            NSRect::new(NSPoint::new(0.0, 0.0), self.frame().size)
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, rect: NSRect) {
            let st = self.ivars().borrow();
            let settings = st.settings.borrow().clone();
            {
                // White paper first, always.
                NSColor::whiteColor().setFill();
                NSBezierPath::bezierPathWithRect(rect).fill();
            }
            let Some(page) = st.pages.get(st.current) else {
                return;
            };
            match page {
                PageItem::Image(image) => {
                    let (cols, rows) = copies_grid(settings.copies_per_page);
                    let cell_w = st.area.size.width / f64::from(cols);
                    let cell_h = st.area.size.height / f64::from(rows);
                    let size = image.size();
                    for row in 0..rows {
                        for col in 0..cols {
                            let cell_x = st.area.origin.x + f64::from(col) * cell_w;
                            // Top-left-origin rows map to bottom-left origin.
                            let cell_y = st.area.origin.y
                                + st.area.size.height
                                - (f64::from(row) + 1.0) * cell_h;
                            unsafe {
                                draw_image_rotatable(
                                    image,
                                    size,
                                    NSRect::new(
                                        NSPoint::new(cell_x, cell_y),
                                        NSSize::new(cell_w, cell_h),
                                    ),
                                    &settings,
                                );
                            }
                        }
                    }
                }
                PageItem::Pdf(page, page_size) => unsafe {
                    draw_pdf_page(page, *page_size, st.area, &settings);
                },
            }
        }
    }
);

impl PrintPagesView {
    fn new(mtm: MainThreadMarker, state: PrintState, paper: NSSize) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(state));
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), paper);
        let view: Option<Retained<Self>> = unsafe { msg_send![super(this), initWithFrame: frame] };
        view.expect("print view init failed")
    }
}

/// Draw one image inside a printable cell: aspect fit/fill per the
/// settings, 90°-rotated when Auto Rotate wants the swapped orientation
/// (Copies per Page tiling already applied by the caller's grid).
unsafe fn draw_image_rotatable(
    image: &NSImage,
    size: NSSize,
    cell: NSRect,
    settings: &PrintSettings,
) {
    let rotate = settings.auto_rotate
        && should_auto_rotate(cell.size.width, cell.size.height, size.width, size.height);
    let (paper_w, paper_h) = if rotate {
        (cell.size.height, cell.size.width)
    } else {
        (cell.size.width, cell.size.height)
    };
    let dest = fit_rect(paper_w, paper_h, size.width, size.height, settings.scale);
    let saved = NSGraphicsContext::currentContext();
    if let Some(context) = &saved {
        context.saveGraphicsState();
    }
    if rotate {
        // Rotate around the cell center; the fit rect is computed against
        // the swapped (rotated) cell dimensions and drawn relative to the
        // new frame's origin at that center.
        let transform = NSAffineTransform::transform();
        transform.translateXBy_yBy(
            cell.origin.x + cell.size.width / 2.0,
            cell.origin.y + cell.size.height / 2.0,
        );
        transform.rotateByDegrees(90.0);
        transform.concat();
    }
    let origin = if rotate {
        NSPoint::new(
            dest.x - cell.size.height / 2.0,
            dest.y - cell.size.width / 2.0,
        )
    } else {
        NSPoint::new(dest.x + cell.origin.x, dest.y + cell.origin.y)
    };
    image.drawInRect_fromRect_operation_fraction(
        NSRect::new(origin, NSSize::new(dest.width, dest.height)),
        NSRect::ZERO,
        NSCompositingOperation::Copy,
        1.0,
    );
    if let Some(context) = &saved {
        context.restoreGraphicsState();
    }
}

/// Draw one PDF page into the printable area: page space scaled per the
/// scale/rotate settings; Show Notes draws each text annotation's contents
/// in a note box at its bounds.
#[allow(deprecated)] // PDFPage::drawWithBox: is the non-context drawing path PDFKit still honors
unsafe fn draw_pdf_page(
    page: &objc2_pdf_kit::PDFPage,
    page_size: (f64, f64),
    area: NSRect,
    settings: &PrintSettings,
) {
    let (page_w, page_h) = page_size;
    let rotate = settings.auto_rotate
        && should_auto_rotate(area.size.width, area.size.height, page_w, page_h);
    let (paper_w, paper_h) = if rotate {
        (area.size.height, area.size.width)
    } else {
        (area.size.width, area.size.height)
    };
    let dest = fit_rect(paper_w, paper_h, page_w, page_h, settings.scale);
    let saved = NSGraphicsContext::currentContext();
    if let Some(context) = &saved {
        context.saveGraphicsState();
    }
    if rotate {
        let transform = NSAffineTransform::transform();
        transform.translateXBy_yBy(
            area.origin.x + area.size.width / 2.0,
            area.origin.y + area.size.height / 2.0,
        );
        transform.rotateByDegrees(90.0);
        transform.concat();
    }
    // Translate the destination into the current (possibly rotated) frame
    // — whose origin now sits at the area's center — then scale page space
    // onto it and draw.
    let transform = NSAffineTransform::transform();
    transform.translateXBy_yBy(dest.x - paper_w / 2.0, dest.y - paper_h / 2.0);
    transform.scaleXBy_yBy(dest.width / page_w, dest.height / page_h);
    transform.concat();
    unsafe {
        page.drawWithBox(objc2_pdf_kit::PDFDisplayBox::MediaBox);
        if settings.show_notes {
            draw_page_notes(page);
        }
    }
    if let Some(context) = &saved {
        context.restoreGraphicsState();
    }
}

/// Show Notes: each annotation with text content renders as a note box at
/// its bounds (page space, already mapped by the caller's transform).
unsafe fn draw_page_notes(page: &objc2_pdf_kit::PDFPage) {
    unsafe {
        let annotations = page.annotations();
        for index in 0..annotations.count() {
            let annotation = annotations.objectAtIndex(index);
            let Some(contents) = annotation.contents() else {
                continue;
            };
            if contents.length() == 0 {
                continue;
            }
            let bounds = annotation.bounds();
            let note = NSRect::new(
                NSPoint::new(bounds.origin.x + 2.0, bounds.origin.y + 2.0),
                NSSize::new(
                    (bounds.size.width - 4.0).max(0.0),
                    (bounds.size.height - 4.0).max(0.0),
                ),
            );
            NSColor::yellowColor()
                .colorWithAlphaComponent(0.85)
                .setFill();
            NSBezierPath::bezierPathWithRect(note).fill();
            contents.drawInRect_withAttributes(note, None);
        }
    }
}

unsafe fn print_pixels_main_thread(
    pixels: Option<image::RgbaImage>,
    settings: SharedSettings,
    window: Option<Retained<objc2_app_kit::NSWindow>>,
) -> bool {
    #[cfg(test)]
    mark_stage(3);
    let Some(pixels) = pixels else { return false };
    #[cfg(test)]
    {
        // Automated runs stop here: the AppKit print pipeline needs a live
        // main-thread context the GPUI test executor does not provide (the
        // deferred task may poll off-main). The decode succeeded — that is
        // the seam the windowed test proves; the sheet itself is verified
        // manually.
        mark_stage(4);
        PIPELINE_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return true;
    }
    let (width, height) = (pixels.width(), pixels.height());
    let raw = pixels.into_raw();
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let Some(image) = (unsafe { ns_image_from_rgba(mtm, width, height, raw) }) else {
        return false;
    };
    unsafe {
        run_print_operation(
            vec![PageItem::Image(image)],
            false,
            &settings,
            window.as_ref(),
            mtm,
        )
    }
}

/// Decode RGBA8 pixels into an `NSImage` at native resolution; the print
/// context rasterizes at printer quality when drawing.
unsafe fn ns_image_from_rgba(
    mtm: MainThreadMarker,
    width: u32,
    height: u32,
    raw: Vec<u8>,
) -> Option<Retained<NSImage>> {
    let rep: Retained<NSBitmapImageRep> = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            mtm.alloc::<NSBitmapImageRep>(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            (width * 4) as isize,
            32,
        )?
    };
    let dest = rep.bitmapData();
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), dest, raw.len());
    }
    let image = NSImage::initWithSize(
        mtm.alloc::<NSImage>(),
        NSSize::new(f64::from(width), f64::from(height)),
    );
    image.addRepresentation(&rep);
    Some(image)
}

unsafe fn print_pdf_main_thread(
    path: PathBuf,
    settings: SharedSettings,
    window: Option<Retained<objc2_app_kit::NSWindow>>,
) -> bool {
    #[cfg(test)]
    {
        // Same cfg(test) stop as the image path: no AppKit in automated runs.
        PIPELINE_RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        return true;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(
        path.to_string_lossy().as_ref(),
    ));
    let document = unsafe {
        objc2_pdf_kit::PDFDocument::initWithURL(mtm.alloc::<objc2_pdf_kit::PDFDocument>(), &url)
    };
    let Some(document) = document else {
        return false;
    };
    let count = unsafe { document.pageCount() };
    let mut pages = Vec::new();
    for index in 0..count {
        let page = unsafe { document.pageAtIndex(index) };
        let Some(page) = page else {
            continue;
        };
        let bounds = unsafe { page.boundsForBox(objc2_pdf_kit::PDFDisplayBox::MediaBox) };
        if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
            pages.push(PageItem::Pdf(page, (bounds.size.width, bounds.size.height)));
        }
    }
    if pages.is_empty() {
        return false;
    }
    unsafe { run_print_operation(pages, true, &settings, window.as_ref(), mtm) }
}

unsafe fn run_print_operation(
    pages: Vec<PageItem>,
    has_pdf: bool,
    settings: &SharedSettings,
    window: Option<&Retained<objc2_app_kit::NSWindow>>,
    mtm: MainThreadMarker,
) -> bool {
    // Print info cloned from the user's shared defaults (printer, paper),
    // never mutated in place.
    let dict = unsafe { NSPrintInfo::sharedPrintInfo().dictionary() };
    let info = unsafe { NSPrintInfo::initWithDictionary(mtm.alloc::<NSPrintInfo>(), &dict) };
    info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
    info.setHorizontalPagination(NSPrintingPaginationMode::Automatic);
    let paper = info.paperSize();
    let area = NSRect::new(
        NSPoint::new(info.leftMargin(), info.bottomMargin()),
        NSSize::new(
            (paper.width - info.leftMargin() - info.rightMargin()).max(0.0),
            (paper.height - info.topMargin() - info.bottomMargin()).max(0.0),
        ),
    );

    let view = PrintPagesView::new(
        mtm,
        PrintState {
            pages,
            settings: Rc::clone(settings),
            plan: Vec::new(),
            current: 0,
            area,
        },
        paper,
    );
    let operation = NSPrintOperation::printOperationWithView_printInfo(&view, &info);
    let panel = operation.printPanel();
    let accessory = unsafe { build_accessory(mtm, settings, has_pdf) };
    // The binding only exposes the controller form: wrap the accessory view
    // in a plain view controller (no accessorizing key paths needed).
    let controller =
        NSViewController::initWithNibName_bundle(NSViewController::alloc(mtm), None, None);
    controller.setView(&accessory);
    unsafe { panel.addAccessoryController(&controller) };
    operation.setShowsPrintPanel(true);

    #[cfg(not(test))]
    {
        // The sheet outlives this stack frame: the operation retains its
        // view (and the pages inside), the panel retains the accessory
        // controller, and the accessory retains the option sink, so
        // deliberately leak the operation once the sheet is presented.
        let Some(window) = window else { return false };
        unsafe {
            operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                window,
                None,
                None,
                std::ptr::null_mut(),
            );
        }
        std::mem::forget(operation);
        true
    }
    #[cfg(test)]
    true
}

/// Build the print accessory: Scale popup (both), Copies per Page popup
/// (images), Auto Rotate (both), Show Notes and a page-range field (PDFs).
/// Every control funnels one action into the shared settings.
unsafe fn build_accessory(
    mtm: MainThreadMarker,
    settings: &SharedSettings,
    has_pdf: bool,
) -> Retained<NSView> {
    const ROW_HEIGHT: f64 = 24.0;
    const WIDTH: f64 = 300.0;

    let sink = PrintSettingsSink::new(mtm, Rc::clone(settings));
    let rows: usize = if has_pdf { 4 } else { 3 };
    let container = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, ROW_HEIGHT * rows as f64)),
    );

    let add_row = |row: usize, label: &str, control: &NSView| {
        let label = label_text_field(label, mtm);
        label.setFrameOrigin(NSPoint::new(
            0.0,
            (rows - row - 1) as f64 * ROW_HEIGHT + 4.0,
        ));
        label.sizeToFit();
        container.addSubview(&label);
        let mut frame = control.frame();
        frame.origin.x = 110.0;
        frame.origin.y = (rows - row - 1) as f64 * ROW_HEIGHT;
        control.setFrame(frame);
        container.addSubview(control);
    };

    // Scale to Fit / Fill Entire Paper.
    let scale = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(170.0, ROW_HEIGHT)),
        false,
    );
    scale.addItemWithTitle(&NSString::from_str("Scale to Fit"));
    scale.addItemWithTitle(&NSString::from_str("Fill Entire Paper"));
    unsafe {
        scale.setTarget(Some(&sink));
        scale.setAction(Some(sel!(omniPrintOptionChanged:)));
    }
    scale.setTag(TAG_SCALE);
    add_row(0, "Scale", &scale);

    // Copies per Page (image tabs).
    if !has_pdf {
        let copies = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(170.0, ROW_HEIGHT)),
            false,
        );
        for choice in omni_core::print_options::COPIES_PER_PAGE_CHOICES {
            copies.addItemWithTitle(&NSString::from_str(&choice.to_string()));
        }
        unsafe {
            copies.setTarget(Some(&sink));
            copies.setAction(Some(sel!(omniPrintOptionChanged:)));
        }
        copies.setTag(TAG_COPIES);
        add_row(1, "Copies per Page", &copies);
    }

    // Auto Rotate.
    let rotate = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str("Auto Rotate"),
            Some(&sink),
            Some(sel!(omniPrintOptionChanged:)),
            mtm,
        )
    };
    rotate.setTag(TAG_AUTO_ROTATE);
    add_row(2, "Orientation", &rotate);

    // Show Notes + page range (PDF tabs).
    if has_pdf {
        let notes = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Show Notes"),
                Some(&sink),
                Some(sel!(omniPrintOptionChanged:)),
                mtm,
            )
        };
        notes.setTag(TAG_SHOW_NOTES);
        add_row(3, "Notes", &notes);

        let range = string_text_field("", mtm);
        range.setPlaceholderString(Some(&NSString::from_str("All")));
        range.setFrameSize(NSSize::new(170.0, ROW_HEIGHT - 4.0));
        unsafe {
            range.setTarget(Some(&sink));
            range.setAction(Some(sel!(omniPrintOptionChanged:)));
        }
        range.setTag(TAG_PAGE_RANGE);
        add_row(4, "Pages", &range);
    }

    // Keep the sink alive: each control retains it as its target.
    std::mem::forget(sink);
    container
}

fn label_text_field(label: &str, mtm: MainThreadMarker) -> Retained<objc2_app_kit::NSTextField> {
    objc2_app_kit::NSTextField::labelWithString(&NSString::from_str(label), mtm)
}

fn string_text_field(text: &str, mtm: MainThreadMarker) -> Retained<objc2_app_kit::NSTextField> {
    objc2_app_kit::NSTextField::textFieldWithString(&NSString::from_str(text), mtm)
}

/// The accessory's action sink: one selector, sender tags distinguish the
/// control; values mutate the shared settings the print view reads at draw
/// time.
struct PrintSettingsSinkIvars {
    settings: SharedSettings,
}

define_class!(
    // SAFETY: NSObject subclass with one action method mutating the shared
    // settings ivars; AppKit fires it on the main thread only.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPanePrintSettingsSink"]
    #[ivars = PrintSettingsSinkIvars]
    struct PrintSettingsSink;

    impl PrintSettingsSink {
        #[unsafe(method(omniPrintOptionChanged:))]
        unsafe fn option_changed(&self, sender: &NSControl) {
            let mut settings = self.ivars().settings.borrow_mut();
            match sender.tag() {
                TAG_SCALE | TAG_COPIES => {
                    let index: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
                    if sender.tag() == TAG_SCALE {
                        settings.scale = if index == 1 {
                            PrintScale::FillPaper
                        } else {
                            PrintScale::FitToPaper
                        };
                    } else {
                        settings.copies_per_page = omni_core::print_options::COPIES_PER_PAGE_CHOICES
                            .get(index.max(0) as usize)
                            .copied()
                            .unwrap_or(1);
                    }
                }
                TAG_AUTO_ROTATE => {
                    let state: isize = unsafe { msg_send![sender, state] };
                    settings.auto_rotate = state == NSControlStateValueOn;
                }
                TAG_SHOW_NOTES => {
                    let state: isize = unsafe { msg_send![sender, state] };
                    settings.show_notes = state == NSControlStateValueOn;
                }
                TAG_PAGE_RANGE => {
                    let value: *mut NSString = unsafe { msg_send![sender, stringValue] };
                    if let Some(value) = unsafe { value.as_ref() } {
                        settings.page_range = value.to_string();
                    }
                }
                _ => {}
            }
        }
    }
);

impl PrintSettingsSink {
    fn new(mtm: MainThreadMarker, settings: SharedSettings) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PrintSettingsSinkIvars { settings });
        unsafe { msg_send![super(this), init] }
    }
}
