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
//! Under `cfg(test)` the sheet is skipped: windowed tests see the content
//! that would have reached it, and main-thread tests print that content to
//! a PDF file with no panel.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::Context;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
#[cfg(not(test))]
use objc2_app_kit::NSViewController;
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSBezierPath, NSBitmapImageRep, NSButton,
    NSCalibratedRGBColorSpace, NSColor, NSCompositingOperation, NSControl, NSControlStateValueOn,
    NSGraphicsContext, NSImage, NSPopUpButton, NSPrintInfo, NSPrintOperation,
    NSPrintingPaginationMode, NSStringDrawing, NSView,
};
use objc2_foundation::{NSAffineTransform, NSPoint, NSRange, NSRect, NSSize, NSString};

use omni_core::print_options::{
    PrintRect, PrintScale, PrintSettings, copies_grid, parse_page_range, place,
};

/// Which surface a printable tab resolves to before any AppKit work.
pub(crate) enum PrintTarget {
    /// Forward to the browser view's WebKit print pipeline.
    Browser,
    /// Decode and print the shown image.
    Image,
    /// Print the PDF the active viewer shows, through PDFKit.
    Pdf,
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
            resource: Resource::Media { state, .. },
            ..
        } => match state.kind() {
            ViewerKind::Image => Some(PrintTarget::Image),
            ViewerKind::Pdf => Some(PrintTarget::Pdf),
            _ => None,
        },
        _ => None,
    }
}

impl crate::Workspace {
    /// Print what the active tab shows.
    pub(crate) fn print_tab(
        &mut self,
        target: PrintTarget,
        w: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.state.current();
        match target {
            PrintTarget::Browser => {
                if let Some(crate::tab_view::TabView::Browser(browser)) = self.views.get(&current) {
                    browser.update(cx, |browser, cx| {
                        browser.run_command(crate::browser::BrowserCommand::Print, w, cx)
                    });
                }
            }
            PrintTarget::Image => {
                if let Some(crate::tab_view::TabView::Image(view)) = self.views.get(&current) {
                    let view = view.read(cx);
                    let Some(job) = view.pixel_job() else {
                        self.report_toast("Cannot print: the image is not loaded", cx);
                        return;
                    };
                    let edits = view.session_edits();
                    let pixels = cx.background_executor().spawn(async move {
                        let pixels = (job.decode)()?;
                        Ok(PrintContent::Image(edits.apply_to_pixels(pixels, 1.0)))
                    });
                    print(w, cx, pixels);
                }
            }
            PrintTarget::Pdf => {
                if let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(&current) {
                    let source = view.update(cx, |view, cx| view.print_source(cx));
                    print(w, cx, async move { source.await.map(PrintContent::Pdf) });
                }
            }
        }
    }
}

/// What one print run draws.
pub(crate) enum PrintContent {
    /// The image as shown, unsaved edits included.
    Image(image::RgbaImage),
    /// The PDF, unsaved edits included.
    Pdf(PdfSource),
}

/// Where PDFKit reads the document from: the untouched file, or bytes the
/// pdfium worker serialized because the file is locked or out of date.
pub(crate) enum PdfSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// Load `content`, then present the native print sheet deferred (no App
/// borrow held). Any failure on the way raises a pill.
pub(crate) fn print(
    w: &mut gpui::Window,
    cx: &mut Context<crate::Workspace>,
    content: impl Future<Output = Result<PrintContent, String>> + 'static,
) {
    let window_ns = printable_window(w);
    cx.spawn(async move |weak, cx| {
        let content = content.await;
        // One-tick yield so the launch is a fresh main-queue block (the
        // established #274/#337 hygiene); skipped under cfg(test), where
        // the deferred task must run inside `run_until_parked`.
        #[cfg(not(test))]
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1))
            .await;
        let outcome = content.and_then(|content| present(content, window_ns));
        if let Err(reason) = outcome {
            let _ = weak.update(cx, |this, cx| {
                this.report_failure(format!("Cannot print: {reason}"), cx);
            });
        }
    })
    .detach();
}

