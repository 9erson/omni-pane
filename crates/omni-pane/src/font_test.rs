//! Windowed tests for the Font viewer (#636): tab capabilities, registry-built
//! menu parity and built-in web-font export.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::convert::FormatId;
use omni_core::fonts::{self, FontContainer, fixtures::minimal_ttf};
use omni_core::tools::ToolCapabilities;
use omni_core::{Store, ViewerKind};

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::font::FontView;
use crate::tab_capabilities::TabCapabilities as _;
use crate::tab_view::TabView;
use crate::viewer_commands::{FontCommand, ViewerCommand};
use crate::viewer_shell::ViewerMenuEntry;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn harness(cx: &mut TestAppContext, name: &str, bytes: &[u8]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        dir,
    }
}

impl Harness {
    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn view(&self, cx: &mut TestAppContext) -> Entity<FontView> {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            match ws.views.get(&ws.state.current()) {
                Some(TabView::Font(view)) => view.clone(),
                _ => panic!("the tab did not open in the Font viewer"),
            }
        })
    }

    fn palette(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .into_iter()
                    .map(|(label, _)| label)
                    .collect()
            })
            .unwrap()
    }
}

fn labels(rows: &[ViewerMenuEntry]) -> Vec<String> {
    rows.iter()
        .filter_map(|entry| match entry {
            ViewerMenuEntry::Row(row) => Some(row.label.clone()),
            ViewerMenuEntry::Separator => None,
        })
        .collect()
}

#[gpui::test]
fn every_font_container_opens_in_the_font_viewer(cx: &mut TestAppContext) {
    let ttf = minimal_ttf("Omni Test");
    let woff2 = fonts::convert(&ttf, FormatId::Woff2).unwrap();
    let h = harness(cx, "face.woff2", &woff2);
    let view = h.view(cx);
    cx.update(|cx| {
        let (info, _, _, drawn) = view.read(cx).state_for_test();
        let info = info.unwrap();
        assert_eq!(info.family, "Omni Test");
        assert!(drawn);
        assert_eq!(view.summary(None, cx), view.summary(None, cx));
        assert!(view.edits().is_none());
        assert!(view.viewer().is_some());
        assert!(view.focus_target(cx).is_some());
        let rows = view.inspector_metadata(cx);
        for label in ["Family", "Style", "Weight", "Version", "License", "Glyphs"] {
            assert!(rows.iter().any(|(l, _)| l == label), "{label}");
        }
    });
    for name in ["a.ttf", "a.otf", "a.woff", "a.ttc"] {
        assert_eq!(
            omni_core::viewer::detect_kind(&h.dir.path().join(name)),
            Some(ViewerKind::Font),
            "{name}"
        );
    }
}

#[gpui::test]
fn menu_rows_are_palette_rows(cx: &mut TestAppContext) {
    let h = harness(cx, "face.ttf", &minimal_ttf("Omni"));
    let view = h.view(cx);
    let menu = cx.update(|cx| labels(&view.read(cx).menu_for_test()));
    // One face and one character page: no stepping verbs.
    for label in ["Reset Preview Text", "Export Font As…", "Subset Font…"] {
        assert!(menu.iter().any(|l| l == label), "{label} in {menu:?}");
    }
    assert!(
        !menu
            .iter()
            .any(|l| l.contains("Page") || l.contains("Face"))
    );
    let palette = h.palette(cx);
    for label in ["Reset Preview Text", "Export Font As…", "Subset Font…"] {
        assert!(palette.iter().any(|l| l == label), "{label}");
    }
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Font(FontCommand::NextCharacters)),
    );
    cx.update(|cx| assert_eq!(view.read(cx).state_for_test().2, 0));
}

#[gpui::test]
fn export_writes_a_web_font_beside_the_untouched_original(cx: &mut TestAppContext) {
    let ttf = minimal_ttf("Omni");
    let h = harness(cx, "face.ttf", &ttf);
    h.run(cx, Command::ExportFont);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                assert!(matches!(ws.overlay(), Some(Overlay::Convert(_))));
                ws.convert_select_target(FormatId::Woff, window, cx);
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let folder: PathBuf = h.dir.path().into();
    let woff = std::fs::read(folder.join("face.woff")).unwrap();
    assert_eq!(fonts::container(&woff), Some(FontContainer::Woff));
    assert_eq!(std::fs::read(folder.join("face.ttf")).unwrap(), ttf);
}

#[gpui::test]
fn damaged_fonts_show_an_error_not_an_editor(cx: &mut TestAppContext) {
    let h = harness(cx, "broken.ttf", b"not a font at all");
    let view = h.view(cx);
    cx.update(|cx| {
        assert!(view.read(cx).state_for_test().0.is_none());
        let mut info = Default::default();
        let summary = view.summary(None, cx);
        assert!(view.footer_detail(&summary, &mut info, cx).is_some());
    });
}
