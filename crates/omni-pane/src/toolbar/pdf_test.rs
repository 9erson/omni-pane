//! PDF tools, and why one is unavailable (#719).

use gpui::{Role, TestAppContext, VisualTestContext};

use super::test_support::ToolbarExt as _;
use crate::accessibility_tree::AccessibilityTree;
use crate::command_offer_test::{
    Harness, folder, loaded_pdf, open_unparked, pdf_bytes, wait_until,
};
use crate::commands::Command;
use crate::viewer_commands::{PdfCommand, ViewerCommand};

const fn pdf(command: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(command))
}

const HIGHLIGHT: Command = pdf(PdfCommand::HighlightSelection);
const NOTE: Command = pdf(PdfCommand::AddStickyNote);
const DRAW: Command = pdf(PdfCommand::DrawInk);
const REDACT: Command = pdf(PdfCommand::RedactRegion);
const TOOLS: [Command; 4] = [HIGHLIGHT, NOTE, DRAW, REDACT];

fn select_text(h: &Harness, cx: &mut TestAppContext) {
    let view = h.pdf(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.seed_selection_for_test(0, "hello", 0.0, 0.45);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn sidebar(h: &Harness, cx: &mut TestAppContext) -> bool {
    let view = h.pdf(cx);
    cx.update(|cx| view.read(cx).has_sidebar_for_test())
}

fn can_undo(h: &Harness, cx: &mut TestAppContext) -> bool {
    let view = h.pdf(cx);
    cx.update(|cx| view.read(cx).can_undo())
}

const PAGES: [Command; 14] = [
    pdf(PdfCommand::RotatePagesLeft),
    pdf(PdfCommand::RotatePagesRight),
    pdf(PdfCommand::RotatePages180),
    pdf(PdfCommand::InsertBlankPage),
    pdf(PdfCommand::InsertPagesFromFile),
    pdf(PdfCommand::InsertPagesFromScanner),
    pdf(PdfCommand::InterleavePages),
    pdf(PdfCommand::DuplicatePages),
    pdf(PdfCommand::ReversePages),
    pdf(PdfCommand::DeletePages),
    pdf(PdfCommand::Crop),
    pdf(PdfCommand::AutoCropMargins),
    pdf(PdfCommand::NormalizePageSizes),
    pdf(PdfCommand::ExtractPages),
];

const FORMS_AND_SIGN: [Command; 6] = [
    pdf(PdfCommand::DetectFormFields),
    pdf(PdfCommand::CaptureSignature),
    pdf(PdfCommand::CaptureSignatureFromDevice),
    pdf(PdfCommand::CaptureSignatureFromCamera),
    pdf(PdfCommand::SignWithCertificate),
    pdf(PdfCommand::SaveFlattenedCopy),
];

const PROTECT: [Command; 6] = [
    pdf(PdfCommand::ProtectPdf),
    pdf(PdfCommand::UnlockPdf),
    pdf(PdfCommand::EditPermissions),
    pdf(PdfCommand::SearchAndRedact),
    pdf(PdfCommand::ApplyRedactions),
    pdf(PdfCommand::SaveRedactedCopy),
];

const DOCUMENT: [Command; 12] = [
    pdf(PdfCommand::AddWatermark),
    pdf(PdfCommand::AddPageNumbers),
    pdf(PdfCommand::EditPageLabels),
    pdf(PdfCommand::EditMetadata),
    pdf(PdfCommand::ExportBookmarksToOutlines),
    pdf(PdfCommand::RecognizeText),
    pdf(PdfCommand::MergePdfs),
    pdf(PdfCommand::MergePdf),
    pdf(PdfCommand::SplitPdf),
    pdf(PdfCommand::CompressPdf),
    pdf(PdfCommand::RepairPdf),
    pdf(PdfCommand::StripMetadata),
];

#[gpui::test]
fn a_pdf_has_its_markup_tools_and_no_edit_mode(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-pdf") else {
        return;
    };
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(
        toolbar.controls.last().map(|c| c.section),
        Some(omni_core::tab_toolbar::Section::Convert)
    );
    assert!(
        matches!(
            toolbar.controls.last().map(|c| &c.kind),
            Some(omni_core::tab_toolbar::ControlKind::Group(g)) if g.id == "convert"
        ),
        "Convert must be the last group"
    );
    let convert_cmds: Vec<Command> = toolbar
        .group("convert")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    let expected: Vec<Command> = [
        pdf(PdfCommand::Undo),
        pdf(PdfCommand::Redo),
        HIGHLIGHT,
        NOTE,
        DRAW,
        REDACT,
    ]
    .into_iter()
    .chain(PAGES)
    .chain(FORMS_AND_SIGN)
    .chain(PROTECT)
    .chain(DOCUMENT)
    .chain(convert_cmds)
    .chain([
        pdf(PdfCommand::SaveDocument),
        pdf(PdfCommand::SaveCopy),
        pdf(PdfCommand::RevertToSaved),
    ])
    .collect();
    assert_eq!(toolbar.commands(), expected);
    assert!(toolbar.views.is_empty());
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn protect_still_offers_unlock_when_protected_and_inspector_is_empty(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-protect-unlock") else {
        return;
    };
    let tab = h.current(cx);
    let inspector_rows = h
        .window
        .update(cx, |_, window, cx| {
            h.workspace.read(cx).inspector_transform_rows(window, cx)
        })
        .unwrap();
    assert!(
        inspector_rows.is_empty(),
        "PDF transform rows should be gone from the Inspector: {inspector_rows:?}"
    );

    let view = h.pdf(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();
    let toolbar = h.toolbar(cx).unwrap();
    let protect = toolbar.group("protect").expect("Protect group");
    let unlock = protect
        .tools()
        .find(|t| t.command == pdf(PdfCommand::UnlockPdf))
        .expect("Unlock in Protect");
    assert!(
        unlock.is_available(),
        "Unlock must stay offered when protected"
    );
    assert!(h.offered(cx, tab).contains(&pdf(PdfCommand::UnlockPdf)));
    assert_eq!(
        toolbar.reason(pdf(PdfCommand::SearchAndRedact)).as_deref(),
        Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER)
    );
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn pages_menu_separates_extract_and_acts_on_selected_pages_with_rail_closed(
    cx: &mut TestAppContext,
) {
    let Some(h) = loaded_pdf(cx, "tb-pages") else {
        return;
    };
    let tab = h.current(cx);
    let toolbar = h.toolbar(cx).unwrap();
    let pages = toolbar.group("pages").expect("Pages group");
    let rows = pages.rows();
    assert_eq!(
        rows.last(),
        Some(&omni_core::tab_toolbar::GroupRow::Tool(
            pages.tools().last().unwrap().clone()
        ))
    );
    assert_eq!(
        pages.tools().last().unwrap().command,
        pdf(PdfCommand::ExtractPages)
    );
    assert!(
        matches!(
            rows[rows.len() - 2],
            omni_core::tab_toolbar::GroupRow::Separator
        ),
        "Extract writes a new file and must be separated from edits"
    );

    // Build a 3-page PDF, select two pages in the Thumbnails rail, then
    // verify the rail has no button strip and the toolbar command still acts
    // on both selected pages after the rail is closed.
    let view = h.pdf(cx);
    h.press_tool(cx, tab, pdf(PdfCommand::InsertBlankPage));
    wait_until(cx, |cx| {
        cx.update(|cx| view.read(cx).page_count_for_test()) == 2
    });
    h.press_tool(cx, tab, pdf(PdfCommand::InsertBlankPage));
    wait_until(cx, |cx| {
        cx.update(|cx| view.read(cx).page_count_for_test()) == 3
    });

    h.run(cx, pdf(PdfCommand::ToggleThumbnails));
    assert!(sidebar(&h, cx));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.select_pages_for_test(&[0, 1]);
            cx.notify();
        })
    });
    cx.run_until_parked();

    AccessibilityTree::connect(h.window, cx);
    let tree = AccessibilityTree::read(h.window, cx);
    let buttons = tree.all(Role::Button);
    for removed in [
        "Rotate Left",
        "Rotate Right",
        "Duplicate Pages",
        "Insert Blank Page",
    ] {
        assert!(
            !buttons.iter().any(|b| b.name().as_deref() == Some(removed)),
            "old rail button {removed:?} should be gone"
        );
    }

    h.run(cx, pdf(PdfCommand::ToggleThumbnails));
    assert!(!sidebar(&h, cx));
    h.press_tool(cx, tab, pdf(PdfCommand::DuplicatePages));
    wait_until(cx, |cx| {
        cx.update(|cx| view.read(cx).page_count_for_test()) == 5
    });
}

