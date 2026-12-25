//! Text and code, JSON, Python, Markdown and HTML tabs (#714).

use gpui::{TestAppContext, VisualTestContext};
use omni_core::Resource;
use omni_core::tab_toolbar::{ControlKind, GroupRow};

use super::Toolbar;
use super::test_support::ToolbarExt as _;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;

const LINES: [Command; 8] = [
    Command::SortLines,
    Command::DeduplicateLines,
    Command::TrimTrailingWhitespace,
    Command::Base64Encode,
    Command::Base64Decode,
    Command::UrlEncode,
    Command::UrlDecode,
    Command::ConvertTimestamp,
];

fn open_one(cx: &mut TestAppContext, tag: &str, name: &str, text: &str) -> Harness {
    let dir = folder(tag, &[(name, text.as_bytes())]);
    open(cx, vec![dir.join(name)])
}

fn text_of(h: &Harness, cx: &mut TestAppContext, tab: omni_core::Id) -> String {
    cx.update(|cx| {
        let workspace = h.workspace.read(cx);
        let Resource::Editor(doc) = workspace.state.tab(tab).unwrap().resource else {
            panic!("not an editor");
        };
        workspace.buffers.text(doc).unwrap().to_owned()
    })
}

/// Direct tools and groups in order, groups by name.
fn layout(toolbar: &Toolbar) -> Vec<String> {
    toolbar
        .controls
        .iter()
        .map(|control| match &control.kind {
            ControlKind::Tool(tool) => tool.label.clone(),
            ControlKind::Group(group) => format!("{} ▾", group.label),
            ControlKind::Style(style) => format!("{} ▾", style.label),
        })
        .collect()
}

fn transform(toolbar: &Toolbar) -> Vec<Command> {
    let group = toolbar.group("transform").expect("a Transform menu");
    group.tools().map(|tool| tool.command).collect()
}

#[gpui::test]
fn a_text_file_has_undo_redo_transform_and_save(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-text", "a.txt", "b\na\n");
    let tab = h.current(cx);
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(
        layout(&toolbar),
        ["Undo", "Redo", "Transform ▾", "Convert ▾"]
    );
    assert_eq!(transform(&toolbar), LINES);
    let save = toolbar.save.as_ref().unwrap();
    let ways: Vec<_> = save
        .menu
        .as_ref()
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    assert_eq!(ways, [Command::Save, Command::SaveAs]);
    assert!(toolbar.views.is_empty());
    h.assert_toolbar_agrees(cx);

    // A transform is one undo step, and the bar follows the draft.
    h.press_tool(cx, tab, Command::SortLines);
    assert_eq!(text_of(&h, cx, tab), "a\nb\n");
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(toolbar.reason(Command::Undo), None);
    assert_eq!(toolbar.reason(Command::Save), None);
    assert!(toolbar.reason(Command::Redo).is_some());
    h.press_tool(cx, tab, Command::Undo);
    assert_eq!(text_of(&h, cx, tab), "b\na\n");
    h.press_tool(cx, tab, Command::Redo);
    assert_eq!(text_of(&h, cx, tab), "a\nb\n");
    h.press_tool(cx, tab, Command::Save);
    assert!(
        h.toolbar(cx).unwrap().reason(Command::Save).is_some(),
        "saved"
    );
}

#[gpui::test]
fn nothing_to_do_is_grayed_out_with_a_reason(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-clean", "a.txt", "a\n");
    let toolbar = h.toolbar(cx).unwrap();
    for (command, reason) in [
        (Command::Undo, "Nothing to undo"),
        (Command::Redo, "Nothing to redo"),
        (Command::Save, "No unsaved changes"),
    ] {
        assert_eq!(toolbar.reason(command).as_deref(), Some(reason));
    }
    assert!(!toolbar.save.as_ref().unwrap().save.is_available());
    assert_eq!(
        toolbar.reason(Command::SaveAs),
        None,
        "a copy needs no edit"
    );
}

