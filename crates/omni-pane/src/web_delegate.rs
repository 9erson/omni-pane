//! What `lb-wry` leaves out of its WebKit delegates: JavaScript dialogs, failed
//! loads and `Content-Disposition: attachment`. [`PageDelegate`] stands in
//! front of wry's two delegates, answers these itself and forwards every other
//! message to them.

use std::cell::RefCell;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility as _, NSAlert, NSAlertFirstButtonReturn, NSModalResponse, NSTextField,
};
use objc2_foundation::{NSError, NSHTTPURLResponse, NSPoint, NSRect, NSSize, NSString, ns_string};
use objc2_web_kit::{
    WKFrameInfo, WKNavigation, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKUIDelegate, WKWebView,
};
use wry::WebViewExtMacOS as _;

/// How a page load ended without a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadStop {
    /// The address turned into a download, or its load was not allowed.
    NoPage,
    /// The address could not be reached.
    Failed,
}

/// `None` for a load that another one replaced.
fn load_stop(domain: &str, code: isize) -> Option<LoadStop> {
    match (domain, code) {
        ("NSURLErrorDomain", -999) => None,
        // WebKit's "Frame load interrupted" and "Plug-in handled load".
        ("WebKitErrorDomain", 102 | 204) => Some(LoadStop::NoPage),
        _ => Some(LoadStop::Failed),
    }
}

/// Whether a `Content-Disposition` header asks for a download. An unknown
/// type counts as `attachment` (RFC 6266); a header that only names the file
/// does not.
fn is_attachment(header: &str) -> bool {
    let kind = header.split(';').next().unwrap_or("").trim();
    !kind.is_empty() && !kind.contains('=') && !kind.eq_ignore_ascii_case("inline")
}

#[derive(Clone, Copy, PartialEq)]
enum Dialog {
    Alert,
    Confirm,
    Prompt,
}

/// Which site last opened a dialog, and whether it may open more.
#[derive(Default)]
struct Asked {
    site: String,
    muted: bool,
}

pub(crate) struct Ivars {
    /// wry's navigation and UI delegates.
    navigation: Retained<AnyObject>,
    ui: Retained<AnyObject>,
    stopped: Box<dyn Fn(LoadStop)>,
    asked: std::rc::Rc<RefCell<Asked>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the methods match
    // their protocols' signatures.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPanePageDelegate"]
    #[ivars = Ivars]
    pub(crate) struct PageDelegate;

    impl PageDelegate {
        #[unsafe(method(respondsToSelector:))]
        fn responds(&self, selector: Sel) -> bool {
            let own: bool = unsafe { msg_send![super(self), respondsToSelector: selector] };
            own || self.forward(selector).is_some()
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn target(&self, selector: Sel) -> *mut AnyObject {
            self.forward(selector)
                .map_or(std::ptr::null_mut(), |to| std::ptr::from_ref(to).cast_mut())
        }
    }

    unsafe impl NSObjectProtocol for PageDelegate {}

    unsafe impl WKNavigationDelegate for PageDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn respond(
            &self,
            page: &WKWebView,
            response: &WKNavigationResponse,
            decide: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let (reply, shown, main) = unsafe {
                (
                    response.response(),
                    response.canShowMIMEType(),
                    response.isForMainFrame(),
                )
            };
            let attached = reply
                .downcast_ref::<NSHTTPURLResponse>()
                .and_then(|http| {
                    http.valueForHTTPHeaderField(ns_string!("Content-Disposition"))
                })
                .is_some_and(|header| is_attachment(&header.to_string()));
            if main && (attached || !shown) {
                (self.ivars().stopped)(LoadStop::NoPage);
            }
            if attached {
                decide.call((WKNavigationResponsePolicy::Download,));
                return;
            }
            // SAFETY: wry's delegate implements this method.
            unsafe {
                let _: () = msg_send![
                    &*self.ivars().navigation,
                    webView: page,
                    decidePolicyForNavigationResponse: response,
                    decisionHandler: decide
                ];
            }
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            if let Some(stop) = load_stop(&error.domain().to_string(), error.code()) {
                (self.ivars().stopped)(stop);
            }
        }
    }