#[gpui::test]
fn pages_menu_is_grayed_out_when_protected_and_absent_from_inspector(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-pages-locked") else {
        return;
    };
    let tab = h.current(cx);
    let inspector_cmds: Vec<Command> = h
        .window
        .update(cx, |_, window, cx| {
            h.workspace
                .read(cx)
                .inspector_transform_rows(window, cx)
                .into_iter()
                .map(|(_, c)| c)
                .collect()
        })
        .unwrap();
    for command in PAGES {
        assert!(
            !inspector_cmds.contains(&command),
            "{command:?} should be gone from the Inspector"
        );
    }

    let view = h.pdf(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();
    let toolbar = h.toolbar(cx).unwrap();
    for command in PAGES {
        assert_eq!(
            toolbar.reason(command).as_deref(),
            Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER),
            "{command:?}"
        );
        assert!(!h.offered(cx, tab).contains(&command), "{command:?}");
    }
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn highlight_waits_for_a_selection_and_the_bar_stays_put(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-highlight") else {
        return;
    };
    let tab = h.current(cx);
    let places = |cx: &mut TestAppContext| {
        let mut visual = VisualTestContext::from_window(h.window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        ["Highlight Selection", "Undo PDF Page Edit", "Save PDF"].map(|name| {
            let selector = format!("toolbar-{name}-{tab}");
            visual.debug_bounds(Box::leak(selector.into_boxed_str()))
        })
    };
    let before = places(cx);
    assert_eq!(
        h.toolbar(cx).unwrap().reason(HIGHLIGHT).as_deref(),
        Some("Select text first")
    );
    assert!(
        !h.offered(cx, tab).contains(&HIGHLIGHT),
        "⌘K lists what runs"
    );

    select_text(&h, cx);
    assert_eq!(h.toolbar(cx).unwrap().reason(HIGHLIGHT), None);
    assert!(before.iter().all(Option::is_some), "{before:?}");
    assert_eq!(places(cx), before);
    h.assert_toolbar_agrees(cx);

    h.press_tool(cx, tab, HIGHLIGHT);
    wait_until(cx, |cx| can_undo(&h, cx));
    assert!(!sidebar(&h, cx), "works with the sidebars closed");
}