#[gpui::test]
fn python_and_json_keep_their_tools_before_the_groups(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-python", "a.py", "print(1)\n");
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(
        layout(&toolbar),
        [
            "Undo",
            "Redo",
            "Run Python Script",
            "Transform ▾",
            "Convert ▾"
        ]
    );
    h.assert_toolbar_agrees(cx);

    let h = open_one(cx, "tb-stub", "a.pyi", "x: int\n");
    let toolbar = h.toolbar(cx).unwrap();
    assert!(!toolbar.commands().contains(&Command::RunPythonScript));

    let h = open_one(cx, "tb-json", "a.json", "{\"b\":1}");
    let tab = h.current(cx);
    let toolbar = h.toolbar(cx).unwrap();
    assert_eq!(
        layout(&toolbar),
        [
            "Undo",
            "Redo",
            "Format JSON",
            "Minify JSON",
            "Validate JSON",
            "Show JSON Tree",
            "Transform ▾",
            "Convert ▾"
        ]
    );
    assert_eq!(transform(&toolbar).last(), Some(&Command::CheckSchema));
    h.assert_toolbar_agrees(cx);

    // The Tree button turns the tree on, then off.
    assert!(!toolbar.is_on(Command::ShowJsonTree));
    h.press_tool(cx, tab, Command::ShowJsonTree);
    assert!(h.toolbar(cx).unwrap().is_on(Command::EditJsonSource));
    h.press_tool(cx, tab, Command::EditJsonSource);
    assert!(!h.toolbar(cx).unwrap().is_on(Command::ShowJsonTree));
}

