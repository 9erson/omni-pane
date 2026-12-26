//! Settings > Local Engines (#619): a read-only view of the optional
//! command-line engines [`omni_core::tools`] finds on this Mac.

use crate::surface_a11y::OnPress as _;
#[cfg(test)]
use crate::text_input::SetText as _;
use gpui::{App, Context, FontWeight, Global, div, prelude::*, px};
use gpui_component::ActiveTheme;
use omni_core::tools::{Detection, ToolCapabilities, ToolId, ToolRegistry};

use crate::Workspace;

/// App-wide result of the last scan. Runtime-only.
pub(crate) struct LocalEngines {
    registry: &'static ToolRegistry,
    found: Option<ToolCapabilities>,
    scanning: bool,
}
impl Global for LocalEngines {}

impl Default for LocalEngines {
    fn default() -> Self {
        Self::new(system_registry())
    }
}

#[cfg(not(test))]
fn system_registry() -> &'static ToolRegistry {
    omni_core::tools::registry()
}

/// Tests that merely open Settings must not run whatever is installed.
#[cfg(test)]
fn system_registry() -> &'static ToolRegistry {
    struct Nothing;
    impl omni_core::tools::ToolProbe for Nothing {
        fn locate(&self, _: &str) -> Option<std::path::PathBuf> {
            None
        }
        fn query(&self, _: ToolId, _: &std::path::Path, _: &[&str]) -> Option<String> {
            None
        }
    }
    Box::leak(Box::new(ToolRegistry::new(Nothing)))
}

impl LocalEngines {
    pub(crate) fn new(registry: &'static ToolRegistry) -> Self {
        Self {
            registry,
            found: None,
            scanning: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_capabilities(found: ToolCapabilities) -> Self {
        Self {
            registry: system_registry(),
            found: Some(found),
            scanning: false,
        }
    }
}

/// Last scanned capabilities, or empty while a scan has not yet completed.
pub(crate) fn capabilities(cx: &App) -> ToolCapabilities {
    cx.try_global::<LocalEngines>()
        .and_then(|engines| engines.found.clone())
        .unwrap_or_default()
}

pub(crate) fn has_scanned(cx: &App) -> bool {
    cx.try_global::<LocalEngines>()
        .is_some_and(|engines| engines.found.is_some())
}

pub(crate) fn current_registry(cx: &App) -> &'static ToolRegistry {
    cx.try_global::<LocalEngines>()
        .map(|engines| engines.registry)
        .unwrap_or_else(system_registry)
}

/// Scan once, the first time Settings needs the answer.
pub(crate) fn scan_if_needed(cx: &mut App) {
    if cx.default_global::<LocalEngines>().found.is_none() {
        rescan(cx);
    }
}

/// Persist a finished scan result into [`LocalEngines`] and refresh windows.
pub(crate) fn store_scan(found: ToolCapabilities, cx: &mut App) {
    let engines = cx.default_global::<LocalEngines>();
    engines.found = Some(found);
    engines.scanning = false;
    cx.refresh_windows();
}

/// Detect every engine again in the background. The previous results stay
/// visible until the new ones arrive.
pub(crate) fn rescan(cx: &mut App) {
    let engines = cx.default_global::<LocalEngines>();
    if std::mem::replace(&mut engines.scanning, true) {
        return;
    }
    let registry = engines.registry;
    let scan = cx
        .background_executor()
        .spawn(async move { registry.rescan() });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        let found = scan.await;
        let _ = cx.update(|cx| store_scan(found, cx));
    })
    .detach();
}

/// Whether the engine is usable, and its status text.
pub(crate) fn status(detection: &Detection) -> (bool, String) {
    match detection {
        Detection::Missing => (false, "Not installed".into()),
        Detection::Broken(path) => (
            false,
            format!("Found but does not run · {}", path.display()),
        ),
        Detection::Ready(tool) => {
            let mut text = tool.version.clone().unwrap_or_else(|| "Installed".into());
            let highlights = tool.highlights();
            if !highlights.is_empty() {
                text.push_str(" · ");
                text.push_str(&highlights.join(", "));
            }
            (true, text)
        }
    }
}

fn matches(id: ToolId, query: &str) -> bool {
    "local engines re-scan tools".contains(query)
        || [id.name(), id.binary(), id.unlocks()]
            .iter()
            .any(|text| text.to_lowercase().contains(query))
}

