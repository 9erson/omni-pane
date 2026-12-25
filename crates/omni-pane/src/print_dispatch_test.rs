//! Unified Print tests (#459): the registry carries exactly one Print row
//! (the old browser-only row is gone), ⌘P binds per printable key context
//! while the global ⌘P stays on Find Workspace File, the File menu offers
//! Print, applicability gates on Image/Pdf/Browser tabs only, and a
//! windowed dispatch on an image tab runs the print pipeline (the native
//! sheet itself is exercised manually — it cannot open in an automated
//! test run).

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{Resource, Tab, ViewerKind};
use std::path::{Path, PathBuf};

use crate::browser::BrowserCommand;
use crate::command_registry::{
    CommandScope, KEY_CTX_BROWSER, KEY_CTX_IMAGE, KEY_CTX_PDF_NON_INPUT, PALETTE_COMMANDS,
    command_applies,
};
use crate::commands::Command;
use crate::viewer_commands::ViewerCommand;
use crate::{Database, Preferences, Workspace};

fn tab(resource: Resource) -> Option<&'static Tab> {
    // The applicability gate reads only the tab value; leaked tabs keep the
    // signature pointer-based without influencing the answers.
    Some(Box::leak(Box::new(Tab {
        resource,
        pinned: false,
        preview: false,
    })))
}