#[gpui::test]
fn draw_and_redact_toggle_with_the_sidebars_closed(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-draw") else {
        return;
    };
    let tab = h.current(cx);
    for (command, other) in [(DRAW, REDACT), (REDACT, DRAW)] {
        h.press_tool(cx, tab, command);
        let toolbar = h.toolbar(cx).unwrap();
        assert!(toolbar.is_on(command) && !toolbar.is_on(other));
        assert!(!sidebar(&h, cx), "{command:?}");
    }
    h.press_tool(cx, tab, REDACT);
    assert!(!h.toolbar(cx).unwrap().is_on(REDACT));
}

#[gpui::test]
fn a_note_opens_the_sidebar_it_is_typed_in(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-note") else {
        return;
    };
    let tab = h.current(cx);
    h.press_tool(cx, tab, NOTE);
    wait_until(cx, |cx| can_undo(&h, cx) && sidebar(&h, cx));
}

#[gpui::test]
fn a_protected_pdf_says_why_until_it_is_unlocked(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-locked") else {
        return;
    };
    let tab = h.current(cx);
    select_text(&h, cx);
    let view = h.pdf(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();
    let toolbar = h.toolbar(cx).unwrap();
    for command in TOOLS.into_iter().chain([pdf(PdfCommand::SaveCopy)]) {
        assert_eq!(
            toolbar.reason(command).as_deref(),
            Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER),
            "{command:?}"
        );
        assert!(!h.offered(cx, tab).contains(&command), "{command:?}");
    }
    h.assert_toolbar_agrees(cx);

    AccessibilityTree::connect(h.window, cx);
    let tree = AccessibilityTree::read(h.window, cx);
    let bar = tree.within(Role::Toolbar, "Tools");
    let note = bar
        .all(Role::Button)
        .into_iter()
        .find(|button| button.name().is_some_and(|name| name.contains("Note")))
        .expect("the Note button");
    let said = note.property("description").as_str().unwrap().to_owned();
    assert!(
        said.ends_with(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER),
        "{said}"
    );

    cx.update(|cx| view.update(cx, |view, cx| view.unlock_for_test(cx)));
    cx.run_until_parked();
    let toolbar = h.toolbar(cx).unwrap();
    for command in [NOTE, DRAW, REDACT] {
        assert_eq!(toolbar.reason(command), None, "{command:?}");
    }
}

