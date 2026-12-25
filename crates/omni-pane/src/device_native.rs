//! The AppKit / ImageCaptureCore half of device import (#461). Scanner:
//! an `ICDeviceBrowser` finds the hardware and Apple's
//! `IKScannerDeviceView` drives the scan in a sheet. iPhone and iPad: the
//! system's "Import from iPhone or iPad" services menu item, which hands
//! the photo back through `readSelectionFromPasteboard:`. Everything runs
//! on the main thread with no GPUI borrow held; results leave only through
//! the one-shot sender.

use std::cell::RefCell;
use std::path::PathBuf;

use futures::channel::oneshot;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSImage, NSMenu, NSMenuItem,
    NSMenuItemImportFromDeviceIdentifier, NSResponder, NSUserInterfaceItemIdentification as _,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSData, NSError, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSURL,
};
use objc2_image_capture_core::{
    ICDevice, ICDeviceBrowser, ICDeviceBrowserDelegate, ICDeviceLocationTypeMask, ICDeviceTypeMask,
    ICScannerDevice,
};
use objc2_quartz::{
    IKScannerDeviceView, IKScannerDeviceViewDelegate, IKScannerDeviceViewDisplayMode,
    IKScannerDeviceViewTransferMode,
};
use omni_core::device_import::{DeviceOutcome, DeviceSource, new_delivery_dir};

type Reply = RefCell<Option<oneshot::Sender<DeviceOutcome>>>;

fn answer(reply: &Reply, outcome: DeviceOutcome) {
    if let Some(sender) = reply.borrow_mut().take() {
        let _ = sender.send(outcome);
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

// ---------------------------------------------------------------------------
// Scanner
// ---------------------------------------------------------------------------

struct ScanIvars {
    reply: Reply,
    parent: Retained<NSWindow>,
    directory: PathBuf,
    browser: RefCell<Option<Retained<ICDeviceBrowser>>>,
    /// The sheet and its scan view, once a scanner has been found.
    sheet: RefCell<Option<(Retained<NSWindow>, Retained<IKScannerDeviceView>)>>,
    files: RefCell<Vec<PathBuf>>,
    error: RefCell<Option<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; all state is in
    // ivars and only touched on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPaneScanSession"]
    #[ivars = ScanIvars]
    struct ScanSession;

    unsafe impl NSObjectProtocol for ScanSession {}

    unsafe impl ICDeviceBrowserDelegate for ScanSession {
        #[unsafe(method(deviceBrowser:didAddDevice:moreComing:))]
        fn did_add(&self, _browser: &ICDeviceBrowser, device: &ICDevice, _more: bool) {
            if self.ivars().sheet.borrow().is_some() || self.ivars().reply.borrow().is_none() {
                return;
            }
            if let Some(scanner) = device.downcast_ref::<ICScannerDevice>() {
                self.present(scanner);
            }
        }

        #[unsafe(method(deviceBrowser:didRemoveDevice:moreGoing:))]
        fn did_remove(&self, _browser: &ICDeviceBrowser, _device: &ICDevice, _more: bool) {}
    }

    unsafe impl IKScannerDeviceViewDelegate for ScanSession {
        #[unsafe(method(scannerDeviceView:didScanToURL:error:))]
        fn did_scan(
            &self,
            _view: Option<&IKScannerDeviceView>,
            url: Option<&NSURL>,
            error: Option<&NSError>,
        ) {
            if let Some(error) = error {
                self.note(error);
            } else if let Some(path) = url.and_then(|url| url.to_file_path()) {
                self.ivars().files.borrow_mut().push(path);
            }
        }

        #[unsafe(method(scannerDeviceView:didEncounterError:))]
        fn did_fail(&self, _view: Option<&IKScannerDeviceView>, error: Option<&NSError>) {
            if let Some(error) = error {
                self.note(error);
            }
        }
    }

    impl ScanSession {
        #[unsafe(method(omniPaneScanDone:))]
        fn done(&self, _sender: Option<&AnyObject>) {
            self.finish();
        }
    }
);

impl ScanSession {
    fn note(&self, error: &NSError) {
        *self.ivars().error.borrow_mut() = Some(error.localizedDescription().to_string());
    }

    fn present(&self, scanner: &ICScannerDevice) {
        let mtm = self.mtm();
        // SAFETY: a plain titled window we retain ourselves.
        let sheet = unsafe {
            let sheet = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0., 0., 720., 520.),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            );
            sheet.setReleasedWhenClosed(false);
            sheet
        };
        // SAFETY: the view and its delegate outlive the sheet, both held
        // by this session; the folder exists.
        let view = unsafe {
            let view = IKScannerDeviceView::initWithFrame(
                IKScannerDeviceView::alloc(mtm),
                rect(0., 48., 720., 472.),
            );
            view.setDelegate(Some(ProtocolObject::from_ref(self)));
            view.setMode(IKScannerDeviceViewDisplayMode::Advanced);
            view.setTransferMode(IKScannerDeviceViewTransferMode::FileBased);
            view.setHasDisplayModeSimple(true);
            view.setHasDisplayModeAdvanced(true);
            view.setDisplaysDownloadsDirectoryControl(false);
            view.setDisplaysPostProcessApplicationControl(false);
            if let Some(url) = NSURL::from_directory_path(&self.ivars().directory) {
                view.setDownloadsDirectory(Some(&url));
            }
            view.setDocumentName(Some(&NSString::from_str("Scan")));
            view.setScannerDevice(Some(scanner));
            view
        };
        // SAFETY: the action is implemented above on the retained target.
        let done = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Done"),
                Some(self),
                Some(sel!(omniPaneScanDone:)),
                mtm,
            )
        };
        done.setFrame(rect(610., 8., 96., 32.));
        done.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        if let Some(content) = sheet.contentView() {
            content.addSubview(&view);
            content.addSubview(&done);
        }
        self.ivars()
            .parent
            .beginSheet_completionHandler(&sheet, None);
        *self.ivars().sheet.borrow_mut() = Some((sheet, view));
    }

    /// Close the sheet, stop browsing and report what arrived.
    fn finish(&self) {
        if let Some(browser) = self.ivars().browser.borrow_mut().take() {
            // SAFETY: stops a browser this session started.
            unsafe { browser.stop() };
        }
        if let Some((sheet, view)) = self.ivars().sheet.borrow().as_ref() {
            self.ivars().parent.endSheet(sheet);
            sheet.orderOut(None);
            // SAFETY: detaching releases the view's device session.
            unsafe { view.setDelegate(None) };
        }
        let files = std::mem::take(&mut *self.ivars().files.borrow_mut());
        let outcome = match self.ivars().error.borrow_mut().take() {
            _ if !files.is_empty() => DeviceOutcome::Files(files),
            Some(error) => DeviceOutcome::Failed(error),
            None => DeviceOutcome::Cancelled,
        };
        answer(&self.ivars().reply, outcome);
    }
}

