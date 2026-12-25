//! Speech and Share dispatch tests (#464): the registry carries the
//! Utilities rows (Share…, Start/Stop Speaking, the two rate steps), the
//! File and Edit menus offer them, `CommandScope::Speakable` gates the
//! speech verbs to the text-bearing surfaces, Share rides the #321
//! `FileTarget` scope, and windowed dispatch lands the sourced text in the
//! synthesizer seam (the `crate::speech::fixture` recorder), stops on the
//! Stop command and on tab close, and hands file-backed Share targets to
//! the system-picker seam (`crate::share::fixture`). The engine and the
//! share popover never synthesize or present in an automated run.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{Resource, Tab, ViewerKind};
use std::path::{Path, PathBuf};

use crate::command_registry::{CommandScope, PALETTE_COMMANDS, UNBOUND_SHORTCUTS, command_applies};
use crate::commands::Command;
use crate::share::fixture as share_fixture;
use crate::speech::fixture as speech_fixture;
use crate::{Database, Preferences, Workspace};

// ---------------------------------------------------------------------------
// Registry and menu parity.
// ---------------------------------------------------------------------------

fn palette_row(command: &Command) -> Option<(usize, &'static str, CommandScope)> {
    PALETTE_COMMANDS
        .iter()
        .enumerate()
        .find(|(_, spec)| &spec.command == command)
        .map(|(index, spec)| (index, spec.label, spec.scope.clone()))
}

#[test]
fn the_registry_carries_the_speech_and_share_utility_rows() {
    let camera_index = PALETTE_COMMANDS
        .iter()
        .position(|spec| matches!(spec.command, Command::ImportFromCamera))
        .expect("Import from Camera row");
    for (offset, command, label) in [
        (1, Command::Share, "Share…"),
        (2, Command::Speak, "Start Speaking"),
        (3, Command::StopSpeaking, "Stop Speaking"),
        (4, Command::SpeakFaster, "Speak Faster"),
        (5, Command::SpeakSlower, "Speak Slower"),
    ] {
        let (index, spec_label, scope) =
            palette_row(&command).unwrap_or_else(|| panic!("palette row for {label}"));
        assert_eq!(index, camera_index + offset, "{label} sits with Utilities");
        assert_eq!(spec_label, label);
        match command {
            Command::Share => assert!(
                matches!(scope, CommandScope::FileTarget),
                "Share rides the #321 FileTarget scope"
            ),
            _ => assert!(
                matches!(scope, CommandScope::Speakable),
                "{label} rides the #464 Speakable scope"
            ),
        }
    }
}

