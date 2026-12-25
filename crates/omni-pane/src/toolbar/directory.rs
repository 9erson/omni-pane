//! Directory tabs (#718).

use gpui_kit_assets::IconName;

use super::{ToolbarDecl, tool};
use crate::commands::Command;

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    tools: &[
        tool(Command::BatchConvert, IconName::ArrowRightLeft),
        tool(Command::BatchOptimize, IconName::Minimize2),
    ],
    convert: Some(&[]),
    ..ToolbarDecl::NONE
};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui::TestAppContext;

    use super::super::test_support::ToolbarExt as _;
    use crate::command_offer_test::{Harness, folder, open};
    use crate::commands::{Command, Overlay};

    fn dir_harness(cx: &mut TestAppContext, tag: &str) -> (Harness, PathBuf) {
        let dir = folder(
            tag,
            &[
                ("a.md", b"# One\n"),
                ("b.md", b"# Two\n"),
                ("x.xyz", b"opaque"),
                ("y.xyz", b"opaque"),
            ],
        );
        for name in ["a.png", "b.png", "c.png"] {
            image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
                .save(dir.join(name))
                .unwrap();
        }
        let h = open(cx, vec![]);
        let root = dir.clone();
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |ws, cx| {
                    ws.open_path(root, false, window, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
        (h, dir)
    }

    fn select_in_tab(h: &Harness, cx: &mut TestAppContext, paths: &[PathBuf]) {
        cx.update(|cx| {
            let ws = h.workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab")
                .clone();
            files.update(cx, |files, cx| {
                files.select_paths_for_test(paths);
                cx.emit(crate::files::FileEvent::Selected);
            });
        });
        cx.run_until_parked();
    }

    fn inspector_rows(h: &Harness, cx: &mut TestAppContext) -> Vec<(String, Command)> {
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.read(cx).inspector_transform_rows(window, cx)
            })
            .unwrap()
    }

    #[gpui::test]
    fn toolbar_appears_only_at_two_selected_files_with_an_action(cx: &mut TestAppContext) {
        let (h, dir) = dir_harness(cx, "dir-tb-count");
        assert!(h.toolbar(cx).is_none());

        select_in_tab(&h, cx, &[dir.join("a.png")]);
        assert!(h.toolbar(cx).is_none());

        select_in_tab(&h, cx, &[dir.join("x.xyz"), dir.join("y.xyz")]);
        assert!(h.toolbar(cx).is_none());

        let (selected_before, scroll_before) = cx.update(|cx| {
            let ws = h.workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab");
            let files = files.read(cx);
            (files.selected_paths(), files.scroll_offset_for_test())
        });
        select_in_tab(&h, cx, &[dir.join("a.png"), dir.join("b.png")]);
        let toolbar = h.toolbar(cx).expect("toolbar for two images");
        assert!(toolbar.available().contains(&Command::BatchConvert));
        assert!(toolbar.available().contains(&Command::BatchOptimize));
        assert!(toolbar.group("convert").is_some());
        assert!(
            toolbar
                .group("convert")
                .unwrap()
                .rows()
                .iter()
                .any(|row| matches!(row, omni_core::tab_toolbar::GroupRow::Tool(tool) if tool.label == "Run Pipeline: Web Photos ZIP"))
        );
        h.assert_toolbar_agrees(cx);
        let (selected_after, scroll_after) = cx.update(|cx| {
            let ws = h.workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab");
            let files = files.read(cx);
            (files.selected_paths(), files.scroll_offset_for_test())
        });
        assert_ne!(selected_before, selected_after);
        assert_eq!(selected_after, vec![dir.join("a.png"), dir.join("b.png")]);
        assert_eq!(scroll_after, scroll_before);

        // One accepted image + one unsupported file still lists pipelines that accept any file.
        select_in_tab(&h, cx, &[dir.join("a.png"), dir.join("x.xyz")]);
        let toolbar = h.toolbar(cx).expect("toolbar for png + xyz");
        assert!(
            toolbar
                .group("convert")
                .unwrap()
                .rows()
                .iter()
                .any(|row| matches!(row, omni_core::tab_toolbar::GroupRow::Tool(tool) if tool.label == "Run Pipeline: Web Photos ZIP"))
        );

        select_in_tab(&h, cx, &[dir.join("a.png")]);
        assert!(h.toolbar(cx).is_none());
    }

    #[gpui::test]
    fn toolbar_uses_tab_selection_not_explorer_and_clears_inspector(cx: &mut TestAppContext) {
        let (h, dir) = dir_harness(cx, "dir-tb-scope");
        let tab = h.current(cx);
        let tab_paths = vec![dir.join("a.md"), dir.join("x.xyz")];
        let explorer_paths = vec![dir.join("b.png"), dir.join("c.png")];

        h.run(cx, Command::Explorer);
        cx.update(|cx| {
            let explorer = h.workspace.read(cx).explorer.clone();
            explorer.update(cx, |files, cx| files.add_root(dir.clone(), cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let explorer = h.workspace.read(cx).explorer.clone();
            explorer.update(cx, |files, _| files.select_paths_for_test(&explorer_paths));
        });

        select_in_tab(&h, cx, &tab_paths);
        let toolbar = h.toolbar(cx).expect("toolbar for md + xyz");
        assert!(toolbar.available().contains(&Command::BatchConvert));
        assert!(toolbar.available().contains(&Command::BatchOptimize));
        // Explorer's PNG selection must not leak image-only actions or pipelines into the tab toolbar.
        assert!(!toolbar.commands().contains(&Command::WatermarkImage));
        assert!(!toolbar.commands().contains(&Command::GenerateThumbnail));
        assert!(!toolbar.commands().contains(&Command::CreateContactSheet));
        assert!(
            !toolbar
                .group("convert")
                .unwrap()
                .rows()
                .iter()
                .any(|row| matches!(row, omni_core::tab_toolbar::GroupRow::Tool(tool) if tool.label == "Run Pipeline: Web Photos ZIP"))
        );
        assert!(
            toolbar
                .group("convert")
                .unwrap()
                .rows()
                .iter()
                .any(|row| matches!(row, omni_core::tab_toolbar::GroupRow::Tool(tool) if tool.label == "Run Preset: Markdown to HTML"))
        );
        assert!(inspector_rows(&h, cx).is_empty());

        // Pressing Batch Convert acts on the directory tab's selection, not the Explorer's.
        h.press_tool(cx, tab, Command::BatchConvert);
        cx.update(|cx| {
            let Some(Overlay::Convert(sheet)) = h.workspace.read(cx).overlay() else {
                panic!("batch convert sheet did not open");
            };
            let batch = sheet.batch.as_ref().expect("batch mode");
            assert_eq!(batch.plan.items.len(), 2);
            assert!(
                batch
                    .plan
                    .items
                    .iter()
                    .any(|item| item.source.ends_with("a.md"))
            );
            assert!(
                batch
                    .plan
                    .items
                    .iter()
                    .any(|item| item.source.ends_with("x.xyz"))
            );
        });
        assert!(h.offered(cx, tab).contains(&Command::BatchConvert));

        // Explorer multi-selection with a non-directory tab also leaves Inspector empty.
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |ws, cx| {
                    ws.open_path(dir.join("a.md"), false, window, cx);
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(inspector_rows(&h, cx).is_empty());
    }
}
