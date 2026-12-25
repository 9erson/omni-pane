//! The Mac's own camera for Import from Camera (#461) and signature capture
//! (#444): an AVFoundation session with a live preview in a sheet, one still
//! photo, and the session stopped as soon as the sheet closes. The photo
//! stays in memory and leaves only through the one-shot sender. Nothing
//! touches the camera until one of those commands runs.

use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use futures::channel::oneshot;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{NSBackingStoreType, NSButton, NSView, NSWindow, NSWindowStyleMask};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureDevice, AVCaptureDeviceInput, AVCapturePhoto,
    AVCapturePhotoCaptureDelegate, AVCapturePhotoOutput, AVCapturePhotoSettings, AVCaptureSession,
    AVCaptureVideoPreviewLayer, AVMediaTypeVideo, AVVideoCodecKey, AVVideoCodecTypeJPEG,
};
use objc2_foundation::{
    MainThreadMarker, NSBundle, NSDictionary, NSError, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString,
};
use omni_core::device_import::{
    CameraAccess, CameraGate, DeviceOutcome, DeviceSource, camera_gate, camera_permission_notice,
    camera_ready,
};

struct CameraIvars {
    id: u64,
    reply: RefCell<Option<oneshot::Sender<DeviceOutcome>>>,
    parent: Retained<NSWindow>,
    sheet: RefCell<Option<Retained<NSWindow>>>,
    shoot: RefCell<Option<Retained<NSButton>>>,
    session: Retained<AVCaptureSession>,
    output: Retained<AVCapturePhotoOutput>,
    /// The output holds its delegate weakly.
    photo: Retained<PhotoDelegate>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; all state is in
    // ivars. The buttons run on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPaneCameraSession"]
    #[ivars = CameraIvars]
    struct CameraSession;

    unsafe impl NSObjectProtocol for CameraSession {}

    impl CameraSession {
        #[unsafe(method(omniPaneCameraShoot:))]
        fn shoot(&self, _sender: Option<&AnyObject>) {
            self.capture();
        }

        #[unsafe(method(omniPaneCameraCancel:))]
        fn cancel(&self, _sender: Option<&AnyObject>) {
            self.finish(DeviceOutcome::Cancelled);
        }
    }
);

define_class!(
    // SAFETY: NSObject has no subclassing requirements. AVFoundation may call
    // the delegate on any queue, so it holds only the immutable session id
    // and touches nothing else there.
    #[unsafe(super(NSObject))]
    #[name = "OmniPaneCameraPhoto"]
    #[ivars = u64]
    struct PhotoDelegate;

    unsafe impl NSObjectProtocol for PhotoDelegate {}

    unsafe impl AVCapturePhotoCaptureDelegate for PhotoDelegate {
        #[unsafe(method(captureOutput:didFinishProcessingPhoto:error:))]
        fn did_finish(
            &self,
            _output: &AVCapturePhotoOutput,
            photo: &AVCapturePhoto,
            error: Option<&NSError>,
        ) {
            let outcome = match error {
                Some(error) => DeviceOutcome::Failed(error.localizedDescription().to_string()),
                // SAFETY: the photo is valid for this callback.
                None => match unsafe { photo.fileDataRepresentation() } {
                    Some(data) => DeviceOutcome::Data {
                        bytes: data.to_vec(),
                        extension: "jpg",
                    },
                    None => DeviceOutcome::Failed("The camera sent nothing readable".to_owned()),
                },
            };
            let id = *self.ivars();
            DispatchQueue::main().exec_async(move || {
                if let Some(camera) = open_camera(id) {
                    camera.finish(outcome);
                }
            });
        }
    }
);

/// Starting and stopping a session blocks, so both run here, in order.
static SESSION_QUEUE: LazyLock<DispatchRetained<DispatchQueue>> =
    LazyLock::new(|| DispatchQueue::new("omni-pane.camera", None));

struct SessionHandle(Retained<AVCaptureSession>);

// SAFETY: AVCaptureSession's start and stop may be called off the main
// thread, and this handle is used for nothing else.
unsafe impl Send for SessionHandle {}

impl SessionHandle {
    fn start(self, id: u64) {
        // SAFETY: the session is configured; `finish` stops it.
        unsafe { self.0.startRunning() };
        DispatchQueue::main().exec_async(move || {
            if let Some(camera) = open_camera(id) {
                camera.started();
            }
        });
    }

    fn stop(self) {
        // SAFETY: stopping a session this module started.
        unsafe { self.0.stopRunning() };
    }
}