thread_local! {
    // AppKit holds delegates weakly: the latest sessions are retained here
    // until the next request replaces them.
    static SCAN: RefCell<Option<Retained<ScanSession>>> = const { RefCell::new(None) };
    static PHONE: RefCell<Option<Retained<Requestor>>> = const { RefCell::new(None) };
}

/// Start looking for a scanner. A scan sheet already open answers the new
/// request with `Cancelled`.
pub(crate) fn start_scan(window: &NSWindow, reply: oneshot::Sender<DeviceOutcome>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if SCAN.with_borrow(|scan| {
        scan.as_ref()
            .is_some_and(|session| session.ivars().reply.borrow().is_some())
    }) {
        let _ = reply.send(DeviceOutcome::Cancelled);
        return;
    }
    let directory = match new_delivery_dir() {
        Ok(directory) => directory,
        Err(error) => {
            let _ = reply.send(DeviceOutcome::Failed(error.to_string()));
            return;
        }
    };
    let session = ScanSession::alloc(mtm).set_ivars(ScanIvars {
        reply: RefCell::new(Some(reply)),
        parent: window.retain(),
        directory,
        browser: RefCell::new(None),
        sheet: RefCell::new(None),
        files: RefCell::new(Vec::new()),
        error: RefCell::new(None),
    });
    // SAFETY: NSObject's designated initializer.
    let session: Retained<ScanSession> = unsafe { msg_send![super(session), init] };
    // SAFETY: the delegate is retained below for as long as the browser runs.
    let browser = unsafe {
        let browser = ICDeviceBrowser::new();
        browser.setDelegate(Some(ProtocolObject::from_ref(&*session)));
        browser.setBrowsedDeviceTypeMask(ICDeviceTypeMask(
            ICDeviceTypeMask::Scanner.0
                | ICDeviceLocationTypeMask::Local.0
                | ICDeviceLocationTypeMask::Shared.0
                | ICDeviceLocationTypeMask::Bonjour.0,
        ));
        browser
    };
    *session.ivars().browser.borrow_mut() = Some(browser.clone());
    SCAN.set(Some(session));
    // SAFETY: the browser is configured and its delegate is alive.
    unsafe { browser.start() };
}

/// The discovery window closed: with no scanner found, say so.
pub(crate) fn end_discovery() {
    let Some(session) = SCAN.with_borrow(Clone::clone) else {
        return;
    };
    if session.ivars().sheet.borrow().is_none() && session.ivars().reply.borrow().is_some() {
        answer(
            &session.ivars().reply,
            DeviceOutcome::Unavailable(DeviceSource::Scanner.unavailable_notice()),
        );
        session.finish();
    }
}

// ---------------------------------------------------------------------------
// iPhone and iPad (Continuity Camera)
// ---------------------------------------------------------------------------

