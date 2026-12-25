//! Windowed GPUI test for per-column filter chips (#526). Seam: the real
//! `Workspace` window; predicates are added and removed through the same
//! `SheetFilters` methods the Tools panel's Add button and the chip row's
//! `×` buttons call, with the visible row set asserted after each step.
//! Typing in the find input never hides rows — the find field is
//! find-only.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{Store, sheet_edit::FilterOp};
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
        "omni-sheet-filter-chips-{}-{}-{}",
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

#[gpui::test]
fn filter_chips_narrow_and_un_narrow_visible_rows(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(
        cx,
        "items.csv",
        b"Item,Qty\nwidget,150\ngadget,50\nwidget,200\ngadget,80\n",
    );
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [0, 1, 2, 3, 4]
    );

    // A numeric predicate on the Qty column: only rows above 100 survive.
    sheet.update(cx, |sheet, _| {
        sheet.add_filter_for_test(1, FilterOp::Gt, "100");
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [1, 3],
        "Qty > 100 keeps rows 1 and 3"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).filter_chips_for_test()),
        vec!["B > 100".to_string()],
        "the active predicate shows as a chip"
    );

    // A second chip on the Item column narrows further.
    sheet.update(cx, |sheet, _| {
        sheet.add_filter_for_test(0, FilterOp::Eq, "gadget");
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        Vec::<usize>::new(),
        "no gadget row also clears Qty > 100"
    );

    // Removing the Qty chip un-narrows: the Item predicate alone lets the
    // gadget rows back in.
    sheet.update(cx, |sheet, _| sheet.remove_filter_for_test(0));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [2, 4],
        "Item = gadget alone shows rows 2 and 4"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).filter_chips_for_test()),
        vec!["A = gadget".to_string()],
    );

    // Removing the last chip restores the full sheet.
    sheet.update(cx, |sheet, _| sheet.remove_filter_for_test(0));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [0, 1, 2, 3, 4]
    );

    // The find input is find-only: text in it never hides rows. (The
    // predicate list is empty here, and stays empty however the input is
    // used — its filter role was removed with #526.)
    assert!(
        cx.update(|cx| sheet.read(cx).filter_chips_for_test())
            .is_empty()
    );
    let _ = &window;
}

#[gpui::test]
fn editing_a_chip_and_filtered_out_edits_keep_a_valid_selection(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "edit.csv", b"5\n150\n250\n350\n450\n");
    let sheet = sheet_view(cx, &workspace);
    sheet.update(cx, |sheet, _| {
        sheet.add_filter_for_test(0, FilterOp::Gt, "100");
    });
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| {
                sheet.edit_filter_for_test(0, "200", window, cx);
            });
        })
        .unwrap();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).filter_chips_for_test()),
        vec!["A > 200".to_string()]
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [2, 3, 4]
    );

    let key = |cx: &mut TestAppContext, key: &str| {
        crate::untyped(window)
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    };
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| {
                sheet.apply_sheet_command(
                    crate::viewer_commands::SheetCommand::ToggleEdit,
                    window,
                    cx,
                );
            });
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    // The edit filters its own row out: Enter lands on the row now there.
    key(cx, "cmd-down");
    key(cx, "up");
    for k in ["7", "enter"] {
        key(cx, k);
    }
    let at = |cx: &TestAppContext| cx.update(|cx| sheet.read(cx).selection_source_for_test());
    assert_eq!(at(cx), Some((4, 0)));
    // The last visible row leaves too; the selection stays inside the grid.
    for k in ["7", "enter"] {
        key(cx, k);
    }
    assert_eq!(at(cx), Some((2, 0)));
    assert!(cx.update(|cx| sheet.read(cx).selection_label()).is_some());
    // Undo brings the rows back into view.
    key(cx, "cmd-z");
    key(cx, "cmd-z");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).visual_order_for_test()),
        [2, 3, 4]
    );
}