fn media_tab(kind: ViewerKind, path: &'static str) -> Option<&'static Tab> {
    tab(Resource::Media {
        path: PathBuf::from(path),
        state: omni_core::MediaState::for_kind(kind),
    })
}

fn image_tab(path: &'static str) -> Option<&'static Tab> {
    media_tab(ViewerKind::Image, path)
}

fn pdf_tab(path: &'static str) -> Option<&'static Tab> {
    media_tab(ViewerKind::Pdf, path)
}

#[test]
fn registry_carries_exactly_one_unified_print_row() {
    let rows: Vec<_> = PALETTE_COMMANDS
        .iter()
        .filter(|spec| matches!(spec.command, Command::Print))
        .collect();
    assert_eq!(rows.len(), 1, "one unified Print row");
    assert_eq!(rows[0].label, "Print…");
    assert!(matches!(rows[0].scope, CommandScope::Printable));
}

#[test]
fn the_browser_only_print_row_is_gone() {
    assert!(
        !PALETTE_COMMANDS
            .iter()
            .any(|spec| matches!(spec.command, Command::BrowserNav(BrowserCommand::Print))),
        "the unified row replaced the browser-only Print palette row"
    );
    // The internal browser verb survives: the unified dispatch forwards to
    // WebKit's own pipeline on browser tabs.
    assert_eq!(
        PALETTE_COMMANDS
            .iter()
            .filter(|spec| matches!(spec.command, Command::BrowserNav(BrowserCommand::Print)))
            .count(),
        0
    );
}

#[test]
fn cmd_p_binds_in_every_printable_key_context() {
    for ctx in [KEY_CTX_IMAGE, KEY_CTX_PDF_NON_INPUT, KEY_CTX_BROWSER] {
        assert!(
            crate::command_registry::CONTEXT_BINDINGS
                .iter()
                .any(|&(key, command, bound_ctx)| key == "cmd-p"
                    && matches!(command, Command::Print)
                    && bound_ctx == ctx),
            "⌘P missing in {ctx}"
        );
    }
    // The global ⌘P stays on Find Workspace File: non-printable surfaces
    // keep their existing behavior.
    assert!(
        crate::command_registry::GLOBAL_SHORTCUTS
            .iter()
            .any(|&(key, command, _)| key == "cmd-p" && matches!(command, Command::FindFile)),
    );
}

#[test]
fn the_file_menu_offers_print() {
    let file = crate::menu_bar::menu_bar()
        .iter()
        .find(|m| m.label == "File")
        .expect("File menu");
    assert!(
        file.items.iter().any(|entry| matches!(
            entry,
            crate::menu_bar::MenuEntry::Item {
                label: "Print…",
                command: Command::Print,
                os_edit: None
            }
        )),
        "File menu carries the unified Print row"
    );
}

#[test]
fn print_applies_to_image_pdf_and_browser_tabs_only() {
    let applies = |tab: Option<&Tab>| {
        command_applies(
            &crate::command_registry::TabQuery::tab(tab),
            &Command::Print,
        )
    };
    assert!(applies(image_tab("/tmp/photo.png")));
    assert!(applies(pdf_tab("/tmp/doc.pdf")));
    assert!(applies(tab(Resource::Browser(
        "https://example.com".into()
    ))));
    // Honest refusals: no print row on these surfaces.
    assert!(!applies(tab(Resource::Terminal(PathBuf::from("/tmp")))));
    assert!(!applies(tab(Resource::Directory(PathBuf::from("/tmp")))));
    assert!(!applies(tab(Resource::Editor(1))));
    // Non-printable media viewer kinds stay excluded too.
    assert!(!applies(media_tab(ViewerKind::Audio, "/tmp/song.mp3")));
    assert!(!applies(media_tab(ViewerKind::Video, "/tmp/clip.mp4")));
}

#[test]
fn other_viewer_commands_do_not_gain_print_gating() {
    // The new scope must not leak into unrelated commands: an image zoom
    // row keeps its viewer scope.
    let zoom = Command::Viewer(ViewerCommand::Image(
        crate::viewer_commands::ImageViewCommand::ZoomIn,
    ));
    assert!(command_applies(
        &crate::command_registry::TabQuery::tab(image_tab("/tmp/photo.png")),
        &zoom
    ));
    assert!(!command_applies(
        &crate::command_registry::TabQuery::tab(tab(Resource::Browser(
            "https://example.com".into()
        ))),
        &zoom
    ));
}

// ---------------------------------------------------------------------------
// Windowed dispatch: an image tab's Print runs the pipeline under cfg(test)
// (where the native sheet launch is skipped), and the pipeline signal
// proves the unified command reached the print seam.
// ---------------------------------------------------------------------------

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

fn harness(cx: &mut TestAppContext, open: &Path) -> Harness {
    let dir = open.parent().unwrap().to_path_buf();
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
        dir,
    }
}

#[gpui::test]
fn dispatching_print_on_an_image_tab_runs_the_pipeline(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-459-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("photo.png");
    image::RgbaImage::from_pixel(32, 16, image::Rgba([10, 200, 30, 255]))
        .save(&open)
        .unwrap();
    let harness = harness(cx, open.as_path());

    assert!(cx.update(|cx| {
        let current = harness.workspace.read(cx).state.current();
        let active = harness.workspace.read(cx).state.tab(current);
        command_applies(
            &crate::command_registry::TabQuery::tab(active),
            &Command::Print,
        )
    }));

    harness
        .window
        .update(cx, |_, window, cx| {
            window.activate_window();
            harness.workspace.update(cx, |ws, cx| {
                ws.run(Command::Print, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    let printed = crate::print::take_printed();
    let [crate::print::PrintContent::Image(pixels)] = printed.as_slice() else {
        panic!("one image reaches the print sheet");
    };
    assert_eq!(pixels.dimensions(), (32, 16));

    // Unsaved edits print too: what the canvas shows is what comes out.
    let print = |cx: &mut TestAppContext, before: Option<ViewerCommand>| {
        harness
            .window
            .update(cx, |_, window, cx| {
                harness.workspace.update(cx, |ws, cx| {
                    if let Some(edit) = before {
                        ws.run(Command::Viewer(edit), window, cx);
                    }
                    ws.run(Command::Print, window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    };
    print(
        cx,
        Some(ViewerCommand::Image(
            crate::viewer_commands::ImageViewCommand::RotateViewCw,
        )),
    );
    let printed = crate::print::take_printed();
    let [crate::print::PrintContent::Image(pixels)] = printed.as_slice() else {
        panic!("one image reaches the print sheet");
    };
    assert_eq!(pixels.dimensions(), (16, 32));

    // A file that cannot be decoded any more says so.
    std::fs::write(&open, b"no longer a png").unwrap();
    print(cx, None);
    assert!(crate::print::take_printed().is_empty());
    harness.workspace.read_with(cx, |ws, _| {
        assert!(
            ws.toasts
                .toasts()
                .iter()
                .any(|toast| toast.text.starts_with("Cannot print")),
        );
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn file_print_is_disabled_without_a_printable_tab() {
    use crate::menu_refresh::{enabled, refresh_printable};
    refresh_printable(false);
    assert!(!enabled(&Command::Print));
    assert!(enabled(&Command::Save), "only Print is gated");
    assert!(refresh_printable(true), "a change rebuilds the bar");
    assert!(!refresh_printable(true), "an unchanged state does not");
    assert!(enabled(&Command::Print));
}

#[gpui::test]
fn the_disabled_menu_action_has_no_handler(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-459-menu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let harness = harness(cx, &dir);
    harness
        .window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let (live, disabled) = crate::commands::menu_probe_actions();
        assert!(cx.is_action_available(&*live));
        assert!(!cx.is_action_available(&*disabled));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}
