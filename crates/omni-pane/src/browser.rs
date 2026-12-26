use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use crate::text_input::SetText as _;
use crate::web_delegate::{LoadStop, PageDelegate};
use crate::webview::WebView;
use gpui::Role;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, Task, Window, div,
    prelude::*,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    Sizable,
    input::{Input, InputEvent, InputState},
};
use objc2::rc::Retained;
use omni_core::active_search::{BrowserTabNav, NavigationFailureOutcome, PageLoadOutcome};
use omni_core::downloads::Downloads;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::cell::RefCell;
use std::rc::Rc;
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

pub struct NewTab(pub String);
impl EventEmitter<NewTab> for Browser {}

/// #218: browser navigation verbs shared by the toolbar, the Browser key
/// context (⌘[ ⌘] ⌘R ⌘L) and the palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum BrowserCommand {
    Back,
    Forward,
    Reload,
    FocusAddressBar,
    Print,
}

enum Message {
    Url(String, bool),
    Title(String),
    NewTab(String),
    DownloadStarted(String),
    Downloaded(String),
    DownloadFailed(String),
    /// A load ended without a page.
    Stopped(LoadStop),
}

pub struct Browser {
    address: Entity<InputState>,
    web: Option<Entity<WebView>>,
    _context: WebContext,
    _events: Task<()>,
    _delegate: Option<Retained<PageDelegate>>,
    nav: BrowserTabNav,
    title: String,
    loading: bool,
    error: Option<String>,
    download: Option<String>,
}

fn safe_download_name(value: &str) -> String {
    let name = value.rsplit(['/', '\\']).next().unwrap_or("");
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != ':')
        .collect();
    let name = name.trim().trim_matches('.');
    if name.is_empty() {
        "download".into()
    } else {
        name.into()
    }
}