#[gpui::test]
fn a_json_name_is_not_needed_only_for_scratch_tabs(cx: &mut TestAppContext) {
    // The extension is the truth for a saved file.
    let h = open_one(cx, "tb-looks", "a.txt", "[1, 2]");
    assert!(
        !h.toolbar(cx)
            .unwrap()
            .commands()
            .contains(&Command::FormatJson)
    );

    h.run(cx, Command::NewTab);
    let scratch = h.current(cx);
    let set = |cx: &mut TestAppContext, text: &str| {
        cx.update(|cx| {
            h.workspace.update(cx, |workspace, _| {
                let Resource::Editor(doc) = workspace.state.tab(scratch).unwrap().resource else {
                    panic!("scratch is an editor");
                };
                workspace.buffers.apply_edit(doc, text.to_owned());
            })
        });
    };
    assert!(h.toolbar(cx).is_none(), "an empty scratch tab is bare");
    set(cx, "plain prose");
    assert!(h.toolbar(cx).is_none());
    set(cx, "  {\"b\": [2]}");
    let commands = h.toolbar(cx).unwrap().available();
    for command in [
        Command::FormatJson,
        Command::MinifyJson,
        Command::ValidateJson,
        Command::ShowJsonTree,
    ] {
        assert!(commands.contains(&command), "{command:?}");
    }
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn markdown_and_html_edit_with_the_same_groups(cx: &mut TestAppContext) {
    for (name, text, edit, split, outline) in [
        (
            "a.md",
            "# One\n\ntext\n",
            Command::EditMarkdownSource,
            Command::SplitMarkdown,
            Command::ToggleMarkdownOutline,
        ),
        (
            "a.html",
            "<h1>One</h1>",
            Command::EditHtmlSource,
            Command::SplitHtml,
            Command::ToggleHtmlOutline,
        ),
    ] {
        let h = open_one(cx, "tb-pages", name, text);
        let toolbar = h.toolbar(cx).unwrap();
        assert_eq!(toolbar.view(), Some("Preview"), "{name}");
        assert!(toolbar.group("transform").is_none(), "{name} in Preview");
        assert!(toolbar.save.is_none(), "{name} in Preview");

        h.run(cx, edit);
        let toolbar = h.toolbar(cx).unwrap();
        assert_eq!(toolbar.view(), Some("Edit"));
        assert_eq!(
            layout(&toolbar),
            ["Undo", "Redo", "Transform ▾", "Convert ▾"],
            "{name}"
        );
        let formats = transform(&toolbar).contains(&Command::FormatHtml);
        assert_eq!(formats, name == "a.html");
        assert!(toolbar.save.is_some());
        h.assert_toolbar_agrees(cx);

        h.run(cx, split);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        let toolbar = h.toolbar(cx).unwrap();
        assert_eq!(toolbar.view(), Some("Split"));
        assert!(toolbar.commands().contains(&outline), "{name}");
        assert!(!toolbar.is_on(outline));
        h.run(cx, outline);
        assert!(h.toolbar(cx).unwrap().is_on(outline), "{name}");
        h.assert_toolbar_agrees(cx);
    }
}

#[gpui::test]
fn a_draft_can_be_undone_and_saved_from_preview(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-draft", "a.md", "b\na\n");
    let tab = h.current(cx);
    h.run(cx, Command::EditMarkdownSource);
    h.press_tool(cx, tab, Command::SortLines);
    h.run(cx, Command::PreviewMarkdown);
    let toolbar = h.toolbar(cx).unwrap();
    assert!(toolbar.group("transform").is_none());
    assert_eq!(toolbar.reason(Command::Save), None);
    let tab = h.current(cx);
    h.press_tool(cx, tab, Command::Undo);
    assert_eq!(text_of(&h, cx, tab), "b\na\n");
}

/// Click the middle of the element drawn with `selector`.
fn click(h: &Harness, cx: &mut TestAppContext, selector: String) {
    let mut cx = VisualTestContext::from_window(h.window.into(), cx);
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(Box::leak(selector.clone().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn a_click_in_a_background_pane_acts_on_that_panes_tab(cx: &mut TestAppContext) {
    let dir = folder("tb-panes", &[("a.txt", b"b\na\n"), ("c.txt", b"d\nc\n")]);
    let h = open(cx, vec![dir.join("a.txt")]);
    let behind = h.current(cx);
    h.press_tool(cx, behind, Command::SortLines);
    h.run(cx, Command::SplitRight);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                workspace.open_paths(vec![dir.join("c.txt")], window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let front = h.current(cx);
    assert_ne!(behind, front);
    h.press_tool(cx, front, Command::SortLines);

    click(&h, cx, format!("toolbar-Undo-{behind}"));
    assert_eq!(text_of(&h, cx, behind), "b\na\n");
    assert_eq!(
        text_of(&h, cx, front),
        "c\nd\n",
        "the other tab is untouched"
    );
    assert_eq!(h.current(cx), behind, "its pane is the active one");
}

#[gpui::test]
fn an_unavailable_button_does_nothing(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-dead", "a.txt", "a\n");
    let tab = h.current(cx);
    click(&h, cx, format!("toolbar-Undo-{tab}"));
    assert_eq!(text_of(&h, cx, tab), "a\n");
}

#[gpui::test]
fn menus_show_the_current_shortcut(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-keys", "a.txt", "a\n");
    let toolbar = h.toolbar(cx).unwrap();
    let undo = toolbar.tools()[0].clone();
    let save = toolbar.save.as_ref().unwrap().menu.clone().unwrap();
    h.window
        .update(cx, |_, window, _| {
            assert_eq!(
                super::view::describe(&undo, window),
                "Undo (⌘Z) · Nothing to undo"
            );
            let menu = save.menu(&mut |command| super::view::shortcut(command, window));
            let first = menu.items().next().unwrap();
            assert_eq!(first.shortcut.as_deref(), Some("⌘S"));
            assert_eq!(first.title(), "Save — No unsaved changes");
        })
        .unwrap();
}

#[gpui::test]
fn separators_divide_the_transform_menu(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-rows", "a.txt", "a\n");
    let toolbar = h.toolbar(cx).unwrap();
    let rows = toolbar.group("transform").unwrap().rows();
    assert_eq!(
        rows.iter().filter(|r| **r == GroupRow::Separator).count(),
        2
    );
    assert_ne!(rows.last(), Some(&GroupRow::Separator));
}