/// The open camera, if it is still the session `id` names. Main thread only.
fn open_camera(id: u64) -> Option<Retained<CameraSession>> {
    CAMERA.with_borrow(|camera| camera.clone().filter(|camera| camera.ivars().id == id))
}

impl CameraSession {
    /// The session finished starting: allow the shot, or report why not.
    fn started(&self) {
        // SAFETY: a state query on the session this object owns.
        if !unsafe { self.ivars().session.isRunning() } {
            self.finish(DeviceOutcome::Failed(
                "The camera could not start".to_owned(),
            ));
        } else if let Some(shoot) = self.ivars().shoot.borrow().as_ref() {
            shoot.setEnabled(true);
        }
    }

    /// Take one JPEG still; the delegate answers.
    fn capture(&self) {
        // SAFETY: state queries on the session and output this object owns.
        let (running, connected) = unsafe {
            (
                self.ivars().session.isRunning(),
                AVMediaTypeVideo
                    .and_then(|video| self.ivars().output.connectionWithMediaType(video))
                    .is_some_and(|connection| connection.isActive() && connection.isEnabled()),
            )
        };
        if let Err(reason) = camera_ready(running, connected) {
            self.finish(DeviceOutcome::Failed(reason.to_owned()));
            return;
        }
        // SAFETY: the codec constants are valid NSStrings, and the output was
        // just checked to have a live connection.
        unsafe {
            let (Some(key), Some(jpeg)) = (AVVideoCodecKey, AVVideoCodecTypeJPEG) else {
                return;
            };
            let value: &AnyObject = jpeg;
            let format = NSDictionary::from_slices(&[key], &[value]);
            let settings = AVCapturePhotoSettings::photoSettingsWithFormat(Some(&format));
            self.ivars().output.capturePhotoWithSettings_delegate(
                &settings,
                ProtocolObject::from_ref(&*self.ivars().photo),
            );
        }
    }

    /// Stop the camera, close the sheet, answer and let the session go. Safe
    /// to call twice.
    fn finish(&self, outcome: DeviceOutcome) {
        // `CAMERA` may hold the last reference to `self`.
        let _keep = self.retain();
        if open_camera(self.ivars().id).is_some() {
            CAMERA.set(None);
        }
        let session = SessionHandle(self.ivars().session.clone());
        SESSION_QUEUE.exec_async(move || session.stop());
        if let Some(sheet) = self.ivars().sheet.borrow_mut().take() {
            self.ivars().parent.endSheet(&sheet);
            sheet.orderOut(None);
        }
        if let Some(sender) = self.ivars().reply.borrow_mut().take() {
            let _ = sender.send(outcome);
        }
    }
}

thread_local! {
    // The sheet's buttons hold their target weakly.
    static CAMERA: RefCell<Option<Retained<CameraSession>>> = const { RefCell::new(None) };
}

fn access() -> CameraAccess {
    // SAFETY: a system constant and a class query that never prompts.
    let status = unsafe {
        AVMediaTypeVideo.map(|video| AVCaptureDevice::authorizationStatusForMediaType(video))
    };
    match status {
        Some(AVAuthorizationStatus::Authorized) => CameraAccess::Authorized,
        Some(AVAuthorizationStatus::NotDetermined) => CameraAccess::NotDetermined,
        Some(AVAuthorizationStatus::Restricted) => CameraAccess::Restricted,
        _ => CameraAccess::Denied,
    }
}

/// Without this key macOS kills the process on first camera access, so an
/// unbundled build (`cargo run`) reports the camera as unavailable instead.
fn declares_camera_use() -> bool {
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str("NSCameraUsageDescription"))
        .is_some()
}

/// Ask for permission only if it is undecided. The receiver resolves to
/// the notice to show when the camera must not open. macOS answers on an
/// arbitrary queue, hence the channel.
pub(crate) fn request_access() -> oneshot::Receiver<Result<(), &'static str>> {
    let (sender, answer) = oneshot::channel();
    if !declares_camera_use() {
        let _ = sender.send(Err(
            "The camera is available only in the packaged Omni Pane app",
        ));
        return answer;
    }
    match camera_gate(access()) {
        CameraGate::Open => {
            let _ = sender.send(Ok(()));
        }
        CameraGate::Refused => {
            let _ = sender.send(Err(camera_permission_notice()));
        }
        CameraGate::Ask => {
            let sender = std::sync::Mutex::new(Some(sender));
            let handler = RcBlock::new(move |granted: Bool| {
                if let Some(sender) = sender.lock().ok().and_then(|mut slot| slot.take()) {
                    let _ = sender.send(if granted.as_bool() {
                        Ok(())
                    } else {
                        Err(camera_permission_notice())
                    });
                }
            });
            // SAFETY: AVFoundation copies the block; it captures only Send
            // state. `access` already proved the media type exists.
            unsafe {
                if let Some(video) = AVMediaTypeVideo {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &handler);
                }
            }
        }
    }
    answer
}

