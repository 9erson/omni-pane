//! Screenshot, scanner and Continuity Camera import tests (#461): the
//! registry carries the five Utilities rows, the File menu offers them
//! beside the creation verbs, and windowed dispatch lands captures and
//! picked files in staged, dirty, saveable tabs — or raises the honest
//! pill (denied Screen Recording permission, failed capture, junk file)
//! and never a stray tab. The `screencapture` process, the TCC preflight
//! request and device hardware are always fixture stubs
//! (`crate::device_import::{capture_fixture, permission_fixture}`); the
//! scan sheet and Continuity menu are never presented here.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Resource;
use omni_core::device_import::CaptureTarget;
use std::path::{Path, PathBuf};

use crate::command_registry::{CommandScope, PALETTE_COMMANDS, UNBOUND_SHORTCUTS, command_applies};
use crate::commands::Command;
use crate::device_import::{
    CaptureFixture, capture_fixture, capture_runs, device_fixture, device_requests,
    last_capture_arguments, permission_fixture,
};
use crate::{Database, Preferences, Workspace};

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nnot-a-real-payload";

// ---------------------------------------------------------------------------
// Registry and File menu parity.
// ---------------------------------------------------------------------------

fn palette_row(command: &Command) -> Option<(usize, &'static str, CommandScope)> {
    PALETTE_COMMANDS
        .iter()
        .enumerate()
        .find(|(_, spec)| &spec.command == command)
        .map(|(index, spec)| (index, spec.label, spec.scope.clone()))
}

#[test]
fn the_registry_carries_the_six_utility_rows() {
    let clipboard_index = PALETTE_COMMANDS
        .iter()
        .position(|spec| matches!(spec.command, Command::NewFromClipboard))
        .expect("New from Clipboard row");
    // The rows sit in the Utilities section, directly after the #460
    // clipboard row and away from the viewer-specific sections.
    for (offset, command, label) in [
        (
            1,
            Command::TakeScreenshot(CaptureTarget::Selection),
            "Take Screenshot from Selection",
        ),
        (
            2,
            Command::TakeScreenshot(CaptureTarget::Window),
            "Take Screenshot from Window",
        ),
        (
            3,
            Command::TakeScreenshot(CaptureTarget::EntireScreen),
            "Take Screenshot from Entire Screen",
        ),
        (4, Command::ImportFromScanner, "Import from Scanner…"),
        (5, Command::ImportFromDevice, "Import from iPhone or iPad…"),
        (6, Command::ImportFromCamera, "Import from Camera…"),
    ] {
        let (index, label, scope) =
            palette_row(&command).unwrap_or_else(|| panic!("palette row for {label}"));
        assert_eq!(
            index,
            clipboard_index + offset,
            "{label} sits with Utilities"
        );
        assert_eq!(label, command_label(&command));
        assert!(
            matches!(scope, CommandScope::Always),
            "{label} is always offered"
        );
    }
}

fn command_label(command: &Command) -> &'static str {
    match command {
        Command::TakeScreenshot(CaptureTarget::Selection) => "Take Screenshot from Selection",
        Command::TakeScreenshot(CaptureTarget::Window) => "Take Screenshot from Window",
        Command::TakeScreenshot(CaptureTarget::EntireScreen) => {
            "Take Screenshot from Entire Screen"
        }
        Command::ImportFromScanner => "Import from Scanner…",
        Command::ImportFromDevice => "Import from iPhone or iPad…",
        Command::ImportFromCamera => "Import from Camera…",
        _ => panic!("not an import command"),
    }
}

#[test]
fn the_import_commands_have_no_default_binding_but_are_rebindable() {
    let commands = [
        Command::TakeScreenshot(CaptureTarget::Selection),
        Command::TakeScreenshot(CaptureTarget::Window),
        Command::TakeScreenshot(CaptureTarget::EntireScreen),
        Command::ImportFromScanner,
        Command::ImportFromDevice,
        Command::ImportFromCamera,
    ];
    for command in commands {
        assert!(
            !crate::command_registry::GLOBAL_SHORTCUTS
                .iter()
                .any(|(_, bound, _)| bound == &command),
            "no default keybinding for {command:?}"
        );
        assert!(
            UNBOUND_SHORTCUTS.contains(&command),
            "Settings may bind {command:?}"
        );
    }
}

