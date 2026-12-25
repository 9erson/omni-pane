//! New from Clipboard tests (#460): the registry carries exactly one
//! Utilities row gated on the pasteboard offering importable media, the
//! File menu offers the command beside the other creation verbs, and a
//! windowed dispatch opens an untitled, unsaved, saveable tab over the
//! staged clipboard content — or leaves the workspace untouched with a
//! pill when the clipboard holds nothing compatible. The pasteboard is
//! always the stubbed fixture (`crate::clipboard_import::pasteboard_fixture`);
//! the native panel-side flows (Save As sheet) cannot open in an automated
//! run and are exercised manually.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Resource;
use std::path::{Path, PathBuf};

use crate::clipboard_import::pasteboard_fixture;
use crate::command_registry::{CommandScope, PALETTE_COMMANDS, UNBOUND_SHORTCUTS, command_applies};
use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nnot-a-real-payload";
const PDF_BYTES: &[u8] = b"%PDF-1.7\nstub";

fn png_entry() -> (String, Vec<u8>) {
    ("public.png".to_owned(), PNG_BYTES.to_vec())
}

fn pdf_entry() -> (String, Vec<u8>) {
    ("com.adobe.pdf".to_owned(), PDF_BYTES.to_vec())
}

#[test]
fn the_registry_carries_exactly_one_utilities_row() {
    let rows: Vec<_> = PALETTE_COMMANDS
        .iter()
        .filter(|spec| matches!(spec.command, Command::NewFromClipboard))
        .collect();
    assert_eq!(rows.len(), 1, "one New from Clipboard row");
    assert_eq!(rows[0].label, "New from Clipboard");
    assert!(matches!(rows[0].scope, CommandScope::ClipboardMedia));
    // The Utilities section groups it beside the unified Print row, away
    // from the viewer-specific sections.
    let print_index = PALETTE_COMMANDS
        .iter()
        .position(|spec| matches!(spec.command, Command::Print))
        .expect("Print row");
    let index = PALETTE_COMMANDS
        .iter()
        .position(|spec| matches!(spec.command, Command::NewFromClipboard))
        .expect("New from Clipboard row");
    assert_eq!(
        index,
        print_index + 1,
        "the row sits in the Utilities section, directly after Print"
    );
}

#[test]
fn the_command_has_no_default_binding_but_is_rebindable() {
    // ⌘N stays on New Window (the ticket names ⌘N, but Preview's binding
    // would steal an owned global shortcut); Settings can still bind it.
    assert!(
        !crate::command_registry::GLOBAL_SHORTCUTS
            .iter()
            .any(|(_, command, _)| matches!(command, Command::NewFromClipboard)),
        "no default keybinding — New Window owns ⌘N"
    );
    assert!(
        UNBOUND_SHORTCUTS.contains(&Command::NewFromClipboard),
        "Settings may bind New from Clipboard"
    );
}

#[test]
fn the_file_menu_offers_new_from_clipboard() {
    let file = crate::menu_bar::menu_bar()
        .iter()
        .find(|m| m.label == "File")
        .expect("File menu");
    assert!(
        file.items.iter().any(|entry| matches!(
            entry,
            crate::menu_bar::MenuEntry::Item {
                label: "New from Clipboard",
                command: Command::NewFromClipboard,
                os_edit: None
            }
        )),
        "File menu carries New from Clipboard"
    );
}

#[test]
fn the_row_is_honestly_absent_without_importable_clipboard_media() {
    pasteboard_fixture(Vec::new());
    let none: Option<&omni_core::Tab> = None;
    assert!(!command_applies(
        none,
        None,
        None,
        None,
        false,
        &[],
        &Command::NewFromClipboard
    ));
    // Text-only clipboards are equally without media.
    pasteboard_fixture(vec![(
        "public.utf8-plain-text".to_owned(),
        b"words".to_vec(),
    )]);
    assert!(!command_applies(
        none,
        None,
        None,
        None,
        false,
        &[],
        &Command::NewFromClipboard
    ));
}

#[test]
fn the_row_applies_to_png_tiff_jpeg_and_pdf_clipboards() {
    let none: Option<&omni_core::Tab> = None;
    for entry in [
        png_entry(),
        ("public.tiff".to_owned(), b"II\x2a\x00".to_vec()),
        ("public.jpeg".to_owned(), b"\xff\xd8\xff\xe0".to_vec()),
        pdf_entry(),
    ] {
        pasteboard_fixture(vec![entry]);
        assert!(
            command_applies(
                none,
                None,
                None,
                None,
                false,
                &[],
                &Command::NewFromClipboard
            ),
            "the row applies regardless of the active tab"
        );
    }
    pasteboard_fixture(Vec::new());
}

