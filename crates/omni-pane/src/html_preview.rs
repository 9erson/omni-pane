//! The rendered side of an HTML document: an embedded WebKit view with the
//! browser tab's isolation (no IPC handler, no custom protocol, so page
//! content reaches neither app commands nor the shell). Scripts and
//! subresources, remote ones included, follow WebKit's defaults.
//!
//! WebKit gives an in-memory page no access to local files on its own. A
//! `file:` load grants that access to the whole web view, so a draft first
//! loads the file on disk and, once that load commits, replaces it with the
//! unsaved text, using the file's URL as its base. Nothing is written to disk.
//! With no file on disk there is nothing to load first (WebKit does not load
//! folders), so that draft renders without its local assets.

use crate::Workspace;
use crate::webview::WebView;
use gpui::{AppContext, Context, Entity, Task, Window};
use omni_core::{Id, Resource};
use std::{cell::Cell, path::Path, rc::Rc};
use url::Url;
use wry::{NewWindowResponse, WebViewBuilder};

/// What the preview should be showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HtmlLoad {
    /// The saved file, by its own URL.
    File(Url),
    /// Unsaved text rendered as if it lived at `base`. With `grant`, the file
    /// at `base` loads first so relative assets are readable.
    Draft {
        html: String,
        base: Url,
        grant: bool,
    },
}

impl HtmlLoad {
    /// `None` when the path cannot be expressed as a `file:` URL.
    pub(crate) fn new(path: &Path, dirty: bool, text: &str) -> Option<Self> {
        let base = Url::from_file_path(path).ok()?;
        let on_disk = path.is_file();
        if !dirty && on_disk {
            return Some(Self::File(base));
        }
        Some(Self::Draft {
            html: text.to_owned(),
            base,
            grant: on_disk,
        })
    }
}

const LOOP_NOTICE: &str = "<!doctype html><meta charset=utf-8><body style=\"font:13px -apple-system\">\
This page keeps redirecting to a remote address, so the preview stopped following it.";

pub(crate) enum PageEvent {
    /// WebKit committed this page.
    Started(String),
    NewTab(String),
}

fn is_remote(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// Frames may load what a browser page could; app-launching schemes
/// (`mailto:`, custom protocols) are refused, as in the browser tab.
fn preview_allows(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        matches!(
            url.scheme(),
            "file" | "http" | "https" | "about" | "data" | "blob"
        )
    })
}

/// Whether the reader just clicked, or is pressing Return on, something. The
/// navigation handler hears only a URL, and a page that redirects by itself
/// must not be taken for a followed link.
fn reader_acted() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }
    const COMBINED_SESSION: i32 = 0;
    const LEFT_MOUSE_UP: u32 = 2;
    const RETURN: u16 = 36;
    const KEYPAD_ENTER: u16 = 76;
    // SAFETY: both only read the session's event counters.
    unsafe {
        CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION, LEFT_MOUSE_UP) < 0.5
            || CGEventSourceKeyState(COMBINED_SESSION, RETURN)
            || CGEventSourceKeyState(COMBINED_SESSION, KEYPAD_ENTER)
    }
}

/// What to do when the preview lands on a remote page.
#[derive(Debug, PartialEq, Eq)]
enum Remote {
    /// Open it in a browser tab and bring the document back.
    OpenTab,
    /// The page redirects by itself and already got its tab: stop there.
    Stop,
}

/// Every followed link opens a tab. A page's own redirect opens only one for
/// the life of the preview, so neither a timer nor a refresh per keystroke
/// can keep opening tabs.
fn on_remote(followed: bool, redirected: &mut bool) -> Remote {
    if followed || !std::mem::replace(redirected, true) {
        Remote::OpenTab
    } else {
        Remote::Stop
    }
}

pub(crate) struct HtmlSurface {
    pub web: Entity<WebView>,
    /// Sequence number of the last applied [`HtmlLoad`].
    pub applied: u64,
    /// The web view can read local files.
    granted: bool,
    /// The current load came from disk, so its commit grants that access.
    from_disk: bool,
    pending: Option<(String, Url)>,
    shown: bool,
    /// The reader followed a remote link since the last load.
    followed: Rc<Cell<bool>>,
    /// A redirect of the page's own already opened a browser tab.
    redirected: bool,
    /// Shows the page's JavaScript dialogs.
    _delegate: Option<objc2::rc::Retained<crate::web_delegate::PageDelegate>>,
    _events: Task<()>,
}

