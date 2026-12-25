//! Document formatting toolbar behavior (#727).

use std::time::Duration;

use gpui::TestAppContext;
use omni_core::document_text::ListKind;

use super::test_support::ToolbarExt as _;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::viewer_commands::{DocCommand, ViewerCommand};

const fn doc(command: DocCommand) -> Command {
    Command::Viewer(ViewerCommand::Doc(command))
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn inspector_rows(h: &Harness, cx: &mut TestAppContext) -> Vec<Command> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .read(cx)
                .inspector_transform_rows(window, cx)
                .into_iter()
                .map(|(_, cmd)| cmd)
                .collect()
        })
        .unwrap()
}

#[gpui::test]
fn document_toolbar_groups_formatting_and_tracks_cursor_state(cx: &mut TestAppContext) {
    let dir = folder("tb-doc", &[]);
    let path = dir.join("note.docx");
    crate::doc_edit_test::write_document(&path, &["hello"]);
    cx.executor().allow_parking();
    let h = open(cx, vec![path]);
    settle(cx);
    let tab = h.current(cx);

    // Preview shows Convert and empties the Inspector.
    let preview = h.toolbar(cx).unwrap();
    assert_eq!(preview.view(), Some("Preview"));
    assert!(preview.group("convert").is_some());
    assert!(preview.group("heading").is_none());
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    h.run(cx, doc(DocCommand::ToggleEdit));
    settle(cx);
    let edit = h.toolbar(cx).unwrap();
    assert_eq!(edit.view(), Some("Edit"));
    for cmd in [
        doc(DocCommand::Undo),
        doc(DocCommand::Redo),
        doc(DocCommand::Bold),
        doc(DocCommand::Italic),
        doc(DocCommand::Underline),
        doc(DocCommand::Strikethrough),
        doc(DocCommand::OpenFind),
    ] {
        assert!(edit.commands().contains(&cmd), "missing {cmd:?}");
    }
    assert!(edit.group("heading").is_some());
    assert!(edit.group("list").is_some());
    assert!(edit.group("paragraph").is_some());
    assert!(edit.group("table").is_none(), "no table in this doc");
    assert!(edit.group("convert").is_some());
    assert!(edit.is_on(doc(DocCommand::ClearHeading)));
    assert!(edit.is_on(doc(DocCommand::ClearList)));
    assert!(inspector_rows(&h, cx).is_empty());

    // Cycle Heading and Toggle List stay in ⌘K.
    let offered = h.offered(cx, tab);
    assert!(offered.contains(&doc(DocCommand::CycleHeading)));
    assert!(offered.contains(&doc(DocCommand::ToggleList)));
    h.assert_toolbar_agrees(cx);

    // Setting Heading 2 and toggling Bold update live active state.
    h.press_tool(cx, tab, doc(DocCommand::SetHeading(2)));
    cx.run_until_parked();
    let after = h.toolbar(cx).unwrap();
    assert!(after.is_on(doc(DocCommand::SetHeading(2))));
    assert!(!after.is_on(doc(DocCommand::ClearHeading)));

    h.press_tool(cx, tab, doc(DocCommand::ClearHeading));
    h.press_tool(cx, tab, doc(DocCommand::SetListKind(ListKind::Bullet)));
    cx.run_until_parked();
    let after = h.toolbar(cx).unwrap();
    assert!(after.is_on(doc(DocCommand::SetListKind(ListKind::Bullet))));
    assert!(!after.is_on(doc(DocCommand::ClearList)));
}

#[gpui::test]
fn table_clear_cell_is_grayed_out_outside_a_table_and_live_inside(cx: &mut TestAppContext) {
    let dir = folder("tb-doc-table", &[]);
    let path = dir.join("table.docx");
    crate::docx_edit::tests::write_body(
        &path,
        "<w:p><w:r><w:t>intro</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
        &[],
    );
    cx.executor().allow_parking();
    let h = open(cx, vec![path]);
    settle(cx);
    let tab = h.current(cx);
    h.run(cx, doc(DocCommand::ToggleEdit));
    settle(cx);

    let toolbar = h.toolbar(cx).unwrap();
    assert!(toolbar.group("table").is_some());
    assert_eq!(
        toolbar.reason(doc(DocCommand::ClearCell)).as_deref(),
        Some("Move the cursor into a table cell")
    );
    assert!(!h.offered(cx, tab).contains(&doc(DocCommand::ClearCell)));
    h.assert_toolbar_agrees(cx);

    h.press_tool(cx, tab, doc(DocCommand::NextCell));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx).unwrap().reason(doc(DocCommand::ClearCell)),
        None
    );
    assert!(h.offered(cx, tab).contains(&doc(DocCommand::ClearCell)));
}

#[gpui::test]
fn copy_only_document_hides_formatting_and_keeps_convert(cx: &mut TestAppContext) {
    let dir = folder("tb-doc-copyonly", &[]);
    let path = dir.join("links.docx");
    crate::docx_edit::tests::write_body(
        &path,
        "<w:p><w:r><w:t>text</w:t></w:r><w:hyperlink/></w:p>",
        &[],
    );
    cx.executor().allow_parking();
    let h = open(cx, vec![path]);
    settle(cx);
    h.run(cx, doc(DocCommand::ToggleEdit));
    settle(cx);

    let toolbar = h.toolbar(cx).unwrap();
    assert!(toolbar.group("heading").is_none());
    assert!(toolbar.group("list").is_none());
    assert!(toolbar.group("paragraph").is_none());
    assert!(toolbar.group("convert").is_some());
    for cmd in [
        doc(DocCommand::Bold),
        doc(DocCommand::Italic),
        doc(DocCommand::Underline),
        doc(DocCommand::Strikethrough),
    ] {
        assert!(!toolbar.commands().contains(&cmd), "hidden {cmd:?}");
    }
    h.assert_toolbar_agrees(cx);
}