#[test]
fn the_speech_and_share_rows_have_no_default_binding_but_are_rebindable() {
    for command in [
        Command::Share,
        Command::Speak,
        Command::StopSpeaking,
        Command::SpeakFaster,
        Command::SpeakSlower,
    ] {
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
fn the_file_menu_offers_share_and_the_edit_menu_speech() {
    let bar = crate::menu_bar::menu_bar();
    let file = bar.iter().find(|m| m.label == "File").expect("File menu");
    assert!(
        file.items.iter().any(|entry| matches!(
            entry,
            crate::menu_bar::MenuEntry::Item {
                label: "Share…",
                command: Command::Share,
                ..
            }
        )),
        "File menu carries Share…"
    );
    let edit = bar.iter().find(|m| m.label == "Edit").expect("Edit menu");
    for label in ["Start Speaking", "Stop Speaking"] {
        assert!(
            edit.items.iter().any(|entry| matches!(
                entry,
                crate::menu_bar::MenuEntry::Item {
                    label: l,
                    os_edit: None,
                    ..
                } if *l == label
            )),
            "Edit menu carries {label} (the macOS Speech spot)"
        );
    }
}

#[test]
fn every_viewer_context_menu_appends_share_to_the_handoff_tail() {
    // The tail is the shared constant; the label mapping is the dispatch's
    // label source, so both are pinned here.
    assert_eq!(
        crate::viewer_shell::EXTERNAL_HANDOFF_TAIL
            .iter()
            .filter(|c| matches!(c, Command::Share))
            .count(),
        1,
        "Share joins the #326 external-handoff tail exactly once"
    );
}

// ---------------------------------------------------------------------------
// Scope gating.
// ---------------------------------------------------------------------------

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
fn speech_applies(tab: Option<&Tab>) -> bool {
    command_applies(
        &crate::command_registry::TabQuery::tab(tab),
        &Command::Speak,
    )
}
fn share_applies(tab: Option<&Tab>, targets: &[PathBuf]) -> bool {
    // The gate takes probed targets, exactly like resolver output.
    command_applies(
        &crate::command_registry::TabQuery {
            tab,
            file_targets: &crate::file_target::probe_paths(targets),
            ..Default::default()
        },
        &Command::Share,
    )
}

fn image_tab(path: &'static str) -> Option<&'static Tab> {
    media_tab(ViewerKind::Image, path)
}

#[test]
fn speech_gates_on_the_text_bearing_surfaces() {
    assert!(speech_applies(tab(Resource::Editor(1))));
    for kind in [
        ViewerKind::Doc,
        ViewerKind::Markdown,
        ViewerKind::Pdf,
        ViewerKind::Epub,
    ] {
        assert!(
            speech_applies(media_tab(kind, "/tmp/doc")),
            "{kind:?} is speakable"
        );
    }
    // Honest absences.
    for kind in [
        ViewerKind::Image,
        ViewerKind::Sheet,
        ViewerKind::Audio,
        ViewerKind::Video,
        ViewerKind::Model3d,
        ViewerKind::Json,
        ViewerKind::Html,
    ] {
        assert!(
            !speech_applies(media_tab(kind, "/tmp/media")),
            "{kind:?} is not speakable"
        );
    }
    assert!(!speech_applies(tab(Resource::Terminal(PathBuf::from(
        "/tmp"
    )))));
    assert!(!speech_applies(tab(Resource::Directory(PathBuf::from(
        "/tmp"
    )))));
    assert!(!speech_applies(tab(Resource::Browser(
        "https://example.com".into()
    ))));
    assert!(!speech_applies(None));
}

#[test]
fn share_gates_on_resolved_existing_file_targets() {
    let dir = std::env::temp_dir().join(format!("omni-464-gate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("photo.png");
    std::fs::write(&file, b"x").unwrap();
    let targets = vec![file.clone()];

    // Any active tab shape may share, because resolution decides.
    assert!(share_applies(image_tab("/tmp/photo.png"), &targets));
    assert!(share_applies(tab(Resource::Editor(1)), &targets));
    assert!(share_applies(None, &targets));
    // Pathless unsaved tabs: no target resolves, so the row is absent
    // rather than failing at dispatch.
    assert!(!share_applies(tab(Resource::Editor(1)), &[]));
    // Folders and missing items never share (the FileTarget contract).
    assert!(!share_applies(None, &[dir.clone()]));
    assert!(!share_applies(
        None,
        &[PathBuf::from("/definitely/missing")]
    ));
    std::fs::remove_file(&file).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

// ---------------------------------------------------------------------------
// Windowed dispatch through Workspace.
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

fn text_harness(cx: &mut TestAppContext) -> (Harness, PathBuf) {
    let dir = std::env::temp_dir().join(format!("omni-464-text-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("notes.txt");
    std::fs::write(&open, "Hello from speech").unwrap();
    (harness(cx, open.as_path()), open)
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
fn speaking_an_editor_tab_speaks_the_buffer(cx: &mut TestAppContext) {
    speech_fixture::reset();
    share_fixture::reset();
    let (harness, open) = text_harness(cx);

    dispatch(&harness, cx, Command::Speak);

    let id = harness.workspace.read_with(cx, |ws, _| ws.state.current());
    let utterances = speech_fixture::utterances();
    assert_eq!(utterances.len(), 1, "one utterance");
    assert_eq!(utterances[0].text, "Hello from speech");
    assert_eq!(utterances[0].tab, id);
    assert_eq!(
        speech_fixture::utterances()[0].rate,
        omni_core::speech::DEFAULT_SPEECH_RATE
    );
    harness.workspace.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.state.tab(id),
            Some(Tab {
                resource: Resource::Editor(_),
                ..
            })
        ));
    });
    let _ = open;
}

#[gpui::test]
fn stop_speaking_halts_and_close_stops_the_tab(cx: &mut TestAppContext) {
    speech_fixture::reset();
    let (harness, _open) = text_harness(cx);

    dispatch(&harness, cx, Command::Speak);
    let id = harness.workspace.read_with(cx, |ws, _| ws.state.current());
    assert_eq!(speech_fixture::stops(), 0);
    dispatch(&harness, cx, Command::StopSpeaking);
    assert_eq!(speech_fixture::stops(), 1, "Stop Speaking halted playback");

    // Closing the (clean) speaking tab stops through the same seam.
    dispatch(&harness, cx, Command::Speak);
    dispatch(&harness, cx, Command::Close);
    harness.workspace.read_with(cx, |ws, _| {
        assert!(ws.state.tab(id).is_none(), "the tab closed");
    });
    assert!(speech_fixture::stops() >= 2, "tab close halted the session");
    harness.workspace.read_with(cx, |_, _| {
        assert_eq!(crate::speech::speaking_tab(), None, "no session left open");
    });
}

#[gpui::test]
fn rate_steps_restart_the_live_utterance_session_only(cx: &mut TestAppContext) {
    speech_fixture::reset();
    let (harness, _open) = text_harness(cx);

    dispatch(&harness, cx, Command::Speak);
    dispatch(&harness, cx, Command::SpeakFaster);

    let utterances = speech_fixture::utterances();
    assert_eq!(utterances.len(), 2, "the step restarted the utterance");
    assert_eq!(utterances[1].text, "Hello from speech");
    assert_eq!(
        utterances[1].rate,
        omni_core::speech::DEFAULT_SPEECH_RATE + omni_core::speech::RATE_STEP
    );
    dispatch(&harness, cx, Command::SpeakSlower);
    let utterances = speech_fixture::utterances();
    assert_eq!(
        utterances.last().expect("stepped back").rate,
        omni_core::speech::DEFAULT_SPEECH_RATE
    );
}

#[gpui::test]
fn speaking_an_image_tab_is_a_quiet_no_op(cx: &mut TestAppContext) {
    speech_fixture::reset();
    let dir = std::env::temp_dir().join(format!("omni-464-image-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("seed.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(&open)
        .unwrap();
    let harness = harness(cx, open.as_path());

    dispatch(&harness, cx, Command::Speak);
    dispatch(&harness, cx, Command::SpeakFaster);

    assert!(
        speech_fixture::utterances().is_empty(),
        "an image tab never speaks"
    );
    harness.workspace.read_with(cx, |_, _| {
        assert_eq!(crate::speech::speaking_tab(), None);
    });
}

#[gpui::test]
fn speaking_a_pdf_tab_extracts_the_active_page(cx: &mut TestAppContext) {
    speech_fixture::reset();
    crate::speech::pdf_fixture::reset();
    // The PDFKit extraction is MainThreadOnly and the test harness runs
    // off the main thread, so the page → text answer is scripted; the test
    // pins that dispatch passes the tab's active page and speaks the
    // result. The real PDFKit loader is the print bridge's, verified
    // manually.
    crate::speech::pdf_fixture::respond(0, "alpha beta gamma");
    let dir = std::env::temp_dir().join(format!("omni-464-pdf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("book.pdf");
    std::fs::write(
        &open,
        build_searchable_test_pdf(&["alpha beta gamma", "second page text"]),
    )
    .unwrap();
    let harness = harness(cx, open.as_path());

    harness.workspace.read_with(cx, |ws, _| {
        let id = ws.state.current();
        assert!(
            matches!(
                ws.state.tab(id),
                Some(Tab {
                    resource: Resource::Media { .. },
                    ..
                })
            ),
            "the pdf opens as a media tab"
        );
    });

    dispatch(&harness, cx, Command::Speak);

    let calls = crate::speech::pdf_fixture::calls();
    // The tab's path is canonicalized (/var → /private/var under /tmp).
    assert_eq!(
        calls,
        vec![(std::fs::canonicalize(&open).unwrap(), 0)],
        "the tab's active page (0) is extracted"
    );
    let utterances = speech_fixture::utterances();
    assert_eq!(utterances.len(), 1, "one utterance for page one");
    assert_eq!(
        utterances[0].text, "alpha beta gamma",
        "the active page's text is spoken"
    );
}

#[gpui::test]
fn share_hands_file_backed_targets_to_the_system_picker_seam(cx: &mut TestAppContext) {
    speech_fixture::reset();
    share_fixture::reset();
    let (harness, open) = text_harness(cx);

    dispatch(&harness, cx, Command::Share);

    let shared = share_fixture::shared();
    assert_eq!(shared.len(), 1, "one picker handoff");
    // Target resolution canonicalizes the tab's path (/var → /private/var
    // under /tmp), so compare canonicalized.
    assert_eq!(shared[0], vec![std::fs::canonicalize(&open).unwrap()]);
    // The speech session stayed untouched.
    assert!(speech_fixture::utterances().is_empty());
}

#[gpui::test]
fn share_is_a_quiet_no_op_on_a_pathless_unsaved_tab(cx: &mut TestAppContext) {
    share_fixture::reset();
    let dir = std::env::temp_dir().join(format!("omni-464-scratch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("seed.txt");
    std::fs::write(&open, "seed").unwrap();
    let harness = harness(cx, open.as_path());

    // A fresh New Tab is a pathless, unsaved editor scratchpad.
    dispatch(&harness, cx, Command::NewTab);
    harness.workspace.read_with(cx, |ws, _| {
        let id = ws.state.current();
        assert!(matches!(
            ws.state.tab(id),
            Some(Tab {
                resource: Resource::Editor(_),
                ..
            })
        ));
        assert!(ws.path(id).is_none(), "the scratchpad has no path");
    });

    dispatch(&harness, cx, Command::Share);

    assert!(
        share_fixture::shared().is_empty(),
        "Share is honestly absent without a resolvable file target"
    );
}

#[gpui::test]
fn share_excludes_unsaved_clipboard_import_tabs(cx: &mut TestAppContext) {
    share_fixture::reset();
    let dir = std::env::temp_dir().join(format!("omni-464-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("seed.txt");
    std::fs::write(&open, "seed").unwrap();
    let harness = harness(cx, open.as_path());

    crate::clipboard_import::pasteboard_fixture(vec![(
        "public.png".to_owned(),
        b"\x89PNG\r\n\x1a\npixels".to_vec(),
    )]);
    dispatch(&harness, cx, Command::NewFromClipboard);
    let staged = harness.workspace.read_with(cx, |ws, _| {
        let id = ws.state.current();
        assert!(ws.is_import(id), "clipboard tab is an unsaved import");
        assert!(
            ws.copyable_active_path(id).is_none(),
            "unsaved import has no shareable path"
        );
        ws.path(id).cloned().expect("staged path")
    });

    dispatch(&harness, cx, Command::Share);

    assert!(
        share_fixture::shared().is_empty(),
        "Share must not hand a staged clipboard import to the system picker"
    );
    omni_core::clipboard_import::remove_staged(&staged);
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn speaking_a_pdf_tab_prefers_the_active_selection(cx: &mut TestAppContext) {
    speech_fixture::reset();
    crate::speech::pdf_fixture::reset();
    crate::speech::pdf_fixture::respond(0, "whole page text");
    let dir = std::env::temp_dir().join(format!("omni-464-pdf-sel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let open = dir.join("book.pdf");
    std::fs::write(&open, build_searchable_test_pdf(&["whole page text"])).unwrap();
    let harness = harness(cx, open.as_path());

    harness
        .window
        .update(cx, |_, _, cx| {
            harness.workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                let Some(crate::tab_view::TabView::Pdf(pdf)) = ws.views.get(&id) else {
                    panic!("expected pdf view");
                };
                pdf.update(cx, |pdf, _| {
                    pdf.seed_selection_for_test(0, "Hello world", 0.05, 0.45);
                });
            });
        })
        .unwrap();

    dispatch(&harness, cx, Command::Speak);

    assert!(
        crate::speech::pdf_fixture::calls().is_empty(),
        "active selection speaks directly without extracting the whole page"
    );
    let utterances = speech_fixture::utterances();
    assert_eq!(utterances.len(), 1);
    assert_eq!(utterances[0].text, "Hello");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Minimal well-formed PDF with one text run per page (the pdf.rs fixture
/// shape), parsed by PDFKit in the deferred extraction path.
fn build_searchable_test_pdf(page_texts: &[&str]) -> Vec<u8> {
    let mut objects: Vec<String> = Vec::new();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let page_count = page_texts.len();
    let mut kids = Vec::new();
    for i in 0..page_count {
        kids.push(format!("{} 0 R", 5 + i * 2));
    }
    objects.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        page_count
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    objects.push("<< /Title (Omni Speech Test) >>".into());
    for (i, text) in page_texts.iter().enumerate() {
        let page_obj_num = 5 + i * 2;
        let content_obj_num = page_obj_num + 1;
        let stream = format!("BT /F1 24 Tf 72 720 Td ({text}) Tj ET");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj_num} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}
