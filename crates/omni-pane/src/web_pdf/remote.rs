//! The off-screen view behind Capture Website URL… (#642). Unlike a local
//! document it runs the page's scripts, so it is isolated instead: its own
//! non-persistent data store, no message handlers or URL schemes of ours, no
//! UI delegate (no pop-ups or dialogs) and only web navigations. Dropping the
//! [`Render`] stops the load and releases the view.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::DynBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{
    NSError, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKNavigationResponse, WKNavigationResponsePolicy, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

use omni_core::capture::website::WebsitePage;
use omni_core::web_pdf::PageSetup;

use super::{Offscreen, Render, Step};

#[derive(Default)]
struct State {
    /// The first load's outcome, and when it arrived.
    finished: RefCell<Option<(Instant, Result<(), String>)>>,
    /// The main frame asked for something that is not a page.
    unshowable: Cell<bool>,
}

impl State {
    fn finish(&self, outcome: Result<(), String>) {
        self.finished
            .borrow_mut()
            .get_or_insert((Instant::now(), outcome));
    }
}

define_class!(
    // SAFETY: a main-thread protocol whose methods match its signatures.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPaneWebsiteCapture"]
    #[ivars = Rc<State>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        /// The page may move around the web, never to files or other apps.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let (url, main) = unsafe {
                (
                    action.request().URL(),
                    action.targetFrame().is_none_or(|f| f.isMainFrame()),
                )
            };
            let scheme = url.and_then(|u| u.scheme()).map(|s| s.to_string());
            let allowed = match scheme.as_deref() {
                Some("http" | "https") => true,
                // Frames build themselves from these.
                Some("about" | "data" | "blob") => !main,
                _ => false,
            };
            decide.call((if allowed {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        /// Downloads are refused; nothing is saved but the capture.
        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn respond(
            &self,
            _: &WKWebView,
            response: &WKNavigationResponse,
            decide: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let (shown, main) =
                unsafe { (response.canShowMIMEType(), response.isForMainFrame()) };
            if !shown && main {
                self.ivars().unshowable.set(true);
            }
            decide.call((if shown {
                WKNavigationResponsePolicy::Allow
            } else {
                WKNavigationResponsePolicy::Cancel
            },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().finish(Ok(()));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.fail(error);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_early(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.fail(error);
        }
    }
);

impl Delegate {
    fn fail(&self, error: &NSError) {
        // A redirect or script replacing the load is not a failure.
        if error.code() == -999 {
            return;
        }
        let state = self.ivars();
        state.finish(Err(if state.unshowable.get() {
            "The address is a download, not a web page".into()
        } else {
            format!(
                "WebKit could not load the page: {}",
                error.localizedDescription()
            )
        }));
    }
}

impl Render {
    /// Load `page` in a fresh isolated view. It reads as loaded once the page
    /// has finished and its settle delay has passed.
    pub(crate) fn website(
        page: &WebsitePage,
        setup: PageSetup,
        mtm: MainThreadMarker,
    ) -> Result<Self, String> {
        let url = NSURL::URLWithString(&NSString::from_str(&page.url))
            .ok_or("WebKit does not understand that address")?;
        let frame = NSRect::new(
            NSPoint::ZERO,
            NSSize::new(page.viewport.0.into(), page.viewport.1.into()),
        );
        let state: Rc<State> = Default::default();
        let delegate = Delegate::alloc(mtm).set_ivars(state.clone());
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        let (web, window) = unsafe {
            let configuration = WKWebViewConfiguration::new(mtm);
            configuration.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            configuration.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::All);
            let web = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(mtm),
                frame,
                &configuration,
            );
            web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window.setContentView(Some(&web));
            web.loadRequest(&NSURLRequest::requestWithURL(&url));
            (web, window)
        };
        let wait = Duration::from_millis(page.wait_ms);
        Ok(Self {
            web,
            setup,
            step: Step::Loading,
            offscreen: Some(Offscreen {
                window,
                // Holds the delegate, which the view only borrows.
                loaded: Box::new(move || {
                    let _keep = &delegate;
                    match &*state.finished.borrow() {
                        Some((at, Ok(()))) if at.elapsed() >= wait => Some(Ok(())),
                        Some((_, Err(reason))) => Some(Err(reason.clone())),
                        _ => None,
                    }
                }),
            }),
            started: Instant::now(),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