#[gpui::test]
fn history_and_save_follow_the_edits(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "tb-pdf-save") else {
        return;
    };
    let tab = h.current(cx);
    let (undo, redo) = (pdf(PdfCommand::Undo), pdf(PdfCommand::Redo));
    let (save, copy, revert) = (
        pdf(PdfCommand::SaveDocument),
        pdf(PdfCommand::SaveCopy),
        pdf(PdfCommand::RevertToSaved),
    );
    let state = |cx: &mut TestAppContext| {
        let toolbar = h.toolbar(cx).unwrap();
        [undo, redo, save, copy, revert].map(|command| toolbar.reason(command).is_none())
    };
    assert_eq!(state(cx), [false, false, false, true, false], "clean");
    h.run(cx, pdf(PdfCommand::InsertBlankPage));
    wait_until(cx, |cx| state(cx) == [true, false, true, true, true]);
    h.assert_toolbar_agrees(cx);
    h.press_tool(cx, tab, undo);
    wait_until(cx, |cx| state(cx) == [false, true, false, true, false]);
}

#[gpui::test]
fn a_loading_pdf_keeps_its_bar_and_a_failed_one_has_none(cx: &mut TestAppContext) {
    let dir = folder(
        "tb-pdf-load",
        &[("a.pdf", &pdf_bytes()), ("bad.pdf", b"%PDF-1.7")],
    );
    cx.executor().allow_parking();
    let h = open_unparked(cx, vec![dir.join("a.pdf")]);
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(
        toolbar.reason(NOTE).as_deref(),
        Some("The PDF is still loading")
    );
    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return;
    }
    let h = open_unparked(cx, vec![dir.join("bad.pdf")]);
    let view = h.pdf(cx);
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).has_failed_for_test()));
    assert!(h.toolbar(cx).is_none());
}

#[gpui::test]
fn saving_an_unsaved_import_asks_where_it_goes(cx: &mut TestAppContext) {
    let dir = folder("tb-pdf-import", &[("seed.txt", b"seed")]);
    cx.executor().allow_parking();
    let h = open_unparked(cx, vec![dir.join("seed.txt")]);
    crate::clipboard_import::pasteboard_fixture(vec![("com.adobe.pdf".to_owned(), pdf_bytes())]);
    h.run(cx, Command::NewFromClipboard);
    let tab = h.current(cx);
    cx.update(|cx| assert!(h.workspace.read(cx).is_import(tab)));
    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return;
    }
    let view = h.pdf(cx);
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
    h.press_tool(cx, tab, pdf(PdfCommand::SaveDocument));
    assert!(cx.did_prompt_for_new_path());
}