/// Pasteboard types accepted from the device, with the extension each is
/// saved under. PDF comes from "Scan Documents".
const PASTEBOARD_TYPES: [(&str, &str); 4] = [
    ("com.adobe.pdf", "pdf"),
    ("public.jpeg", "jpg"),
    ("public.png", "png"),
    ("public.tiff", "tiff"),
];

struct RequestorIvars {
    reply: Reply,
    accepts_pdf: bool,
}

define_class!(
    // SAFETY: an invisible NSView that only adds services-protocol methods
    // and never draws.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPaneImportRequestor"]
    #[ivars = RequestorIvars]
    struct Requestor;

    impl Requestor {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method_id(validRequestorForSendType:returnType:))]
        fn valid_requestor(
            &self,
            send: Option<&NSString>,
            returns: Option<&NSString>,
        ) -> Option<Retained<AnyObject>> {
            let wanted = returns.is_some_and(|kind| {
                let kind = kind.to_string();
                (self.ivars().accepts_pdf || kind != "com.adobe.pdf")
                    && NSImage::imageTypes()
                        .iter()
                        .any(|image| image.to_string() == kind)
            });
            if wanted && send.is_none_or(|kind| kind.length() == 0) {
                let this: &AnyObject = self;
                Some(this.retain())
            } else {
                // SAFETY: forwards to NSResponder's implementation.
                unsafe {
                    msg_send![super(self), validRequestorForSendType: send, returnType: returns]
                }
            }
        }

        #[unsafe(method(readSelectionFromPasteboard:))]
        fn read_selection(&self, pasteboard: &objc2_app_kit::NSPasteboard) -> bool {
            let found = PASTEBOARD_TYPES
                .iter()
                .filter(|(_, extension)| self.ivars().accepts_pdf || *extension != "pdf")
                .find_map(|(kind, extension)| {
                    pasteboard
                        .dataForType(&NSString::from_str(kind))
                        .map(|data| (data, *extension))
                })
                // HEIC and other image-only deliveries convert through AppKit.
                .or_else(|| {
                    NSImage::initWithPasteboard(NSImage::alloc(), pasteboard)
                        .and_then(|image| image.TIFFRepresentation())
                        .map(|data| (data, "tiff"))
                });
            let outcome = match found {
                Some((data, extension)) => save(&data, extension),
                None => DeviceOutcome::Failed("The device sent nothing readable".to_owned()),
            };
            let delivered = matches!(outcome, DeviceOutcome::Files(_));
            answer(&self.ivars().reply, outcome);
            self.removeFromSuperview();
            delivered
        }
    }
);

fn save(data: &NSData, extension: &str) -> DeviceOutcome {
    let written = new_delivery_dir().and_then(|dir| {
        let path = dir.join(format!("Import.{extension}"));
        std::fs::write(&path, data.to_vec())?;
        Ok(path)
    });
    match written {
        Ok(path) => DeviceOutcome::Files(vec![path]),
        Err(error) => DeviceOutcome::Failed(error.to_string()),
    }
}

/// Offer the system's "Import from iPhone or iPad" menu over `host`. The
/// photo arrives later through the requestor; a newer request replaces an
/// older one.
pub(crate) fn start_device_import(
    host: &NSView,
    accepts_pdf: bool,
    reply: oneshot::Sender<DeviceOutcome>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(old) = PHONE.take() {
        answer(&old.ivars().reply, DeviceOutcome::Cancelled);
        old.removeFromSuperview();
    }
    let requestor = Requestor::alloc(mtm).set_ivars(RequestorIvars {
        reply: RefCell::new(Some(reply)),
        accepts_pdf,
    });
    let bounds = host.bounds();
    let anchor = rect(bounds.size.width / 2., bounds.size.height / 2., 1., 1.);
    // SAFETY: NSView's designated initializer.
    let requestor: Retained<Requestor> =
        unsafe { msg_send![super(requestor), initWithFrame: anchor] };
    host.addSubview(&requestor);
    if let Some(window) = host.window() {
        window.makeFirstResponder(Some(&requestor));
    }
    PHONE.set(Some(requestor.clone()));

    let menu = NSMenu::new(mtm);
    let item = NSMenuItem::new(mtm);
    item.setTitle(&NSString::from_str("Import from iPhone or iPad"));
    // SAFETY: the system constant that asks AppKit to fill in this item.
    item.setIdentifier(Some(unsafe { NSMenuItemImportFromDeviceIdentifier }));
    menu.addItem(&item);
    let chosen = menu.popUpMenuPositioningItem_atLocation_inView(
        None,
        NSPoint::new(0., 0.),
        Some(&requestor),
    );
    // AppKit gives the item a submenu only when a device can serve it.
    let offered = item
        .submenu()
        .is_some_and(|devices| devices.numberOfItems() > 0);
    if !chosen {
        let outcome = if offered {
            DeviceOutcome::Cancelled
        } else {
            DeviceOutcome::Unavailable(DeviceSource::Device.unavailable_notice())
        };
        answer(&requestor.ivars().reply, outcome);
        requestor.removeFromSuperview();
    }
}