impl HtmlSurface {
    pub(crate) fn new(
        tab: Id,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Result<Self, String> {
        let (tx, rx) = smol::channel::unbounded();
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update_in(cx, |this, w, cx| this.html_event(tab, event, w, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let load_tx = tx.clone();
        let followed = Rc::new(Cell::new(false));
        let on_navigate = followed.clone();
        let web = WebViewBuilder::new()
            .with_incognito(true)
            .with_navigation_handler(move |url| {
                if is_remote(&url) && reader_acted() {
                    on_navigate.set(true);
                }
                preview_allows(&url)
            })
            .with_download_started_handler(|_, _| false)
            .with_on_page_load_handler(move |event, url| {
                if matches!(event, wry::PageLoadEvent::Started) {
                    let _ = load_tx.try_send(PageEvent::Started(url));
                }
            })
            .with_new_window_req_handler(move |url, _| {
                if is_remote(&url) {
                    let _ = tx.try_send(PageEvent::NewTab(url));
                }
                NewWindowResponse::Deny
            })
            .build_as_child(window)
            .map_err(|err| err.to_string())?;
        let delegate = crate::web_delegate::PageDelegate::install(&web, |_| {});
        Ok(Self {
            _delegate: delegate,
            web: cx.new(|cx| WebView::new(web, window, cx)),
            applied: 0,
            granted: false,
            from_disk: false,
            pending: None,
            shown: true,
            followed,
            redirected: false,
            _events: events,
        })
    }

    pub(crate) fn apply(&mut self, load: &HtmlLoad, seq: u64, cx: &mut Context<Workspace>) {
        self.applied = seq;
        self.pending = None;
        self.followed.set(false);
        self.from_disk = match load {
            HtmlLoad::File(_) => true,
            HtmlLoad::Draft { grant, .. } => *grant && !self.granted,
        };
        match load {
            HtmlLoad::File(url) => self.load_url(url.as_str(), cx),
            HtmlLoad::Draft { html, base, .. } if self.from_disk => {
                self.pending = Some((html.clone(), base.clone()));
                self.load_url(base.as_str(), cx);
            }
            HtmlLoad::Draft { html, base, .. } => self.load_string(html, base, cx),
        }
    }

    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<Workspace>) {
        if self.shown != shown {
            self.shown = shown;
            self.web
                .update(cx, |web, _| if shown { web.show() } else { web.hide() });
        }
    }

    /// The page, to place in a pane.
    pub(crate) fn element(&self) -> Entity<WebView> {
        self.web.clone()
    }

    pub(crate) fn scroll_to_heading(&self, row: usize, cx: &mut Context<Workspace>) {
        let _ = self.web.read(cx).raw().evaluate_script(&format!(
            "document.querySelectorAll('h1,h2,h3,h4,h5,h6')[{row}]?.scrollIntoView()"
        ));
    }

    fn load_url(&self, url: &str, cx: &mut Context<Workspace>) {
        let _ = self.web.read(cx).raw().load_url(url);
    }

    fn load_string(&self, html: &str, base: &Url, cx: &mut Context<Workspace>) {
        use objc2::{msg_send, runtime::AnyObject};
        use objc2_foundation::{NSString, NSURL};
        use wry::WebViewExtMacOS;
        let webview = self.web.read(cx).raw().webview();
        let html = NSString::from_str(html);
        let base = NSURL::URLWithString(&NSString::from_str(base.as_str()));
        // SAFETY: `-[WKWebView loadHTMLString:baseURL:]` takes an NSString and
        // a nullable NSURL, and returns an autoreleased navigation handle.
        unsafe {
            let _: *mut AnyObject =
                msg_send![&*webview, loadHTMLString: &*html, baseURL: base.as_deref()];
        }
    }
}

impl Workspace {
    fn html_event(&mut self, tab: Id, event: PageEvent, w: &mut Window, cx: &mut Context<Self>) {
        match event {
            PageEvent::NewTab(url) => self.add(Resource::Browser(url), false, w, cx),
            // The preview shows local pages only: a link or redirect to a
            // remote one moves to a browser tab and the document comes back.
            PageEvent::Started(url) if is_remote(&url) => {
                let Some((load, seq)) = self
                    .previews
                    .get(&tab)
                    .and_then(|p| Some((p.html_load.clone()?, p.html_seq)))
                else {
                    return;
                };
                let Some(surface) = self.html_surface(tab) else {
                    return;
                };
                // Another site can mean another web process, without the access.
                surface.granted = false;
                match on_remote(surface.followed.take(), &mut surface.redirected) {
                    Remote::OpenTab => {
                        surface.apply(&load, seq, cx);
                        self.add(Resource::Browser(url), false, w, cx);
                    }
                    Remote::Stop => {
                        surface.from_disk = false;
                        surface.pending = None;
                        let _ = surface.web.read(cx).raw().load_html(LOOP_NOTICE);
                    }
                }
            }
            PageEvent::Started(url) => {
                // A draft without a file also commits under a `file:` URL,
                // but only a load from disk brings read access.
                if let Some(surface) = self.html_surface(tab)
                    && url.starts_with("file:")
                    && surface.from_disk
                {
                    surface.granted = true;
                    if let Some((html, base)) = surface.pending.take() {
                        surface.load_string(&html, &base, cx);
                    }
                }
            }
        }
    }

    /// The preview's native view, when it shows the text the editor holds now.
    pub(crate) fn current_html_page(
        &self,
        tab: Id,
        cx: &gpui::App,
    ) -> Option<crate::web_pdf::LivePage> {
        use wry::WebViewExtMacOS as _;
        let preview = self
            .previews
            .get(&tab)
            .filter(|_| self.html_rendered(tab))?;
        let surface = preview.html.as_ref()?;
        let revision = self.buffers.get(preview.doc)?.revision();
        if surface.applied != preview.html_seq || preview.html_revision != revision {
            return None;
        }
        let page = surface.web.read(cx).raw().webview();
        Some(objc2::rc::Retained::into_super(page))
    }

    fn html_surface(&mut self, tab: Id) -> Option<&mut HtmlSurface> {
        self.previews.get_mut(&tab)?.html.as_mut()
    }

    /// Create, feed and show or hide the native preview views. A web view
    /// floats above GPUI content, so it shows only for a visible, unobscured
    /// Preview or Split tab.
    pub(crate) fn sync_html_surfaces(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // Test windows have no native parent for a web view.
        if cfg!(test) {
            return;
        }
        let unobscured = omni_core::browser_visibility::browser_visible(
            self.has_overlay(),
            self.drag_target.is_some(),
            self.open_popovers.open_count(),
        );
        let visible: Vec<Id> = self
            .state
            .layout()
            .panes()
            .into_iter()
            .filter(|p| !self.zen.is_on() || p.id == self.state.active())
            .map(|p| p.active)
            .collect();
        let tabs: Vec<Id> = self.previews.keys().copied().collect();
        for tab in tabs {
            let shown = unobscured && visible.contains(&tab) && self.html_rendered(tab);
            let Some(preview) = self.previews.get_mut(&tab) else {
                continue;
            };
            if shown
                && preview.html.is_none()
                && preview.html_load.is_some()
                && preview.error.is_none()
            {
                match HtmlSurface::new(tab, w, cx) {
                    Ok(surface) => preview.html = Some(surface),
                    Err(err) => preview.error = Some(format!("Preview unavailable: {err}")),
                }
            }
            if let Some(surface) = preview.html.as_mut() {
                surface.set_shown(shown, cx);
                if shown
                    && surface.applied != preview.html_seq
                    && let Some(load) = &preview.html_load
                {
                    surface.apply(load, preview.html_seq, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_file_loads_by_url_and_a_draft_stays_in_memory() {
        let dir = std::env::temp_dir().join(format!("omni-html-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("page.html");
        std::fs::write(&path, "<p>saved</p>").unwrap();
        let url = Url::from_file_path(&path).unwrap();
        assert_eq!(
            HtmlLoad::new(&path, false, "<p>saved</p>"),
            Some(HtmlLoad::File(url.clone()))
        );
        assert_eq!(
            HtmlLoad::new(&path, true, "<p>draft</p>"),
            Some(HtmlLoad::Draft {
                html: "<p>draft</p>".into(),
                base: url.clone(),
                grant: true,
            })
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            HtmlLoad::new(&path, false, "gone"),
            Some(HtmlLoad::Draft {
                html: "gone".into(),
                base: url,
                grant: false,
            })
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn links_always_open_but_a_redirecting_page_opens_one_tab() {
        let mut redirected = false;
        for _ in 0..3 {
            assert_eq!(on_remote(true, &mut redirected), Remote::OpenTab);
        }
        assert_eq!(on_remote(false, &mut redirected), Remote::OpenTab);
        assert_eq!(on_remote(false, &mut redirected), Remote::Stop);
        assert_eq!(on_remote(true, &mut redirected), Remote::OpenTab);
        assert_eq!(on_remote(false, &mut redirected), Remote::Stop);
    }

    #[test]
    fn navigation_refuses_app_launching_schemes() {
        for ok in ["file:///a.html", "https://example.com/", "about:blank"] {
            assert!(preview_allows(ok), "{ok}");
        }
        for no in ["mailto:a@b.c", "omni://run", "javascript:1", "relative"] {
            assert!(!preview_allows(no), "{no}");
        }
    }
}
