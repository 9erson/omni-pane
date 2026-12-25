//! Windowed tests for the Presentation viewer (#634): tab capabilities,
//! registry-built menu parity, built-in exports and the LibreOffice gate.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::{FormatId, OptionValue};
use omni_core::slides::fixtures::{odp, package, pdf_of, pptx};
use omni_core::tools::{Tool, ToolCapabilities, ToolId, ToolRegistry};

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::slides::SlidesView;
use crate::tab_capabilities::TabCapabilities as _;
use crate::tab_view::TabView;
use crate::viewer_commands::{SlidesCommand, ViewerCommand};
use crate::viewer_shell::ViewerMenuEntry;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn harness(cx: &mut TestAppContext, name: &str, bytes: &[u8], tools: ToolCapabilities) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(tools));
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

    fn view(&self, cx: &mut TestAppContext) -> Entity<SlidesView> {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            match ws.views.get(&ws.state.current()) {
                Some(TabView::Slides(view)) => view.clone(),
                _ => panic!("the tab did not open in the Presentation viewer"),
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

    fn convert_and_run(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| {
                    assert!(matches!(ws.overlay(), Some(Overlay::Convert(_))));
                    ws.convert_sheet_run(window, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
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

const ROWS: [&str; 10] = [
    "Generate Thumbnail…",
    "Create Contact Sheet…",
    "Next Slide",
    "Previous Slide",
    "Toggle Speaker Notes",
    "Export Slide Text as Markdown…",
    "Export Slide Text as Plain Text…",
    "Export Slide Media as ZIP…",
    "Export Slides as PDF…",
    "Export Slides as Images…",
];

#[gpui::test]
fn packages_open_with_slides_notes_and_full_capabilities(cx: &mut TestAppContext) {
    let h = harness(cx, "deck.odp", &odp(), ToolCapabilities::default());
    let view = h.view(cx);
    cx.update(|cx| {
        let (deck, ..) = view.read(cx).state_for_test();
        let deck = deck.unwrap();
        assert_eq!(deck.slides.len(), 2);
        assert_eq!(deck.slides[0].notes, ["Say hello"]);
        assert!(view.edits().is_none());
        assert!(view.viewer().is_some());
        assert!(view.focus_target(cx).is_some());
        let rows = view.inspector_metadata(cx);
        assert!(rows.contains(&("Slides".into(), "2".into())));
        assert!(rows.contains(&("Embedded Media".into(), "1".into())));
    });
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Slides(SlidesCommand::NextSlide)),
    );
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Slides(SlidesCommand::ToggleNotes)),
    );
    cx.update(|cx| {
        let (_, current, notes, _) = view.read(cx).state_for_test();
        assert_eq!((current, notes), (1, false));
    });
}

#[gpui::test]
fn menu_rows_are_palette_rows(cx: &mut TestAppContext) {
    let h = harness(cx, "deck.pptx", &pptx(), ToolCapabilities::default());
    let view = h.view(cx);
    let menu = cx.update(|cx| labels(&view.read(cx).menu_for_test()));
    let palette = h.palette(cx);
    for label in ROWS {
        assert!(menu.iter().any(|l| l == label), "{label} in {menu:?}");
        assert!(palette.iter().any(|l| l == label), "{label} in {palette:?}");
    }
}

#[gpui::test]
fn legacy_decks_offer_only_the_libreoffice_exports(cx: &mut TestAppContext) {
    let keynote = package(&[("Index/Document.iwa", b"x")]);
    let h = harness(cx, "talk.key", &keynote, ToolCapabilities::default());
    let view = h.view(cx);
    let menu = cx.update(|cx| labels(&view.read(cx).menu_for_test()));
    assert!(menu.iter().any(|l| l == "Export Slides as PDF…"));
    assert!(!menu.iter().any(|l| l.contains("Slide Text")));
}

#[gpui::test]
fn built_in_exports_need_no_tools(cx: &mut TestAppContext) {
    let bytes = pptx();
    let h = harness(cx, "deck.pptx", &bytes, ToolCapabilities::default());
    let folder: PathBuf = h.dir.path().into();
    std::fs::write(folder.join("deck.zip"), "mine").unwrap();
    for command in [
        Command::ExportSlidesMarkdown,
        Command::ExportSlidesText,
        Command::ExportSlidesMedia,
    ] {
        h.run(cx, command);
        h.convert_and_run(cx);
    }
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap();
    assert!(read("deck.md").contains("### Speaker notes"));
    assert!(read("deck.txt").contains("Say hello"));
    // The existing file is kept and the archive is numbered beside it.
    assert_eq!(read("deck.zip"), "mine");
    let made = std::fs::read_dir(&folder)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name != "deck.zip" && name.ends_with(".zip")
        });
    assert!(made);
    assert_eq!(std::fs::read(folder.join("deck.pptx")).unwrap(), bytes);
}

