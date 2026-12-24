//! Windowed GPUI test for batch undo on multi-cell paste (#527). Seam: a
//! real `Workspace` window; a 50×5 TSV paste goes through the same
//! `SheetAction::Paste` / `ConfirmPaste` flow the toolbar buttons run and
//! must land as exactly one undo entry, with one ⌘Z restoring the whole
//! block.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;
type RootHandle = gpui::WindowHandle<gpui_component::Root>;

fn workspace_window(
    cx: &mut TestAppContext,
    tag: &'static str,
    contents: &[u8],
) -> (RootHandle, PathBuf, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!(
        "omni-sheet-batch-paste-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(tag);
    std::fs::write(&path, contents).unwrap();
    let path = path.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, path, workspace)
}

fn sheet_view(
    cx: &TestAppContext,
    workspace: &Entity<Workspace>,
) -> Entity<crate::xlsx::SheetView> {
    let id = cx.update(|cx| workspace.read(cx).state.current());
    cx.update(|cx| {
        workspace.read(cx).views[&id]
            .as_sheet()
            .expect("sheet view")
            .clone()
    })
}

fn run(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    command: crate::commands::Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.run(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// A 50×5 TSV block of `p<r>-<c>` values.
fn big_tsv() -> String {
    (0..50)
        .map(|r| {
            (0..5)
                .map(|c| format!("p{r}-{c}"))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[gpui::test]
fn fifty_by_five_paste_is_one_undo_entry(cx: &mut TestAppContext) {
    // 60 rows × 6 columns so the paste fits inside the visible grid.
    let mut csv = String::from("a,b,c,d,e,f\n");
    for r in 0..59 {
        let row = (0..6)
            .map(|c| format!("r{r}c{c}"))
            .collect::<Vec<_>>()
            .join(",");
        csv.push_str(&row);
        csv.push('\n');
    }
    let (window, _path, workspace) = workspace_window(cx, "paste.csv", csv.as_bytes());
    let sheet = sheet_view(cx, &workspace);

    // Select the paste target (visual row 1, column 0) as the arrows would.
    run(
        cx,
        &window,
        &workspace,
        crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Sheet(
            crate::viewer_commands::SheetCommand::MoveSelection(1, 0),
        )),
    );

    // Put the block on the clipboard and run the paste-confirm flow.
    window
        .update(cx, |_, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(big_tsv()));
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_paste_flow_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
        1,
        "the 50×5 paste lands as exactly one undo entry"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "p0-0",
        "the block is applied"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(50, 4)),
        "p49-4",
        "the block spans the full 50×5 range"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(50, 5)),
        "r49c5",
        "the column past the block is untouched"
    );

    // One undo restores the entire pre-paste state.
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
        0,
        "one ⌘Z consumed the whole batch"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "r0c0",
        "the pre-paste value is back"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(50, 4)),
        "r49c4",
        "the whole block reverted in one step"
    );
}