#[test]
fn the_file_menu_offers_the_import_commands() {
    let file = crate::menu_bar::menu_bar()
        .iter()
        .find(|m| m.label == "File")
        .expect("File menu");
    for command in [
        Command::TakeScreenshot(CaptureTarget::Selection),
        Command::TakeScreenshot(CaptureTarget::Window),
        Command::TakeScreenshot(CaptureTarget::EntireScreen),
        Command::ImportFromScanner,
        Command::ImportFromDevice,
        Command::ImportFromCamera,
    ] {
        assert!(
            file.items.iter().any(|entry| matches!(
                entry,
                crate::menu_bar::MenuEntry::Item { command: item, .. } if item == &command
            )),
            "File menu carries {command:?}"
        );
    }
}

#[test]
fn the_screenshot_rows_apply_regardless_of_the_active_tab() {
    let none: Option<&omni_core::Tab> = None;
    for command in [
        Command::TakeScreenshot(CaptureTarget::Selection),
        Command::TakeScreenshot(CaptureTarget::Window),
        Command::TakeScreenshot(CaptureTarget::EntireScreen),
        Command::ImportFromScanner,
        Command::ImportFromDevice,
        Command::ImportFromCamera,
    ] {
        assert!(
            command_applies(&crate::command_registry::TabQuery::tab(none), &command),
            "{command:?} applies without an active tab"
        );
    }
}

// ---------------------------------------------------------------------------
// Windowed dispatch: captures and picked files through Workspace.
// ---------------------------------------------------------------------------

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    _open: PathBuf,
    /// Holds the seed image's folder for as long as the window.
    _dir: Option<tempfile::TempDir>,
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
        _dir: None,
    }
}

fn image_harness(cx: &mut TestAppContext) -> Harness {
    // One folder per test: they run in one process, so a folder named by its
    // id was deleted under a sibling's feet while it saved its seed image.
    let dir = tempfile::tempdir().unwrap();
    let open = dir.path().join("seed.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(&open)
        .unwrap();
    Harness {
        _dir: Some(dir),
        ..harness(cx, open.as_path())
    }
}

fn staged_paths(workspace: &Entity<Workspace>, cx: &TestAppContext) -> Vec<PathBuf> {
    workspace.read_with(cx, |ws, _| ws.clipboard_import_paths())
}

fn dispatch(harness: &Harness, cx: &mut TestAppContext, command: Command) {
    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(command, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn a_denied_permission_raises_the_pill_and_never_runs_a_capture(cx: &mut TestAppContext) {
    permission_fixture(
        omni_core::device_import::ScreenCapturePermission::Denied,
        omni_core::device_import::ScreenCapturePermission::Denied,
    );
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    dispatch(&harness, cx, Command::TakeScreenshot(CaptureTarget::Window));

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.tabs().len(), before, "no tab without permission");
        assert!(
            ws.toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.contains("Screen Recording")),
            "the denial names the permission: {:?}",
            ws.toasts
                .toasts()
                .iter()
                .map(|t| t.text.clone())
                .collect::<Vec<_>>()
        );
    });
    assert!(staged_paths(&harness.workspace, cx).is_empty());
    // The capture never ran: permission is requested before any process.
    assert!(
        capture_runs() == 0,
        "a denied permission must not launch screencapture"
    );
}

#[gpui::test]
fn a_completed_window_capture_opens_a_dirty_untitled_image_tab(cx: &mut TestAppContext) {
    permission_fixture(
        omni_core::device_import::ScreenCapturePermission::Granted,
        omni_core::device_import::ScreenCapturePermission::Denied,
    );
    capture_fixture(CaptureFixture::Captured);
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    dispatch(&harness, cx, Command::TakeScreenshot(CaptureTarget::Window));

    harness.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.state.tabs().len(), before + 1);
        let id = ws.state.current();
        let tab = ws.state.tab(id).expect("new tab is active");
        let Resource::Media { path, .. } = &tab.resource else {
            panic!("the capture is a media tab: {tab:?}");
        };
        assert!(
            path.starts_with(omni_core::clipboard_import::staging_dir()),
            "the tab opens over the staged file: {path:?}"
        );
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        assert!(
            ws.dirty(id, cx),
            "a capture tab is dirty from birth, like a clipboard import"
        );
    });
    assert_eq!(staged_paths(&harness.workspace, cx).len(), 1);
    // The window mode's arguments reached the (stubbed) process.
    let arguments = last_capture_arguments();
    assert!(
        arguments.contains(&"-i".to_owned()) && arguments.contains(&"-W".to_owned()),
        "window capture passes -i -W: {arguments:?}"
    );
}