    unsafe impl WKUIDelegate for PageDelegate {
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(
            &self,
            page: &WKWebView,
            message: &NSString,
            frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn()>,
        ) {
            let done = done.copy();
            self.ask(page, Dialog::Alert, message, None, frame, move |_| {
                done.call(());
            });
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(
            &self,
            page: &WKWebView,
            message: &NSString,
            frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(objc2::runtime::Bool)>,
        ) {
            let done = done.copy();
            self.ask(page, Dialog::Confirm, message, None, frame, move |answer| {
                done.call((answer.is_some().into(),));
            });
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(
            &self,
            page: &WKWebView,
            message: &NSString,
            default: Option<&NSString>,
            frame: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let done = done.copy();
            self.ask(page, Dialog::Prompt, message, default, frame, move |answer| {
                done.call((answer
                    .as_deref()
                    .map_or(std::ptr::null_mut(), |text| {
                        std::ptr::from_ref(text).cast_mut()
                    }),));
            });
        }
    }
);

impl PageDelegate {
    /// Take over from wry's delegates. WebKit holds delegates weakly, so the
    /// caller keeps the result for as long as the page.
    pub(crate) fn install(
        web: &wry::WebView,
        stopped: impl Fn(LoadStop) + 'static,
    ) -> Option<Retained<Self>> {
        let mtm = MainThreadMarker::new()?;
        let page = web.webview();
        // SAFETY: wry keeps both delegates alive with its web view.
        let (navigation, ui): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
            (
                msg_send![&*page, navigationDelegate],
                msg_send![&*page, UIDelegate],
            )
        };
        let this = Self::alloc(mtm).set_ivars(Ivars {
            navigation: navigation?,
            ui: ui?,
            stopped: Box::new(stopped),
            asked: Default::default(),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        unsafe {
            page.setNavigationDelegate(Some(ProtocolObject::from_ref(&*this)));
            page.setUIDelegate(Some(ProtocolObject::from_ref(&*this)));
        }
        Some(this)
    }

    /// wry's delegate for a message this class does not answer.
    fn forward(&self, selector: Sel) -> Option<&AnyObject> {
        let ivars = self.ivars();
        [&ivars.navigation, &ivars.ui]
            .into_iter()
            .map(|delegate| &**delegate)
            // SAFETY: every delegate is an NSObject.
            .find(|delegate| unsafe { msg_send![*delegate, respondsToSelector: selector] })
    }

    /// Show the page's dialog as a sheet on its window. `answer` runs exactly
    /// once: with the text typed (empty outside a prompt) for OK, else `None`.
    fn ask(
        &self,
        page: &WKWebView,
        dialog: Dialog,
        message: &NSString,
        default: Option<&NSString>,
        frame: &WKFrameInfo,
        answer: impl Fn(Option<Retained<NSString>>) + 'static,
    ) {
        let mtm = self.mtm();
        let site = unsafe { frame.securityOrigin().host() }.to_string();
        let asked = self.ivars().asked.clone();
        let again = {
            let mut asked = asked.borrow_mut();
            let again = asked.site == site;
            if !again {
                *asked = Asked {
                    site: site.clone(),
                    muted: false,
                };
            }
            if asked.muted {
                drop(asked);
                return answer(None);
            }
            again
        };
        let Some(window) = page.window() else {
            return answer(None);
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&dialog_title(&site)));
        alert.setInformativeText(message);
        alert.addButtonWithTitle(ns_string!("OK"));
        if dialog != Dialog::Alert {
            alert.addButtonWithTitle(ns_string!("Cancel"));
        }
        // A page that keeps asking must not hold the window.
        alert.setShowsSuppressionButton(again);
        if let Some(button) = alert.suppressionButton() {
            button.setTitle(ns_string!("Don’t show more dialogs from this site"));
        }
        let field = (dialog == Dialog::Prompt).then(|| {
            let field = NSTextField::textFieldWithString(default.unwrap_or(ns_string!("")), mtm);
            field.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(260., 24.)));
            field.setAccessibilityLabel(Some(message));
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            field
        });
        let shown = alert.clone();
        let finished = RcBlock::new(move |response: NSModalResponse| {
            let muted = again
                && (shown.suppressionButton())
                    .is_some_and(|button| button.state() == objc2_app_kit::NSControlStateValueOn);
            if muted {
                asked.borrow_mut().muted = true;
            }
            answer((response == NSAlertFirstButtonReturn).then(|| {
                field
                    .as_ref()
                    .map_or_else(NSString::new, |field| field.stringValue())
            }));
        });
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&finished));
    }
}

fn dialog_title(site: &str) -> String {
    if site.is_empty() {
        "This page says".into()
    } else {
        format!("{site} says")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_are_told_from_displayed_content() {
        for header in [
            "attachment",
            "Attachment; filename=\"a.csv\"",
            " attachment ;filename=a.txt",
            "form-data; name=a",
        ] {
            assert!(is_attachment(header), "{header}");
        }
        for header in ["", "inline", "INLINE; filename=a.pdf", "filename=a.csv"] {
            assert!(!is_attachment(header), "{header}");
        }
    }

    #[test]
    fn only_unreachable_addresses_count_as_failed() {
        assert_eq!(load_stop("NSURLErrorDomain", -999), None);
        assert_eq!(load_stop("WebKitErrorDomain", 102), Some(LoadStop::NoPage));
        assert_eq!(load_stop("NSURLErrorDomain", -1003), Some(LoadStop::Failed));
    }

    #[test]
    fn dialogs_name_the_site_that_asks() {
        assert_eq!(dialog_title("example.com"), "example.com says");
        assert_eq!(dialog_title(""), "This page says");
    }
}
