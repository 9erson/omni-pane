//! The rendered side of an HTML document: an embedded WebKit view with the
//! browser tab's isolation (no IPC handler, no custom protocol, so page
//! content reaches neither app commands nor the shell). Scripts and
//! subresources, remote ones included, follow WebKit's defaults.
//!
//! WebKit gives an in-memory page no access to local files on its own. A
//! `file:` load grants that access to the whole web view, so a draft first
//! loads the file on disk and then replaces it with the unsaved text, using
//! the file's URL as its base. Nothing is written to disk.

use crate::Workspace;
use gpui::{AppContext, Context, Entity, Task, Window};
use gpui_component::webview::WebView;
use omni_core::{Id, Resource};
use std::path::Path;
use url::Url;
use wry::{NewWindowResponse, WebViewBuilder};

/// What the preview should be showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HtmlLoad {
    /// The saved file, by its own URL.
    File(Url),
    /// Unsaved text rendered as if it lived at `base`. `grant` is the URL
    /// loaded first so relative assets are readable.
    Draft { html: String, base: Url, grant: Url },
}

impl HtmlLoad {
    /// `None` when the path cannot be expressed as a `file:` URL.
    pub(crate) fn new(path: &Path, dirty: bool, text: &str) -> Option<Self> {
        let base = Url::from_file_path(path).ok()?;
        let on_disk = path.is_file();
        if !dirty && on_disk {
            return Some(Self::File(base));
        }
        let grant = if on_disk {
            base.clone()
        } else {
            Url::from_directory_path(path.parent()?).ok()?
        };
        Some(Self::Draft {
            html: text.to_owned(),
            base,
            grant,
        })
    }
}

const LOOP_NOTICE: &str = "<!doctype html><meta charset=utf-8><body style=\"font:13px -apple-system\">\
This page keeps redirecting to a remote address, so the preview stopped following it.";

pub(crate) enum PageEvent {
    Started(String),
    Finished(String),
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

pub(crate) struct HtmlSurface {
    pub web: Entity<WebView>,
    /// Sequence number of the last applied [`HtmlLoad`].
    pub applied: u64,
    granted: bool,
    pending: Option<(String, Url)>,
    shown: bool,
    /// Load sequence whose remote redirect already opened a browser tab.
    redirected: Option<u64>,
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
        let web = WebViewBuilder::new()
            .with_incognito(true)
            .with_navigation_handler(|url| preview_allows(&url))
            .with_download_started_handler(|_, _| false)
            .with_on_page_load_handler(move |event, url| {
                let _ = load_tx.try_send(match event {
                    wry::PageLoadEvent::Started => PageEvent::Started(url),
                    wry::PageLoadEvent::Finished => PageEvent::Finished(url),
                });
            })
            .with_new_window_req_handler(move |url, _| {
                if is_remote(&url) {
                    let _ = tx.try_send(PageEvent::NewTab(url));
                }
                NewWindowResponse::Deny
            })
            .build_as_child(window)
            .map_err(|err| err.to_string())?;
        Ok(Self {
            web: cx.new(|cx| WebView::new(web, window, cx)),
            applied: 0,
            granted: false,
            pending: None,
            shown: true,
            redirected: None,
            _events: events,
        })
    }

    pub(crate) fn apply(&mut self, load: &HtmlLoad, seq: u64, cx: &mut Context<Workspace>) {
        self.applied = seq;
        self.pending = None;
        match load {
            HtmlLoad::File(url) => self.load_url(url.as_str(), cx),
            HtmlLoad::Draft { html, base, .. } if self.granted => self.load_string(html, base, cx),
            HtmlLoad::Draft { html, base, grant } => {
                self.pending = Some((html.clone(), base.clone()));
                self.load_url(grant.as_str(), cx);
            }
        }
    }

    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<Workspace>) {
        if self.shown != shown {
            self.shown = shown;
            self.web
                .update(cx, |web, _| if shown { web.show() } else { web.hide() });
        }
    }

    pub(crate) fn scroll_to_heading(&self, row: usize, cx: &mut Context<Workspace>) {
        let _ = self.web.read(cx).raw().evaluate_script(&format!(
            "document.querySelectorAll('h1,h2,h3,h4,h5,h6')[{row}]?.scrollIntoView()"
        ));
    }

    fn load_url(&self, url: &str, cx: &mut Context<Workspace>) {
        let _ = self.web.read(cx).raw().load_url(url);
    }

    #[cfg(target_os = "macos")]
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

    #[cfg(not(target_os = "macos"))]
    fn load_string(&self, html: &str, _: &Url, cx: &mut Context<Workspace>) {
        let _ = self.web.read(cx).raw().load_html(html);
    }
}

impl Workspace {
    fn html_event(&mut self, tab: Id, event: PageEvent, w: &mut Window, cx: &mut Context<Self>) {
        match event {
            PageEvent::NewTab(url) => self.add(Resource::Browser(url), false, w, cx),
            PageEvent::Finished(url) => {
                if let Some(surface) = self.html_surface(tab)
                    && url.starts_with("file:")
                {
                    surface.granted = true;
                    if let Some((html, base)) = surface.pending.take() {
                        surface.load_string(&html, &base, cx);
                    }
                }
            }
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
                if surface.redirected == Some(seq) {
                    let _ = surface.web.read(cx).raw().load_html(LOOP_NOTICE);
                    return;
                }
                surface.redirected = Some(seq);
                surface.apply(&load, seq, cx);
                self.add(Resource::Browser(url), false, w, cx);
            }
            PageEvent::Started(_) => {}
        }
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
                grant: url.clone(),
            })
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            HtmlLoad::new(&path, false, "gone"),
            Some(HtmlLoad::Draft {
                html: "gone".into(),
                base: url,
                grant: Url::from_directory_path(&dir).unwrap(),
            })
        );
        let _ = std::fs::remove_dir_all(dir);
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