pub(crate) fn render_section(query: &str, cx: &mut Context<Workspace>) -> Option<gpui::AnyElement> {
    let rows: Vec<ToolId> = ToolId::ALL
        .into_iter()
        .filter(|id| matches(*id, query))
        .collect();
    if rows.is_empty() {
        return None;
    }
    let engines = cx.try_global::<LocalEngines>();
    let scanning = engines.is_none_or(|engines| engines.scanning);
    let found = engines.and_then(|engines| engines.found.clone());
    let muted = cx.theme().muted_foreground;
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .child(
            crate::settings_panel::heading("settings-engines", "Local Engines")
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            div()
                .id("settings-engines-rescan")
                .debug_selector(|| "settings-engines-rescan".into())
                .role(gpui::Role::Button)
                .aria_label(if scanning { "Scanning…" } else { "Re-scan" })
                .px(px(10.))
                .py(px(4.))
                .rounded(px(5.))
                .text_xs()
                .bg(cx.theme().secondary)
                .when(!scanning, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(cx.theme().muted))
                        .on_press(cx.listener(|_, _, _, cx| rescan(cx)))
                })
                .child(if scanning { "Scanning…" } else { "Re-scan" }),
        );
    let rows = rows.into_iter().map(|id| {
        let (ready, text) = match &found {
            Some(found) => status(found.detection(id)),
            None => (false, "Checking…".into()),
        };
        div()
            .id(id.name())
            .role(gpui::Role::Label)
            .aria_value(format!("{}, {text}. {}", id.name(), id.unlocks()))
            .flex()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_shrink_0()
                    .child(id.name())
                    .child(div().text_xs().text_color(muted).child(id.unlocks())),
            )
            .child(
                div()
                    .min_w_0()
                    .text_xs()
                    .text_right()
                    .when(!ready, |el| el.text_color(muted))
                    .child(text),
            )
    });
    Some(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(header)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Optional tools already on this Mac. Nothing is downloaded."),
            )
            .children(rows)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Command;
    use crate::{Database, Preferences};
    use gpui::{TestAppContext, VisualTestContext};
    use omni_core::Store;
    use omni_core::tools::{Encoders, Tool, ToolProbe};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn status_text_tells_ready_broken_and_missing_apart() {
        let tool = Tool {
            version: Some("9.1".into()),
            video_encoders: Encoders::from_names(["libx264", "h264_videotoolbox"]),
            ..Tool::default()
        };
        assert_eq!(
            status(&Detection::Ready(tool)),
            (true, "9.1 · H.264, VideoToolbox".into())
        );
        assert_eq!(
            status(&Detection::Ready(Tool::default())),
            (true, "Installed".into())
        );
        assert_eq!(status(&Detection::Missing), (false, "Not installed".into()));
        let (ready, text) = status(&Detection::Broken("/usr/local/bin/soffice".into()));
        assert!(!ready && text.contains("does not run"), "{text}");
    }

    #[test]
    fn settings_search_finds_engines_by_name_binary_and_format() {
        let hits = |query: &str| {
            let rows = ToolId::ALL.into_iter();
            rows.filter(|id| matches(*id, query)).count()
        };
        assert_eq!(hits(""), ToolId::ALL.len());
        assert_eq!(hits("engines"), ToolId::ALL.len());
        assert_eq!(hits("ghostscript"), 1);
        assert_eq!(hits("soffice"), 1);
        assert_eq!(hits("ebooks"), 1);
        assert_eq!(hits("font size"), 0);
    }

    /// Pandoc, once `installed` is set.
    struct Installable(Arc<AtomicBool>);
    impl ToolProbe for Installable {
        fn locate(&self, binary: &str) -> Option<PathBuf> {
            (binary == "pandoc" && self.0.load(Ordering::Relaxed)).then(|| "/x/pandoc".into())
        }
        fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
            Some("pandoc 3.12.1".into())
        }
    }

    #[gpui::test]
    fn settings_scans_once_and_rescan_sees_a_new_engine(cx: &mut TestAppContext) {
        let installed = Arc::new(AtomicBool::new(false));
        let registry: &'static ToolRegistry =
            Box::leak(Box::new(ToolRegistry::new(Installable(installed.clone()))));
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
            cx.set_global(LocalEngines::new(registry));
            crate::commands::install(cx);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<gpui::Entity<Workspace>>>> =
            Default::default();
        let captured = slot.clone();
        let window = cx.add_window(|window, cx| {
            let session = omni_core::Session::default();
            let workspace = cx.new(|cx| Workspace::new(1, session, vec![], window, cx));
            *captured.borrow_mut() = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        let workspace = slot.borrow().clone().unwrap();
        let pandoc = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let found = &cx.global::<LocalEngines>().found;
                found.as_ref().map(|found| found.has(ToolId::Pandoc))
            })
        };
        assert_eq!(pandoc(cx), None, "nothing is probed before Settings opens");

        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.run(Command::Settings, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(pandoc(cx), Some(false));

        installed.store(true, Ordering::Relaxed);
        cx.update(scan_if_needed);
        cx.run_until_parked();
        assert_eq!(pandoc(cx), Some(false), "opening again reuses the scan");

        // Narrow the panel to this section so the button is in view.
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| {
                    let Some(crate::commands::Overlay::Settings { search, .. }) = &ws.overlay
                    else {
                        panic!("Settings is not open");
                    };
                    let search = search.clone();
                    search.update(cx, |field, cx| field.set_text("pandoc", window, cx));
                    cx.notify();
                })
            })
            .unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let button = visual.debug_bounds("settings-engines-rescan").unwrap();
        visual.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(pandoc(cx), Some(true));
        assert!(registry.tool(ToolId::Pandoc).is_some());
    }
}