// What windowed tests see instead of a sheet: every content that would have
// reached AppKit. Thread-local, like the other fixtures.
#[cfg(test)]
thread_local! {
    static PRINTED: RefCell<Vec<PrintContent>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn take_printed() -> Vec<PrintContent> {
    PRINTED.with_borrow_mut(std::mem::take)
}

#[cfg(test)]
fn present(
    content: PrintContent,
    _: Option<Retained<objc2_app_kit::NSWindow>>,
) -> Result<(), String> {
    PRINTED.with_borrow_mut(|printed| printed.push(content));
    Ok(())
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
    /// PDFKit pages only point back at their document, and draw nothing once
    /// it is gone. The sheet draws long after the loader returned.
    _document: Option<Retained<objc2_pdf_kit::PDFDocument>>,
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
            // The panel edits the operation's own print info, so paper and
            // orientation are only final here. AppKit asks again for every
            // preview refresh and for the real run.
            if let Some(operation) = NSPrintOperation::currentOperation(self.mtm()) {
                let info = operation.printInfo();
                self.setFrameSize(info.paperSize());
                self.ivars().borrow_mut().area = page_area(&info);
            }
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

        /// The page rectangle is the whole paper, margins and all, so it
        /// always sits at the paper's corner.
        #[unsafe(method(locationOfPrintRect:))]
        fn location_of_print_rect(&self, _rect: NSRect) -> NSPoint {
            NSPoint::ZERO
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
                    for row in 0..rows {
                        for col in 0..cols {
                            let cell_x = st.area.origin.x + f64::from(col) * cell_w;
                            // Top-left-origin rows map to bottom-left origin.
                            let cell_y = st.area.origin.y
                                + st.area.size.height
                                - (f64::from(row) + 1.0) * cell_h;
                            draw_image(
                                image,
                                NSRect::new(
                                    NSPoint::new(cell_x, cell_y),
                                    NSSize::new(cell_w, cell_h),
                                ),
                                &settings,
                            );
                        }
                    }
                }
                PageItem::Pdf(page, page_size) => {
                    draw_pdf_page(page, *page_size, st.area, &settings);
                }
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

/// The printable area of `info`'s paper in the view's coordinates.
fn page_area(info: &NSPrintInfo) -> NSRect {
    let paper = info.paperSize();
    let area = omni_core::print_options::printable_area(
        (paper.width, paper.height),
        (info.leftMargin(), info.rightMargin()),
        (info.topMargin(), info.bottomMargin()),
    );
    NSRect::new(
        NSPoint::new(area.x, area.y),
        NSSize::new(area.width, area.height),
    )
}

/// Run `draw` with the origin at the middle of `area`, turned when Auto
/// Rotate asks, and clipped to the area so Fill Entire Paper crops.
fn draw_placed(
    area: NSRect,
    content: (f64, f64),
    settings: &PrintSettings,
    draw: impl FnOnce(NSRect),
) {
    let Some(context) = NSGraphicsContext::currentContext() else {
        return;
    };
    let placed = place(
        PrintRect {
            x: area.origin.x,
            y: area.origin.y,
            width: area.size.width,
            height: area.size.height,
        },
        content,
        settings,
    );
    context.saveGraphicsState();
    NSBezierPath::clipRect(area);
    let transform = NSAffineTransform::transform();
    transform.translateXBy_yBy(placed.center.0, placed.center.1);
    if placed.rotated {
        transform.rotateByDegrees(90.0);
    }
    transform.concat();
    draw(NSRect::new(
        NSPoint::new(placed.rect.x, placed.rect.y),
        NSSize::new(placed.rect.width, placed.rect.height),
    ));
    context.restoreGraphicsState();
}

/// Draw one image inside a printable cell (Copies per Page tiling already
/// applied by the caller's grid).
fn draw_image(image: &NSImage, cell: NSRect, settings: &PrintSettings) {
    let size = image.size();
    draw_placed(cell, (size.width, size.height), settings, |rect| {
        image.drawInRect_fromRect_operation_fraction(
            rect,
            NSRect::ZERO,
            NSCompositingOperation::SourceOver,
            1.0,
        );
    });
}

/// The box a PDF page prints: what the viewer shows.
const PAGE_BOX: objc2_pdf_kit::PDFDisplayBox = objc2_pdf_kit::PDFDisplayBox::CropBox;

/// The size a page draws at. PDFKit applies the page's own rotation when it
/// draws but reports the box unrotated.
fn upright_size(page: &objc2_pdf_kit::PDFPage) -> (f64, f64) {
    let (size, rotation) = unsafe { (page.boundsForBox(PAGE_BOX).size, page.rotation()) };
    if rotation.rem_euclid(180) == 90 {
        (size.height, size.width)
    } else {
        (size.width, size.height)
    }
}

/// Draw one PDF page into the printable area; Show Notes draws each text
/// annotation's contents in a note box at its bounds.
fn draw_pdf_page(
    page: &objc2_pdf_kit::PDFPage,
    page_size: (f64, f64),
    area: NSRect,
    settings: &PrintSettings,
) {
    draw_placed(area, page_size, settings, |rect| {
        let Some(context) = NSGraphicsContext::currentContext() else {
            return;
        };
        let transform = NSAffineTransform::transform();
        transform.translateXBy_yBy(rect.origin.x, rect.origin.y);
        transform.scaleXBy_yBy(
            rect.size.width / page_size.0,
            rect.size.height / page_size.1,
        );
        transform.concat();
        unsafe {
            page.drawWithBox_toContext(PAGE_BOX, &context.CGContext());
            if settings.show_notes {
                draw_page_notes(page);
            }
        }
    });
}

/// Show Notes: each annotation with text content renders as a note box at
/// its bounds, mapped from page space to the upright page the caller drew.
unsafe fn draw_page_notes(page: &objc2_pdf_kit::PDFPage) {
    unsafe {
        let map = page.transformForBox(PAGE_BOX);
        let upright = |x: f64, y: f64| {
            (
                map.a * x + map.c * y + map.tx,
                map.b * x + map.d * y + map.ty,
            )
        };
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
            let (x0, y0) = upright(bounds.origin.x, bounds.origin.y);
            let (x1, y1) = upright(
                bounds.origin.x + bounds.size.width,
                bounds.origin.y + bounds.size.height,
            );
            let note = NSRect::new(
                NSPoint::new(x0.min(x1) + 2.0, y0.min(y1) + 2.0),
                NSSize::new(
                    ((x1 - x0).abs() - 4.0).max(0.0),
                    ((y1 - y0).abs() - 4.0).max(0.0),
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

/// Decode RGBA8 pixels into an `NSImage` at native resolution; the print
/// context rasterizes at printer quality when drawing.
fn ns_image_from_rgba(
    mtm: MainThreadMarker,
    mut pixels: image::RgbaImage,
) -> Option<Retained<NSImage>> {
    // AppKit reads the plane as premultiplied. Paper is white, so blending
    // onto white here settles translucent pixels exactly.
    for pixel in pixels.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in 0..3 {
            let value = u16::from(pixel[channel]) * alpha + 255 * (255 - alpha);
            pixel[channel] = (value / 255) as u8;
        }
        pixel[3] = 255;
    }
    let (width, height) = pixels.dimensions();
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
    let raw = pixels.as_raw();
    unsafe {
        std::ptr::copy_nonoverlapping(raw.as_ptr(), rep.bitmapData(), raw.len());
    }
    let image = NSImage::initWithSize(
        mtm.alloc::<NSImage>(),
        NSSize::new(f64::from(width), f64::from(height)),
    );
    image.addRepresentation(&rep);
    Some(image)
}

type PdfPages = (Retained<objc2_pdf_kit::PDFDocument>, Vec<PageItem>);

fn load_pdf(source: PdfSource, mtm: MainThreadMarker) -> Result<PdfPages, String> {
    use objc2_pdf_kit::PDFDocument;
    let allocated = mtm.alloc::<PDFDocument>();
    let document = unsafe {
        match source {
            PdfSource::File(path) => {
                let url = objc2_foundation::NSURL::from_file_path(&path)
                    .ok_or("the file path is not valid")?;
                PDFDocument::initWithURL(allocated, &url)
            }
            PdfSource::Bytes(bytes) => {
                PDFDocument::initWithData(allocated, &objc2_foundation::NSData::with_bytes(&bytes))
            }
        }
    }
    .ok_or("macOS cannot read this PDF")?;
    if unsafe { document.isLocked() } {
        return Err("the PDF is locked".into());
    }
    let pages: Vec<_> = (0..unsafe { document.pageCount() })
        .filter_map(|index| unsafe { document.pageAtIndex(index) })
        .map(|page| {
            let size = upright_size(&page);
            PageItem::Pdf(page, size)
        })
        .filter(|page| matches!(page, PageItem::Pdf(_, (w, h)) if *w > 0.0 && *h > 0.0))
        .collect();
    if pages.is_empty() {
        return Err("the PDF has no printable pages".into());
    }
    Ok((document, pages))
}

/// The print operation over `content`, without any panel yet.
fn print_operation(
    content: PrintContent,
    settings: &SharedSettings,
    info: &NSPrintInfo,
    mtm: MainThreadMarker,
) -> Result<Retained<NSPrintOperation>, String> {
    let (document, pages) = match content {
        PrintContent::Image(pixels) => {
            let image = ns_image_from_rgba(mtm, pixels).ok_or("not enough memory for the image")?;
            (None, vec![PageItem::Image(image)])
        }
        PrintContent::Pdf(source) => {
            let (document, pages) = load_pdf(source, mtm)?;
            (Some(document), pages)
        }
    };
    info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
    info.setHorizontalPagination(NSPrintingPaginationMode::Automatic);
    let view = PrintPagesView::new(
        mtm,
        PrintState {
            pages,
            _document: document,
            settings: Rc::clone(settings),
            plan: Vec::new(),
            current: 0,
            area: page_area(info),
        },
        info.paperSize(),
    );
    Ok(NSPrintOperation::printOperationWithView_printInfo(
        &view, info,
    ))
}

#[cfg(not(test))]
fn present(
    content: PrintContent,
    window: Option<Retained<objc2_app_kit::NSWindow>>,
) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("printing needs the main thread")?;
    let window = window.ok_or("this window has closed")?;
    let has_pdf = matches!(content, PrintContent::Pdf(_));
    let settings: SharedSettings = Rc::new(RefCell::new(PrintSettings::default()));
    // Print info cloned from the user's shared defaults (printer, paper),
    // never mutated in place.
    let dict = unsafe { NSPrintInfo::sharedPrintInfo().dictionary() };
    let info = unsafe { NSPrintInfo::initWithDictionary(mtm.alloc::<NSPrintInfo>(), &dict) };
    let operation = print_operation(content, &settings, &info, mtm)?;
    let panel = operation.printPanel();
    let accessory = unsafe { build_accessory(mtm, &settings, has_pdf) };
    // The binding only exposes the controller form: wrap the accessory view
    // in a plain view controller (no accessorizing key paths needed).
    let controller =
        NSViewController::initWithNibName_bundle(NSViewController::alloc(mtm), None, None);
    controller.setView(&accessory);
    unsafe { panel.addAccessoryController(&controller) };
    operation.setShowsPrintPanel(true);
    // The sheet outlives this stack frame: the operation retains its view
    // (and the pages inside), the panel retains the accessory controller,
    // and the accessory retains the option sink, so deliberately leak the
    // operation once the sheet is presented.
    unsafe {
        operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
            &window,
            None,
            None,
            std::ptr::null_mut(),
        );
    }
    std::mem::forget(operation);
    Ok(())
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

    let next_row = std::cell::Cell::new(0);
    let add_row = |label: &str, control: &NSView| {
        let row = next_row.replace(next_row.get() + 1);
        debug_assert!(row < rows, "the container is sized for {rows} rows");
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
    add_row("Scale", &scale);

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
        add_row("Copies per Page", &copies);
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
    add_row("Orientation", &rotate);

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
        add_row("Notes", &notes);

        let range = string_text_field("", mtm);
        range.setPlaceholderString(Some(&NSString::from_str("All")));
        range.setFrameSize(NSSize::new(170.0, ROW_HEIGHT - 4.0));
        unsafe {
            range.setTarget(Some(&sink));
            range.setAction(Some(sel!(omniPrintOptionChanged:)));
        }
        range.setTag(TAG_PAGE_RANGE);
        add_row("Pages", &range);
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::main_thread_test::on_main_thread;

    /// Print `content` to a PDF file, no panel, on `paper` with 36-point
    /// margins, after `edit` changed the operation's own print info the way
    /// the panel does.
    fn printed(
        content: PrintContent,
        settings: PrintSettings,
        edit: impl FnOnce(&NSPrintInfo),
        mtm: MainThreadMarker,
    ) -> Retained<objc2_pdf_kit::PDFPage> {
        use objc2_app_kit::{NSPrintJobSavingURL, NSPrintSaveJob};
        static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let output = std::env::temp_dir().join(format!(
            "omni-459-print-{}-{}.pdf",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&output);
        let url = objc2_foundation::NSURL::from_file_path(&output).unwrap();
        let dict = unsafe { NSPrintInfo::sharedPrintInfo().dictionary() };
        let info = unsafe { NSPrintInfo::initWithDictionary(mtm.alloc::<NSPrintInfo>(), &dict) };
        info.setPaperSize(NSSize::new(612.0, 792.0));
        for set in [
            NSPrintInfo::setLeftMargin,
            NSPrintInfo::setRightMargin,
            NSPrintInfo::setTopMargin,
            NSPrintInfo::setBottomMargin,
        ] {
            set(&info, 36.0);
        }
        unsafe {
            info.setJobDisposition(NSPrintSaveJob);
            let _: () = msg_send![&*info.dictionary(), setObject: &*url,
                forKey: NSPrintJobSavingURL];
        }
        let shared: SharedSettings = Rc::new(RefCell::new(settings));
        let operation = print_operation(content, &shared, &info, mtm).unwrap();
        operation.setShowsPrintPanel(false);
        operation.setShowsProgressPanel(false);
        edit(&operation.printInfo());
        assert!(operation.runOperation(), "print to {}", output.display());
        let bytes = std::fs::read(&output).unwrap();
        std::fs::remove_file(&output).unwrap();
        let (document, mut pages) = load_pdf(PdfSource::Bytes(bytes), mtm).unwrap();
        std::mem::forget(document);
        match pages.remove(0) {
            PageItem::Pdf(page, _) => page,
            PageItem::Image(_) => unreachable!(),
        }
    }

    /// The box of non-white pixels as `[left, bottom, right, top]` points.
    fn ink(page: &objc2_pdf_kit::PDFPage, mtm: MainThreadMarker) -> [isize; 4] {
        let (w, h) = upright_size(page);
        let canvas = image::RgbaImage::from_pixel(w as u32, h as u32, image::Rgba([255; 4]));
        let image = ns_image_from_rgba(mtm, canvas).unwrap();
        let rep = image.representations().objectAtIndex(0);
        let rep = rep.downcast_ref::<NSBitmapImageRep>().unwrap();
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(rep).unwrap();
        unsafe { page.drawWithBox_toContext(PAGE_BOX, &context.CGContext()) };
        context.flushGraphics();
        let row = rep.bytesPerRow() as usize;
        let data = rep.bitmapData();
        let mut found = [isize::MAX, isize::MAX, -1, -1];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let green = unsafe { *data.add(y * row + x * 4 + 1) };
                if green < 128 {
                    let (x, y) = (x as isize, h as isize - 1 - y as isize);
                    found = [
                        found[0].min(x),
                        found[1].min(y),
                        found[2].max(x + 1),
                        found[3].max(y + 1),
                    ];
                }
            }
        }
        found
    }

    fn near(found: [isize; 4], expected: [isize; 4]) {
        assert!(
            found.iter().zip(expected).all(|(a, b)| (a - b).abs() <= 2),
            "ink at {found:?}, expected {expected:?}"
        );
    }

    fn red(w: u32, h: u32) -> PrintContent {
        PrintContent::Image(image::RgbaImage::from_pixel(
            w,
            h,
            image::Rgba([255, 0, 0, 255]),
        ))
    }

    /// A one-page PDF filled red, `rotate`d as asked.
    fn red_pdf(w: i64, h: i64, rotate: i64) -> PrintContent {
        use lopdf::{Document, Object, Stream, dictionary};
        let mut doc = Document::with_version("1.4");
        let content = doc.add_object(Stream::new(
            dictionary! {},
            format!("1 0 0 rg 0 0 {w} {h} re f").into_bytes(),
        ));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content, "Rotate" => rotate,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
        });
        doc.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        PrintContent::Pdf(PdfSource::Bytes(bytes))
    }

    #[test]
    fn pages_print_centered_inside_the_margins() {
        on_main_thread("print_layout");
    }

    pub(crate) fn print_layout(mtm: MainThreadMarker) {
        let fit = PrintSettings::default;
        // 540×720 points lie inside the margins of Letter paper.
        let square = [36, 126, 576, 666];
        near(ink(&printed(red(90, 90), fit(), |_| {}, mtm), mtm), square);
        near(
            ink(&printed(red_pdf(90, 90, 0), fit(), |_| {}, mtm), mtm),
            square,
        );
        // A page turned by its own /Rotate prints upright.
        let tall = [126, 36, 486, 756];
        near(
            ink(&printed(red_pdf(200, 100, 90), fit(), |_| {}, mtm), mtm),
            tall,
        );
        // Auto Rotate turns a wide page onto the tall paper.
        let turned = PrintSettings {
            auto_rotate: true,
            ..fit()
        };
        near(
            ink(&printed(red_pdf(200, 100, 0), turned, |_| {}, mtm), mtm),
            tall,
        );
    }

    #[test]
    fn paper_changes_made_in_the_panel_are_honored() {
        on_main_thread("print_paper");
    }

    pub(crate) fn print_paper(mtm: MainThreadMarker) {
        let page = printed(
            red_pdf(100, 100, 0),
            PrintSettings::default(),
            |info| info.setPaperSize(NSSize::new(400.0, 300.0)),
            mtm,
        );
        assert_eq!(upright_size(&page), (400.0, 300.0));
        near(ink(&page, mtm), [86, 36, 314, 264]);
    }

    #[test]
    fn every_accessory_row_lies_inside_the_accessory() {
        on_main_thread("print_accessory");
    }

    pub(crate) fn print_accessory(mtm: MainThreadMarker) {
        for has_pdf in [false, true] {
            let settings: SharedSettings = Default::default();
            let accessory = unsafe { build_accessory(mtm, &settings, has_pdf) };
            let height = accessory.frame().size.height;
            let mut rows: Vec<_> = accessory
                .subviews()
                .iter()
                .filter(|view| view.frame().origin.x > 100.0)
                .map(|view| view.frame().origin.y)
                .collect();
            assert!(rows.iter().all(|y| (0.0..height).contains(y)), "{rows:?}");
            rows.dedup();
            assert_eq!(rows.len(), if has_pdf { 4 } else { 3 });
        }
    }

    #[test]
    fn an_unreadable_pdf_is_an_error() {
        on_main_thread("print_unreadable");
    }

    pub(crate) fn print_unreadable(mtm: MainThreadMarker) {
        let junk = PdfSource::Bytes(b"%PDF-1.7 junk".to_vec());
        assert!(load_pdf(junk, mtm).is_err());
    }
}
