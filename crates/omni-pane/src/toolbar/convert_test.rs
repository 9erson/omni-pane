//! The Convert menu (#716).

use gpui::TestAppContext;
use omni_core::tab_toolbar::{ControlKind, GroupRow, Section};

use super::Toolbar;
use super::test_support::ToolbarExt as _;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::presets_ui::preset_key;

/// The Convert menu's rows, `—` for a separator.
fn convert(toolbar: &Toolbar) -> Vec<String> {
    let Some(group) = toolbar.group("convert") else {
        return Vec::new();
    };
    group
        .rows()
        .iter()
        .map(|row| match row {
            GroupRow::Tool(tool) => tool.label.clone(),
            GroupRow::Separator => "—".into(),
        })
        .collect()
}

fn markdown(cx: &mut TestAppContext, tag: &str) -> Harness {
    let dir = folder(tag, &[("a.md", b"# One\n")]);
    open(cx, vec![dir.join("a.md")])
}

#[gpui::test]
fn convert_is_the_last_group_in_preview_and_edit(cx: &mut TestAppContext) {
    let h = markdown(cx, "cv-last");
    for command in [Command::PreviewMarkdown, Command::EditMarkdownSource] {
        h.run(cx, command);
        let toolbar = h.toolbar(cx).unwrap();
        let last = toolbar.controls.last().unwrap();
        assert_eq!(last.section, Section::Convert, "{command:?}");
        assert!(matches!(&last.kind, ControlKind::Group(group) if group.id == "convert"));
        assert_eq!(
            convert(&toolbar),
            [
                "Convert…",
                "Optimize / Compress…",
                "—",
                "Run Preset: Markdown to HTML"
            ]
        );
        h.assert_toolbar_agrees(cx);
    }
}

#[gpui::test]
fn it_lists_only_what_applies_and_hides_when_nothing_does(cx: &mut TestAppContext) {
    let dir = folder(
        "cv-none",
        &[("a.txt", b"a\n"), ("a.json", b"{}"), ("a.rs", b"\n")],
    );
    for name in ["a.txt", "a.json", "a.rs"] {
        let h = open(cx, vec![dir.join(name)]);
        let tab = h.current(cx);
        let toolbar = h.toolbar(cx).unwrap();
        let offered = h.offered(cx, tab);
        assert_eq!(
            toolbar.commands().contains(&Command::Convert),
            offered.contains(&Command::Convert),
            "{name}"
        );
        assert_eq!(
            toolbar.group("convert").is_some(),
            !convert(&toolbar).is_empty()
        );
        h.assert_toolbar_agrees(cx);
    }
}

#[gpui::test]
fn the_menu_acts_on_its_own_tab_not_the_explorers_selection(cx: &mut TestAppContext) {
    let dir = folder("cv-scope", &[("a.md", b"# One\n")]);
    let images = ["b.png", "c.png"].map(|name| dir.join(name));
    for image in &images {
        image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
            .save(image)
            .unwrap();
    }
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("a.md")]);
    let tab = h.current(cx);
    let alone = h.toolbar(cx).unwrap();
    h.run(cx, Command::Explorer);
    cx.update(|cx| {
        let explorer = h.workspace.read(cx).explorer.clone();
        explorer.update(cx, |files, cx| files.add_root(dir.clone(), cx));
    });
    cx.run_until_parked();
    let select = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let explorer = h.workspace.read(cx).explorer.clone();
            explorer.update(cx, |files, _| files.select_paths_for_test(&images));
        })
    };
    select(cx);
    assert!(h.offered(cx, tab).contains(&Command::BatchConvert));
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(convert(&toolbar), convert(&alone));

    let preset = Command::RunPreset(preset_key("markdown-html"));
    let preset = *toolbar
        .commands()
        .iter()
        .find(|command| matches!(command, Command::RunPreset(_)))
        .unwrap_or(&preset);
    select(cx);
    h.press_tool(cx, tab, preset);
    crate::command_offer_test::wait_until(cx, |_| dir.join("a.html").exists());
}

#[gpui::test]
fn the_inspector_leaves_presets_to_the_toolbar(cx: &mut TestAppContext) {
    let h = markdown(cx, "cv-inspector");
    let rows = |h: &Harness, cx: &mut TestAppContext| {
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.read(cx).inspector_transform_rows(window, cx)
            })
            .unwrap()
    };
    assert_eq!(rows(&h, cx), []);

    // Images also moved their presets to the toolbar (#721).
    let dir = folder("cv-image", &[]);
    image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]))
        .save(dir.join("a.png"))
        .unwrap();
    let h = open(cx, vec![dir.join("a.png")]);
    assert_eq!(rows(&h, cx), []);
    let convert = h
        .window
        .update(cx, |_, window, cx| {
            let ws = h.workspace.read(cx);
            ws.tab_toolbar(ws.state.current(), window, cx)
                .and_then(|t| t.group("convert").cloned())
        })
        .unwrap()
        .expect("image Convert menu");
    assert!(
        convert
            .tools()
            .any(|t| matches!(t.command, Command::RunPreset(_)))
    );
}