fn remote_url(value: &str) -> bool {
    url::Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

/// Web pages and local files. WebKit itself keeps a remote page from
/// navigating to a local one.
fn allowed_url(value: &str) -> bool {
    remote_url(value) || url::Url::parse(value).is_ok_and(|url| url.scheme() == "file")
}

impl Browser {
    pub fn new(url: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search Google or enter a URL"));
        cx.subscribe_in(&address, window, |this, input, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let value = input.read(cx).value().to_string();
                this.submit_address(&value, window, cx);
            }
        })
        .detach();
        let (tx, rx) = smol::channel::unbounded();
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    match event {
                        Message::Url(url, loading) => {
                            this.loading = loading;
                            if loading {
                                this.title.clear();
                            }
                            let display = match this.nav.page_loaded(url.clone()) {
                                PageLoadOutcome::PreservedSearch => this.nav.display_url(),
                                PageLoadOutcome::Synced => url.clone(),
                            };
                            this.address
                                .update(cx, |input, cx| input.set_text(display, window, cx));
                        }
                        Message::Title(title) => this.title = title,
                        Message::NewTab(url) => cx.emit(NewTab(url)),
                        Message::DownloadStarted(name) => {
                            // A retry replaces the last attempt's failure.
                            this.error = None;
                            this.download = Some(format!("Downloading {name}…"));
                        }
                        Message::Downloaded(name) => {
                            this.download = Some(format!("Downloaded {name}"));
                        }
                        Message::DownloadFailed(reason) => this.download_failed(reason),
                        Message::Stopped(LoadStop::Failed) => {
                            this.resolve_navigation_failure(window, cx)
                        }
                        Message::Stopped(LoadStop::NoPage) => this.no_page(window, cx),
                    }
                    cx.notify();
                });
            }
        });
        let profile = std::env::var_os("HOME")
            .filter(|_| !cfg!(test))
            .map(|home| {
                std::path::PathBuf::from(home).join("Library/Application Support/Omni Pane/WebView")
            });
        if let Some(path) = &profile {
            let _ = std::fs::create_dir_all(path);
        }
        let mut context = WebContext::new(profile);
        let nav = tx.clone();
        let title_tx = tx.clone();
        let tab_tx = tx.clone();
        let download_tx = tx.clone();
        let completed_tx = tx.clone();
        let downloads = Rc::new(RefCell::new(Downloads::default()));
        let running = downloads.clone();
        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_navigation_handler(move |url| allowed_url(&url))
            .with_download_started_handler(move |url, destination| {
                let Some(marker) = objc2::MainThreadMarker::new() else {
                    return false;
                };
                let panel = objc2_app_kit::NSSavePanel::savePanel(marker);
                let name = safe_download_name(&destination.to_string_lossy());
                panel.setNameFieldStringValue(&objc2_foundation::NSString::from_str(&name));
                if panel.runModal() != objc2_app_kit::NSModalResponseOK {
                    return false;
                }
                let Some(path) = panel.URL().and_then(|url| url.path()) else {
                    return false;
                };
                let path = std::path::PathBuf::from(path.to_string());
                let name = crate::name(&path);
                // Bound first: the borrow must end before the match.
                let started = running.borrow_mut().start(&url, &path);
                match started {
                    Ok(target) => {
                        *destination = target;
                        let _ = download_tx.try_send(Message::DownloadStarted(name));
                        true
                    }
                    Err(error) => {
                        let reason = format!("Couldn't download {name}: {error}.");
                        let _ = download_tx.try_send(Message::DownloadFailed(reason));
                        false
                    }
                }
            })
            .with_download_completed_handler(move |url, _, success| {
                let finished = downloads.borrow_mut().finish(&url, success);
                for download in finished {
                    let name = crate::name(&download.destination);
                    let _ = completed_tx.try_send(match download.result {
                        Ok(()) => Message::Downloaded(name),
                        Err(reason) => {
                            Message::DownloadFailed(format!("Couldn't download {name}: {reason}."))
                        }
                    });
                }
            })
            .with_on_page_load_handler(move |event, url| {
                let _ = nav.try_send(Message::Url(
                    url,
                    matches!(event, wry::PageLoadEvent::Started),
                ));
            })
            .with_document_title_changed_handler(move |title| {
                let _ = title_tx.try_send(Message::Title(title));
            })
            .with_new_window_req_handler(move |url, _| {
                if remote_url(&url) {
                    let _ = tab_tx.try_send(Message::NewTab(url));
                }
                NewWindowResponse::Deny
            });
        // A GPUI test window has no native handle to host a page.
        let built = if cfg!(test) {
            Err("no native web view in tests".into())
        } else {
            builder
                .build_as_child(window)
                .map_err(|err| err.to_string())
        };
        let delegate = built.as_ref().ok().and_then(|web| {
            PageDelegate::install(web, move |stop| {
                let _ = tx.try_send(Message::Stopped(stop));
            })
        });
        let (web, error) = match built {
            Ok(web) => (Some(cx.new(|cx| WebView::new(web, window, cx))), None),
            Err(err) => (None, Some(err)),
        };
        let mut this = Self {
            address,
            web,
            _context: context,
            _events: events,
            _delegate: delegate,
            nav: BrowserTabNav::new(),
            title: String::new(),
            loading: false,
            error,
            download: None,
        };
        if !url.is_empty() {
            this.nav.navigate(url.clone());
            let target = url.clone();
            this.navigate(&target, Some(url), window, cx);
        } else {
            this.address.read(cx).focus_handle(cx).focus(window, cx);
        }
        this
    }
    /// Say so at once, in place of the progress line.
    fn download_failed(&mut self, reason: String) {
        omni_core::observability::warn("omni_pane::browser", "download_failed", &reason, None);
        self.download = None;
        self.error = Some(reason);
    }

    fn submit_address(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        match omni_core::address_bar::classify_address_bar_input(value) {
            omni_core::address_bar::AddressBarInput::Noop => {}
            omni_core::address_bar::AddressBarInput::Reject => {
                self.error = Some(omni_core::address_bar::REJECTED_ADDRESS_ERROR.into());
                cx.notify();
            }
            omni_core::address_bar::AddressBarInput::Navigate(url) => {
                let target = url.clone();
                self.nav.submit_navigate(value, target.clone());
                let missing = url::Url::parse(&url)
                    .ok()
                    .and_then(|u| u.to_file_path().ok())
                    .is_some_and(|path| !path.exists());
                if missing {
                    self.resolve_navigation_failure(window, cx);
                } else {
                    self.navigate(&target, Some(url), window, cx);
                }
            }
            omni_core::address_bar::AddressBarInput::Search(url) => {
                self.nav.begin_search(value, url.clone());
                self.navigate(url.as_str(), Some(self.nav.display_url()), window, cx);
            }
        }
    }
    /// A download, or a refused address, leaves the tab on its page.
    fn no_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nav.no_page();
        let shown = self.nav.display_url();
        self.address
            .update(cx, |input, cx| input.set_text(shown, window, cx));
    }

    /// #221: resolve a reported WebKit navigation failure through the
    /// omni-core state machine: fall back once to a Google search of the
    /// original typed string.
    fn resolve_navigation_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let outcome = self.nav.navigation_failed();
        if let NavigationFailureOutcome::LocalFailure { query } = &outcome {
            self.error = Some(format!("Couldn't open \u{201c}{query}\u{201d}."));
            let typed = query.clone();
            self.address
                .update(cx, |input, cx| input.set_text(typed, window, cx));
        }
        if let NavigationFailureOutcome::FallbackSearch { query, url } = outcome {
            self.error = Some(format!(
                "Couldn't reach the address. Searching Google for \u{201c}{query}\u{201d}\u{2026}"
            ));
            self.address
                .update(cx, |input, cx| input.set_text(query, window, cx));
            let target = url.clone();
            if let Some(web) = &self.web {
                let _ = web.read(cx).raw().load_url(&target);
            }
        }
        cx.notify();
    }

    fn navigate(
        &mut self,
        value: &str,
        display: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !allowed_url(value) {
            self.error = Some(omni_core::address_bar::REJECTED_ADDRESS_ERROR.into());
            cx.notify();
            return;
        }
        let url = value.to_string();
        if let Some(web) = &self.web {
            if let Err(err) = web.read(cx).raw().load_url(&url) {
                self.error = Some(err.to_string());
            } else {
                self.error = None;
                if let Some(display) = display {
                    self.address
                        .update(cx, |input, cx| input.set_text(display, window, cx));
                }
            }
        }
        cx.notify();
    }
    pub fn title(&self) -> String {
        if self.title.is_empty() {
            if self.nav.persisted_url().is_empty() {
                "Browser".into()
            } else {
                self.nav.persisted_url().clone()
            }
        } else {
            self.title.clone()
        }
    }
    pub fn metadata(&self) -> Vec<(String, String)> {
        let url = self.nav.persisted_url();
        let mut rows = vec![("URL".into(), url.clone())];
        if !self.title.is_empty() {
            rows.push(("Page title".into(), self.title.clone()));
        }
        if let Ok(parsed) = url::Url::parse(&url)
            && matches!(parsed.scheme(), "http" | "https")
        {
            rows.push(("Origin".into(), parsed.origin().ascii_serialization()));
        }
        rows.push((
            "Load state".into(),
            if self.web.is_none() {
                "Unavailable"
            } else if self.loading {
                "Loading"
            } else if url.is_empty() {
                "Idle"
            } else {
                "Finished"
            }
            .into(),
        ));
        rows
    }
    /// The native view showing this tab's page, for Export as PDF (#595).
    pub(crate) fn native_page(&self, cx: &App) -> Option<Retained<objc2_web_kit::WKWebView>> {
        use wry::WebViewExtMacOS as _;
        if self.nav.persisted_url().is_empty() {
            return None;
        }
        let page = self.web.as_ref()?.read(cx).raw().webview();
        Some(Retained::into_super(page))
    }
    pub fn url(&self) -> String {
        self.nav.persisted_url()
    }
    /// #218: single dispatch seam for the unified browser verbs. The
    /// navigation verbs drive the WebView's session history; the address-bar
    /// verb focuses the input and selects its full URL for overtyping.
    pub(crate) fn run_command(
        &mut self,
        cmd: BrowserCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            BrowserCommand::Print => {
                if let Some(web) = &self.web
                    && let Err(e) = web.read(cx).raw().print()
                {
                    self.error = Some(format!("Print failed — {e}"));
                }
            }
            BrowserCommand::Back => self.run_script("history.back()", cx),
            BrowserCommand::Forward => self.run_script("history.forward()", cx),
            BrowserCommand::Reload => self.run_script("location.reload()", cx),
            BrowserCommand::FocusAddressBar => {
                self.address.update(cx, |input, cx| input.focus(window, cx));
                // Select the whole URL so typing replaces it, browser-style.
                // An action runs after this update. A replayed keystroke runs
                // inside it and redraws the workspace that is being updated.
                window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
            }
        }
        cx.notify();
    }

    fn run_script(&mut self, script: &str, cx: &mut Context<Self>) {
        if let Some(web) = &self.web {
            let _ = web.read(cx).raw().evaluate_script(script);
        }
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if let Some(web) = &self.web {
            web.update(cx, |web, _| if visible { web.show() } else { web.hide() });
        }
    }
}
impl TabCapabilities for gpui::Entity<Browser> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        use crate::commands::Command;
        // An empty browser tab has no page.
        !matches!(command, Command::ExportWebPdf(_) | Command::CapturePage)
            || self.read(cx).native_page(cx).is_some()
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        TabSummary::Browser {
            url: self.read(cx).url(),
        }
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        info: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        if let Ok(url) = url::Url::parse(&info.left)
            && let Some(host) = url.host_str()
        {
            info.left = host.to_owned();
        }
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(omni_core::Resource::Browser(self.read(cx).url()))
    }

    fn live_title(&self, cx: &gpui::App) -> Option<String> {
        Some(self.read(cx).title())
    }

    fn set_path(&self, _: std::path::PathBuf, _: &mut gpui::Window, _: &mut gpui::App) {}

    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for Browser {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.address.read(cx).focus_handle(cx)
    }
}
impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            // #218: Browser key context (⌘[ ⌘] ⌘R ⌘L). It sits on the focus
            // path only while a browser tab is the active view, so the
            // bindings can never shadow editors, directory tabs or other
            // viewers.
            .key_context(crate::command_registry::KEY_CTX_BROWSER)
            .id("browser")
            .role(Role::Group)
            .aria_label(match self.nav.persisted_url().as_str() {
                "" => "Browser".to_owned(),
                location => format!("{location}, browser"),
            })
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        // #302: browser toolbar tooltips through the shared
                        // #299 formatter (no bound shortcuts, bare labels).
                        crate::ui::labeled_button("back", gpui_component::Size::Small)
                            .label("←")
                            .accessibility_label("Back")
                            .tooltip(crate::tooltip::format_tooltip("Back", None))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.run_command(BrowserCommand::Back, w, cx);
                            })),
                    )
                    .child(
                        crate::ui::labeled_button("forward", gpui_component::Size::Small)
                            .label("→")
                            .accessibility_label("Forward")
                            .tooltip(crate::tooltip::format_tooltip("Forward", None))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.run_command(BrowserCommand::Forward, w, cx);
                            })),
                    )
                    .child(
                        crate::ui::labeled_button("reload", gpui_component::Size::Small)
                            .label("↻")
                            .accessibility_label("Reload")
                            .tooltip(crate::tooltip::format_tooltip("Reload", None))
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.run_command(BrowserCommand::Reload, w, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.address).aria_label("Address").small()),
                    ),
            )
            .when_some(self.download.clone(), |el, status| {
                el.child(div().child(LiveRegion::new("browser-download", status)))
            })
            .when_some(self.error.clone(), |el, err| {
                el.child(div().child(LiveRegion::new("browser-error", err).assertive()))
            })
            .when_some(self.web.clone(), |el, web| {
                el.child(div().flex_1().min_h_0().child(web))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, Preferences, Workspace, commands::Command, tab_view::TabView};
    use gpui::{EntityInputHandler as _, TestAppContext, VisualTestContext};

    const URL: &str = "https://example.com/a";

    /// A window showing one Browser tab whose address bar holds `URL`.
    fn browser_tab(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, Entity<Browser>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            let db = omni_core::Store::open(std::path::Path::new(":memory:")).unwrap();
            cx.set_global(Database(db));
            crate::commands::install(cx);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let slot_for_window = slot.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx
                .new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
            *slot_for_window.borrow_mut() = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        let workspace = slot.borrow().clone().expect("workspace captured");
        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add(omni_core::Resource::Browser(URL.into()), false, window, cx)
            })
        });
        cx.run_until_parked();
        let browser = cx.read(|cx| {
            let ws = workspace.read(cx);
            match ws.views.get(&ws.state.current()) {
                Some(TabView::Browser(browser)) => browser.clone(),
                _ => panic!("the new tab is a browser"),
            }
        });
        cx.update(|window, cx| {
            let address = browser.read(cx).address.clone();
            address.update(cx, |input, cx| input.set_text(URL, window, cx));
        });
        cx.run_until_parked();
        (workspace, browser, cx)
    }

    #[track_caller]
    fn assert_address_selected(browser: &Entity<Browser>, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let address = browser.read(cx).address.clone();
            assert!(address.read(cx).focus_handle(cx).is_focused(window));
            let selected = address.update(cx, |input, cx| {
                input.selected_text_range(true, window, cx).unwrap().range
            });
            assert_eq!(selected, 0..URL.len());
        });
    }

    #[gpui::test]
    fn cmd_l_in_the_address_bar_selects_the_url(cx: &mut TestAppContext) {
        let (_, browser, cx) = browser_tab(cx);
        cx.update(|window, cx| browser.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();

        cx.simulate_keystrokes("cmd-l");

        assert_address_selected(&browser, cx);
    }

    #[gpui::test]
    fn focus_address_bar_from_elsewhere_selects_the_url(cx: &mut TestAppContext) {
        let (workspace, browser, cx) = browser_tab(cx);
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();

        cx.update(|window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(
                    Command::BrowserNav(BrowserCommand::FocusAddressBar),
                    window,
                    cx,
                )
            })
        });

        assert_address_selected(&browser, cx);
    }

    /// Text nobody shows is `None`; a live region says it as it appears.
    fn announced(cx: &mut VisualTestContext, text: &str) -> bool {
        use crate::accessibility_tree::AccessibilityTree;
        cx.run_until_parked();
        let tree = AccessibilityTree::connect(cx.window_handle(), cx);
        (tree.all(Role::Status).iter())
            .any(|status| status.name().is_some_and(|name| name.contains(text)))
    }

    #[gpui::test]
    fn an_address_that_cannot_be_opened_is_announced(cx: &mut TestAppContext) {
        let (_, browser, cx) = browser_tab(cx);
        assert!(!announced(cx, "Couldn't open"));
        for (address, said) in [
            ("/no/such/file.html", "Couldn't open"),
            (
                "javascript:alert(1)",
                omni_core::address_bar::REJECTED_ADDRESS_ERROR,
            ),
        ] {
            cx.update(|window, cx| {
                browser.update(cx, |browser, cx| {
                    browser.submit_address(address, window, cx)
                })
            });
            assert!(announced(cx, said), "{address}");
        }
    }

    #[gpui::test]
    fn an_unreachable_page_is_announced_with_its_fallback(cx: &mut TestAppContext) {
        let (_, browser, cx) = browser_tab(cx);
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.submit_address("nowhere.invalid", window, cx);
                browser.resolve_navigation_failure(window, cx);
            })
        });
        assert!(announced(cx, "Couldn't reach the address."));
    }

    #[gpui::test]
    fn a_download_address_is_not_searched_for(cx: &mut TestAppContext) {
        let (_, browser, cx) = browser_tab(cx);
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| {
                browser.nav.page_loaded(URL.into());
                browser.submit_address("https://example.com/a.bin", window, cx);
                browser.no_page(window, cx);
                browser.resolve_navigation_failure(window, cx);
                let said = browser.error.clone().unwrap_or_default();
                assert!(!said.contains("Searching"), "{said}");
                assert_eq!(browser.address.read(cx).value(), URL);
            })
        });
    }

    #[gpui::test]
    fn a_failed_download_is_announced(cx: &mut TestAppContext) {
        let (_, browser, cx) = browser_tab(cx);
        browser.update(cx, |browser, cx| {
            browser.download = Some("Downloading a.pdf…".into());
            browser.download_failed("Couldn't download a.pdf: no space left.".into());
            assert_eq!(browser.download, None);
            cx.notify();
        });
        assert!(announced(cx, "Couldn't download a.pdf"));
    }

    #[test]
    fn sanitizes_download_names() {
        assert_eq!(safe_download_name("../../file.txt"), "file.txt");
        assert_eq!(safe_download_name(".."), "download");
        assert_eq!(safe_download_name("a\\b\n.txt"), "b.txt");
    }

    #[test]
    fn navigation_accepts_web_and_file_urls() {
        assert!(allowed_url("https://example.com/"));
        assert!(allowed_url("http://localhost:3000/"));
        assert!(allowed_url("file:///etc/hosts"));
        assert!(!remote_url("file:///etc/hosts"), "pages cannot open files");
        assert!(!allowed_url("javascript:alert(1)"));
        assert!(!allowed_url("example.com"));
    }
}