/// Present the camera sheet. A sheet already open answers the new request
/// with `Cancelled`.
pub(crate) fn start(window: &NSWindow, reply: oneshot::Sender<DeviceOutcome>) {
    if CAMERA.with_borrow(|camera| {
        camera
            .as_ref()
            .is_some_and(|session| session.ivars().reply.borrow().is_some())
    }) {
        let _ = reply.send(DeviceOutcome::Cancelled);
        return;
    }
    present(window, reply);
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn present(window: &NSWindow, reply: oneshot::Sender<DeviceOutcome>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: the system's default video device, wired into a session this
    // function owns; every `can…` check precedes its `add…`.
    let (session, output) = unsafe {
        let device =
            AVMediaTypeVideo.and_then(|video| AVCaptureDevice::defaultDeviceWithMediaType(video));
        let Some(device) = device else {
            let _ = reply.send(DeviceOutcome::Unavailable(
                DeviceSource::Camera.unavailable_notice(),
            ));
            return;
        };
        let input = match AVCaptureDeviceInput::deviceInputWithDevice_error(&device) {
            Ok(input) => input,
            Err(error) => {
                let _ = reply.send(DeviceOutcome::Failed(
                    error.localizedDescription().to_string(),
                ));
                return;
            }
        };
        let session = AVCaptureSession::new();
        let output = AVCapturePhotoOutput::new();
        if !session.canAddInput(&input) || !session.canAddOutput(&output) {
            let _ = reply.send(DeviceOutcome::Failed(
                "The camera cannot take photos".to_owned(),
            ));
            return;
        }
        session.addInput(&input);
        session.addOutput(&output);
        (session, output)
    };
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let photo = PhotoDelegate::alloc().set_ivars(id);
    // SAFETY: NSObject's designated initializer.
    let photo: Retained<PhotoDelegate> = unsafe { msg_send![super(photo), init] };
    let camera = CameraSession::alloc(mtm).set_ivars(CameraIvars {
        id,
        photo,
        shoot: RefCell::new(None),
        reply: RefCell::new(Some(reply)),
        parent: window.retain(),
        sheet: RefCell::new(None),
        session: session.clone(),
        output,
    });
    // SAFETY: NSObject's designated initializer.
    let camera: Retained<CameraSession> = unsafe { msg_send![super(camera), init] };

    // SAFETY: a plain titled window we retain ourselves.
    let sheet = unsafe {
        let sheet = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0., 0., 640., 408.),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        );
        sheet.setReleasedWhenClosed(false);
        sheet
    };
    let preview = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 48., 640., 360.));
    // SAFETY: a preview layer over the session above, hosted by its own view.
    unsafe {
        let layer = AVCaptureVideoPreviewLayer::layerWithSession(&session);
        layer.setFrame(preview.bounds());
        preview.setLayer(Some(&layer));
        preview.setWantsLayer(true);
    }
    let button = |title: &str, action, x: f64, key: &str| {
        // SAFETY: both actions are implemented above on the retained target.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(&camera),
                Some(action),
                mtm,
            )
        };
        button.setFrame(rect(x, 8., 120., 32.));
        button.setKeyEquivalent(&NSString::from_str(key));
        button
    };
    let cancel = button("Cancel", sel!(omniPaneCameraCancel:), 384., "\u{1b}");
    let shoot = button("Take Photo", sel!(omniPaneCameraShoot:), 510., "\r");
    if let Some(content) = sheet.contentView() {
        content.addSubview(&preview);
        content.addSubview(&cancel);
        content.addSubview(&shoot);
    }
    // Enabled once the session is running.
    shoot.setEnabled(false);
    *camera.ivars().shoot.borrow_mut() = Some(shoot);
    *camera.ivars().sheet.borrow_mut() = Some(sheet.clone());
    CAMERA.set(Some(camera));
    window.beginSheet_completionHandler(&sheet, None);
    let session = SessionHandle(session);
    SESSION_QUEUE.exec_async(move || session.start(id));
}