#[gpui::test]
fn libreoffice_exports_unlock_only_when_detected(cx: &mut TestAppContext) {
    let h = harness(cx, "deck.pptx", &pptx(), ToolCapabilities::default());
    h.run(cx, Command::ExportSlidesPdf);
    h.window
        .update(cx, |_, _, cx| {
            h.workspace.update(cx, |ws, _| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no convert sheet");
                };
                let pdf = sheet.targets.iter().find(|t| t.target == FormatId::Pdf);
                let reason = pdf.unwrap().availability.reason().unwrap();
                assert!(reason.contains("LibreOffice (not installed)"), "{reason}");
            })
        })
        .unwrap();

    let found = ToolCapabilities::with([(ToolId::LibreOffice, Tool::default())]);
    cx.update(|cx| cx.set_global(LocalEngines::with_capabilities(found)));
    h.run(cx, Command::ExportSlidesPdf);
    h.window
        .update(cx, |_, _, cx| {
            h.workspace.update(cx, |ws, _| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no convert sheet");
                };
                for target in [FormatId::Pdf, FormatId::Png, FormatId::Jpeg, FormatId::Odp] {
                    let option = sheet.targets.iter().find(|t| t.target == target);
                    assert!(option.unwrap().is_available(), "{target:?}");
                }
                assert_eq!(sheet.selected_target, Some(FormatId::Pdf));
            })
        })
        .unwrap();
}

/// A stand-in `soffice` that "renders" every deck as a prepared PDF.
#[cfg(unix)]
struct FakeOffice(PathBuf);

#[cfg(unix)]
impl omni_core::tools::ToolProbe for FakeOffice {
    fn locate(&self, binary: &str) -> Option<PathBuf> {
        (binary == "soffice").then(|| self.0.clone())
    }
    fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
        Some("LibreOffice 25.2".into())
    }
}

#[cfg(unix)]
#[gpui::test]
fn chosen_slides_export_as_numbered_pictures(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let h = harness(cx, "deck.pptx", &pptx(), ToolCapabilities::default());
    let folder: PathBuf = h.dir.path().canonicalize().unwrap();
    let engine = tempfile::tempdir().unwrap();
    let pdf = engine.path().join("three.pdf");
    std::fs::write(&pdf, pdf_of(3)).unwrap();
    let script = engine.path().join("soffice");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  [ \"$1\" = --outdir ] && out=\"$2\"\n  shift\ndone\ncp '{}' \"$out/deck.pdf\"\n",
            pdf.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let registry = Box::leak(Box::new(ToolRegistry::new(FakeOffice(script))));
    let found = registry.rescan();
    cx.update(|cx| {
        cx.set_global(LocalEngines::new(registry));
        crate::engines::store_scan(found, cx);
    });
    h.run(cx, Command::ExportSlidesImages);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_set_value("slides", OptionValue::PageRange("2-3".into()), cx);
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let mut made: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".png"))
        .collect();
    made.sort();
    assert_eq!(made, ["deck-slide2.png", "deck-slide3.png"]);
}

/// #643: a deck's thumbnail comes from the chosen slide.
#[cfg(unix)]
#[gpui::test]
fn a_presentation_tab_generates_a_slide_thumbnail(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let h = harness(cx, "deck.pptx", &pptx(), ToolCapabilities::default());
    let folder: PathBuf = h.dir.path().canonicalize().unwrap();
    let engine = tempfile::tempdir().unwrap();
    let pdf = engine.path().join("three.pdf");
    std::fs::write(&pdf, pdf_of(3)).unwrap();
    let script = engine.path().join("soffice");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  [ \"$1\" = --outdir ] && out=\"$2\"\n  shift\ndone\ncp '{}' \"$out/deck.pdf\"\n",
            pdf.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let registry = Box::leak(Box::new(ToolRegistry::new(FakeOffice(script))));
    let found = registry.rescan();
    cx.update(|cx| {
        cx.set_global(LocalEngines::new(registry));
        crate::engines::store_scan(found, cx);
    });
    crate::pdf::register_thumbnail_pages();
    h.run(cx, Command::GenerateThumbnail);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_set_value("page", OptionValue::Int(2), cx);
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        let made = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == "png"));
        if let Some(made) = made {
            assert_eq!(image::image_dimensions(made).unwrap(), (400, 300));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("no thumbnail was written");
}
