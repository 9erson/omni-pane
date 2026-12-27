//! Browser tabs where there is no web view. Nothing opens one here: the
//! commands are withheld and links go to the default browser. A tab that a
//! session still names keeps its address and says why it is empty.

use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Render, Role, Window, div, prelude::*,
};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};

pub struct NewTab(pub String);
impl EventEmitter<NewTab> for Browser {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum BrowserCommand {
    Back,
    Forward,
    Reload,
    FocusAddressBar,
    Print,
}

pub struct Browser {
    url: String,
    focus: FocusHandle,
}

impl Browser {
    pub fn new(url: String, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            url,
            focus: cx.focus_handle(),
        }
    }

    pub(crate) fn native_page(&self, _: &App) -> Option<crate::web_pdf::LivePage> {
        None
    }

    pub(crate) fn run_command(&mut self, _: BrowserCommand, _: &mut Window, _: &mut Context<Self>) {
    }

    pub fn set_visible(&mut self, _: bool, _: &mut Context<Self>) {}

    pub fn title(&self) -> String {
        if self.url.is_empty() {
            "Browser".into()
        } else {
            self.url.clone()
        }
    }
}

impl TabCapabilities for gpui::Entity<Browser> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, _: &crate::commands::Command, _: &App) -> bool {
        true
    }

    fn activity(&self, _: &App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &App) -> TabSummary {
        TabSummary::Browser {
            url: self.read(cx).url.clone(),
        }
    }

    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        vec![("URL".into(), self.read(cx).url.clone())]
    }

    fn footer_detail(&self, _: &TabSummary, _: &mut TabFooterInfo, _: &App) -> Option<String> {
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, cx: &App) -> Option<omni_core::Resource> {
        Some(omni_core::Resource::Browser(self.read(cx).url.clone()))
    }

    fn live_title(&self, cx: &App) -> Option<String> {
        Some(self.read(cx).title())
    }

    fn set_path(&self, _: std::path::PathBuf, _: &mut Window, _: &mut App) {}

    fn toolbar(&self, _: &App) -> Option<crate::toolbar::ToolbarLive> {
        None
    }

    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.read(cx).focus.clone())
    }

    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}

impl Focusable for Browser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("browser")
            .role(Role::Group)
            .aria_label("Browser")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child("Web pages are only available on macOS")
    }
}