#[test]
fn the_scope_gates_nothing_else() {
    // The new scope is exclusive to New from Clipboard.
    let gated: Vec<_> = PALETTE_COMMANDS
        .iter()
        .filter(|spec| matches!(spec.scope, CommandScope::ClipboardMedia))
        .collect();
    assert_eq!(gated.len(), 1);
    assert!(matches!(gated[0].command, Command::NewFromClipboard));
}

// ---------------------------------------------------------------------------
// Windowed dispatch: the staged import tab's lifecycle through Workspace.
// ---------------------------------------------------------------------------

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    _open: PathBuf,
}

fn harness(cx: &mut TestAppContext, open: &Path) -> Harness {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = omni_core::Store::open(Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![open.to_path_buf()],
                window,
                cx,
            )
        });
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    Harness {
        window,
        workspace,
        _open: open.to_path_buf(),
    }
}

fn image_harness(cx: &mut TestAppContext) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-460-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("seed.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(&open)
        .unwrap();
    harness(cx, open.as_path())
}

/// Staged files this workspace still backs, via the import registry —
/// never the shared staging directory, which parallel tests also write.
fn import_paths(workspace: &Entity<Workspace>, cx: &TestAppContext) -> Vec<PathBuf> {
    workspace.read_with(cx, |ws, _| ws.clipboard_import_paths())
}

#[gpui::test]
fn dispatching_with_an_empty_clipboard_leaves_the_workspace_untouched(cx: &mut TestAppContext) {
    pasteboard_fixture(Vec::new());
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::NewFromClipboard, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(
            ws.state.tabs().len(),
            before,
            "no tab opens without compatible clipboard media"
        );
        assert!(
            ws.toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.contains("Clipboard")),
            "the refusal raises a transient pill: {:?}",
            ws.toasts
                .toasts()
                .iter()
                .map(|toast| toast.text.clone())
                .collect::<Vec<_>>()
        );
    });
    assert!(
        import_paths(&harness.workspace, cx).is_empty(),
        "nothing is registered as staged"
    );
}

#[gpui::test]
fn a_png_clipboard_opens_a_dirty_untitled_image_tab(cx: &mut TestAppContext) {
    pasteboard_fixture(vec![png_entry()]);
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::NewFromClipboard, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.state.tabs().len(), before + 1);
        let id = ws.state.current();
        let tab = ws.state.tab(id).expect("new tab is active");
        let Resource::Media { path, state } = &tab.resource else {
            panic!("the import is a media tab: {tab:?}");
        };
        assert!(
            path.starts_with(omni_core::clipboard_import::staging_dir()),
            "the tab opens over the staged file: {path:?}"
        );
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        let _ = state;
        // The unsaved import is dirty from birth: the strip dot, the close
        // prompt and Save As all key off this judgment.
        assert!(
            ws.dirty(id, cx),
            "a clipboard import tab is dirty without any save"
        );
    });
    assert_eq!(
        import_paths(&harness.workspace, cx).len(),
        1,
        "exactly one staged file backs the tab while it is open"
    );
}

#[gpui::test]
fn a_pdf_clipboard_opens_a_dirty_pdf_tab(cx: &mut TestAppContext) {
    pasteboard_fixture(vec![pdf_entry()]);
    let harness = image_harness(cx);

    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::NewFromClipboard, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, cx| {
        let id = ws.state.current();
        let tab = ws.state.tab(id).expect("new tab is active");
        let Resource::Media { path, state } = &tab.resource else {
            panic!("the import is a media tab: {tab:?}");
        };
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("pdf"));
        assert!(
            matches!(state, omni_core::MediaState::Pdf { .. }),
            "a PDF import opens in the PDF viewer: {state:?}"
        );
        assert!(ws.dirty(id, cx));
    });
}

#[gpui::test]
fn a_corrupted_payload_never_opens_a_tab(cx: &mut TestAppContext) {
    pasteboard_fixture(vec![("public.png".to_owned(), b"junk".to_vec())]);
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::NewFromClipboard, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(
            ws.state.tabs().len(),
            before,
            "a flavor with garbage bytes is refused like an empty clipboard"
        );
    });
    assert!(import_paths(&harness.workspace, cx).is_empty());
}

#[gpui::test]
fn discarding_the_import_tab_removes_the_staged_file(cx: &mut TestAppContext) {
    pasteboard_fixture(vec![png_entry()]);
    let harness = image_harness(cx);
    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::NewFromClipboard, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    let staged = import_paths(&harness.workspace, cx);
    assert_eq!(staged.len(), 1, "one staged file backs the import");
    let staged_path = staged[0].clone();
    assert!(staged_path.exists(), "the staged file is on disk");

    // The discard path (the close prompt's Discard choice lands in
    // `finish_close`): the staged file must not outlive the tab.
    harness
        .window
        .update(cx, |_, window, cx| {
            harness.workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                ws.finish_close(id, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    assert!(
        !staged_path.exists(),
        "closing the unsaved import cleans up its staged file"
    );
    assert!(import_paths(&harness.workspace, cx).is_empty());
}
