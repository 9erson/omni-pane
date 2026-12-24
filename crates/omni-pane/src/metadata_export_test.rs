//! Windowed tests for metadata export (#644): where each verb is offered and
//! that palette, File > Export, Explorer and viewer menus agree.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::explorer_menu::{
    ExplorerMenuAction, ExplorerMenuFlags, ExplorerSurface, ExplorerTarget, build_explorer_menu,
};

use crate::commands::{Command, RunExplicit};
use crate::{Database, Preferences, Workspace};

const JSON: &str = "Export Metadata as JSON…";

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn harness(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    image::RgbaImage::from_pixel(6, 4, image::Rgba([1, 2, 3, 255]))
        .save(root.join("a.png"))
        .unwrap();
    std::fs::write(root.join("b.txt"), "text").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let roots = vec![root.clone()];
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), roots, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        _dir: dir,
        root,
    }
}

impl Harness {
    fn open(&self, cx: &mut TestAppContext, name: &str) {
        let path = self.root.join(name);
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.open_path(path, false, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn export_labels(&self, cx: &mut TestAppContext) -> Vec<&'static str> {
        self.window
            .update(cx, |_, window, cx| {
                let rows = self.workspace.read(cx).export_rows(window, cx);
                rows.into_iter().map(|(label, _)| label).collect()
            })
            .unwrap()
    }

    /// Dispatch as an Explorer menu does, answering the save panel.
    fn export(&self, cx: &mut TestAppContext, command: Command, names: &[&str], to: &str) {
        let targets = names.iter().map(|n| self.root.join(n)).collect();
        let mut vtc = gpui::VisualTestContext::from_window(self.window.into(), cx);
        vtc.dispatch_action(RunExplicit { command, targets });
        cx.run_until_parked();
        let wanted = self.root.join(to);
        cx.simulate_new_path_selection(move |_| Some(wanted));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn single_file_export_is_offered_for_file_tabs_and_writes_the_report(cx: &mut TestAppContext) {
    let h = harness(cx);
    for name in ["a.png", "b.txt"] {
        h.open(cx, name);
        let labels = h.export_labels(cx);
        assert!(labels.contains(&JSON), "{name} {labels:?}");
        assert!(!labels.iter().any(|l| l.contains("Selection Metadata")));
    }
    let before = std::fs::read(h.root.join("a.png")).unwrap();
    h.export(cx, Command::ExportMetadata, &["a.png"], "report.json");
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.root.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["technical"]["width"], "6");
    assert_eq!(std::fs::read(h.root.join("a.png")).unwrap(), before);
}

#[gpui::test]
fn a_selection_writes_a_manifest(cx: &mut TestAppContext) {
    let h = harness(cx);
    let command = Command::ExportSelectionMetadata(false);
    h.export(cx, command, &["a.png", "b.txt"], "all.csv");
    let csv = std::fs::read_to_string(h.root.join("all.csv")).unwrap();
    assert_eq!(csv.lines().count(), 3, "{csv}");
    assert!(csv.starts_with("Name,"));
}

#[test]
fn explorer_and_viewer_menus_use_the_palette_labels() {
    let labels = |count: usize, folder: bool| {
        let target = ExplorerTarget {
            folder,
            workspace_root: false,
            filesystem_root: false,
            fixed_location: false,
            exists: true,
            parent_writable: true,
            pinned: false,
            selection_count: count,
        };
        let descriptor = build_explorer_menu(
            ExplorerSurface::Sidebar,
            &target,
            ExplorerMenuFlags::default(),
            false,
            &[],
            &mut |_: ExplorerMenuAction, _| None,
        );
        format!("{descriptor:?}")
    };
    let single = labels(1, false);
    assert!(single.contains(JSON) && !single.contains("Selection Metadata"));
    assert!(!labels(1, true).contains("Metadata"));
    let several = labels(2, false);
    assert!(!several.contains(JSON));
    for command in [
        Command::ExportMetadata,
        Command::ExportSelectionMetadata(false),
        Command::ExportSelectionMetadata(true),
    ] {
        assert!(crate::command_registry::is_export(&command));
        let (label, _) = crate::command_registry::export_rows(|c| *c == command)[0];
        let menu = if command == Command::ExportMetadata {
            &single
        } else {
            &several
        };
        assert!(menu.contains(label), "{label}");
    }
    let viewer = crate::viewer_shell::ViewerMenuBuilder::registry(|_| false).build();
    assert!(format!("{viewer:?}").contains(JSON));
}