#[gpui::test]
fn a_cancelled_capture_creates_no_stray_tab_and_no_pill(cx: &mut TestAppContext) {
    permission_fixture(
        omni_core::device_import::ScreenCapturePermission::Granted,
        omni_core::device_import::ScreenCapturePermission::Denied,
    );
    capture_fixture(CaptureFixture::Cancelled);
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    dispatch(
        &harness,
        cx,
        Command::TakeScreenshot(CaptureTarget::Selection),
    );

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.tabs().len(), before, "Esc creates no tab");
        assert!(
            ws.toasts.toasts().is_empty(),
            "a cancellation is silent: {:?}",
            ws.toasts
                .toasts()
                .iter()
                .map(|t| t.text.clone())
                .collect::<Vec<_>>()
        );
    });
    assert!(staged_paths(&harness.workspace, cx).is_empty());
}

#[gpui::test]
fn a_failed_capture_reports_honestly_and_opens_nothing(cx: &mut TestAppContext) {
    permission_fixture(
        omni_core::device_import::ScreenCapturePermission::Granted,
        omni_core::device_import::ScreenCapturePermission::Denied,
    );
    capture_fixture(CaptureFixture::Failed);
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    dispatch(
        &harness,
        cx,
        Command::TakeScreenshot(CaptureTarget::EntireScreen),
    );

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.tabs().len(), before);
        assert!(
            ws.toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.contains("Screenshot")),
            "the failure raises a transient pill"
        );
    });
    assert!(staged_paths(&harness.workspace, cx).is_empty());
}

#[gpui::test]
fn picked_scanner_files_open_as_staged_dirty_tabs(cx: &mut TestAppContext) {
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());
    let dir = std::env::temp_dir().join(format!("omni-461-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let scan = dir.join("page-one.png");
    std::fs::write(&scan, PNG_BYTES).unwrap();

    harness
        .window
        .update(cx, |_, window, cx| {
            harness.workspace.update(cx, |ws, cx| {
                ws.import_device_files(vec![scan.clone()], window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.state.tabs().len(), before + 1);
        let id = ws.state.current();
        let Resource::Media { path, .. } = &ws.state.tab(id).expect("tab").resource else {
            panic!("the import is a media tab");
        };
        assert!(path.starts_with(omni_core::clipboard_import::staging_dir()));
        assert!(ws.dirty(id, cx));
    });
    assert_eq!(staged_paths(&harness.workspace, cx).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn each_import_command_opens_delivered_pages_as_tabs(cx: &mut TestAppContext) {
    use omni_core::device_import::{DeviceOutcome, DeviceSource, new_delivery_dir};
    let harness = image_harness(cx);
    for (command, source) in [
        (Command::ImportFromScanner, DeviceSource::Scanner),
        (Command::ImportFromDevice, DeviceSource::Device),
        (Command::ImportFromCamera, DeviceSource::Camera),
    ] {
        let delivered = new_delivery_dir().unwrap().join("Scan.png");
        std::fs::write(&delivered, PNG_BYTES).unwrap();
        device_fixture(DeviceOutcome::Files(vec![delivered.clone()]));
        let before = harness
            .workspace
            .read_with(cx, |ws, _| ws.state.tabs().len());

        dispatch(&harness, cx, command);

        harness.workspace.read_with(cx, |ws, cx| {
            assert_eq!(ws.state.tabs().len(), before + 1);
            assert!(ws.dirty(ws.state.current(), cx));
        });
        assert_eq!(device_requests().last(), Some(&(source, true)));
        assert!(!delivered.exists(), "the temporary delivery is removed");
    }
}

#[gpui::test]
fn absent_hardware_raises_the_notice_and_opens_nothing(cx: &mut TestAppContext) {
    use omni_core::device_import::{DeviceOutcome, DeviceSource};
    let notice = DeviceSource::Scanner.unavailable_notice();
    device_fixture(DeviceOutcome::Unavailable(notice));
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());

    dispatch(&harness, cx, Command::ImportFromScanner);

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.tabs().len(), before);
        assert!(ws.toasts.toasts().iter().any(|toast| toast.text == notice));
    });
}

#[gpui::test]
fn a_junk_picked_file_raises_a_pill_and_opens_nothing(cx: &mut TestAppContext) {
    let harness = image_harness(cx);
    let before = harness
        .workspace
        .read_with(cx, |ws, _| ws.state.tabs().len());
    let junk = std::env::temp_dir().join(format!("omni-461-junk-{}.png", std::process::id()));
    std::fs::write(&junk, b"not really png").unwrap();

    harness
        .window
        .update(cx, |_, window, cx| {
            harness.workspace.update(cx, |ws, cx| {
                ws.import_device_files(vec![junk.clone()], window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    harness.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.tabs().len(), before);
        assert!(
            ws.toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.contains("Cannot import")),
            "the refusal raises a transient pill"
        );
    });
    assert!(staged_paths(&harness.workspace, cx).is_empty());
    std::fs::remove_file(&junk).unwrap();
}
