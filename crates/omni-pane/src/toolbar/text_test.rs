//! Text and code, JSON, Python, Markdown and HTML tabs (#714).

use gpui::{App, TestAppContext, VisualTestContext};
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
        [
            "Undo",
            "Redo",
            "Toggle Word Wrap",
            "Transform ▾",
            "Convert ▾"
        ]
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
            "Toggle Word Wrap",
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
            "Toggle Word Wrap",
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
    // #771: a scratch tab holds only the wrap control until its text is
    // recognized as JSON.
    let only_wrap = |h: &Harness, cx: &mut TestAppContext| {
        let toolbar = h.toolbar(cx).expect("the scratch toolbar");
        assert_eq!(
            toolbar.commands(),
            vec![Command::ToggleWordWrap],
            "only the wrap control"
        );
        assert!(
            toolbar.is_on(Command::ToggleWordWrap),
            "scratch starts wrapped"
        );
    };
    only_wrap(&h, cx);
    set(cx, "plain prose");
    only_wrap(&h, cx);
    h.assert_toolbar_agrees(cx);

    // Recognition brings the full JSON toolbar, wrap control and state
    // included.
    h.press_tool(cx, scratch, Command::ToggleWordWrap);
    set(cx, "  {\"b\": [2]}");
    let commands = h.toolbar(cx).unwrap().available();
    assert!(
        !h.toolbar(cx).unwrap().is_on(Command::ToggleWordWrap),
        "the scratch tab keeps its own wrap state"
    );
    for command in [
        Command::ToggleWordWrap,
        Command::FormatJson,
        Command::MinifyJson,
        Command::ValidateJson,
        Command::ShowJsonTree,
    ] {
        assert!(commands.contains(&command), "{command:?}");
    }
    h.assert_toolbar_agrees(cx);
}

/// #771: saving a scratch tab to a file keeps the tab's wrapping.
#[gpui::test]
fn saving_a_scratch_tab_keeps_its_wrapping(cx: &mut TestAppContext) {
    let dir = folder("tb-scratch-save", &[]);
    let h = open(cx, vec![dir.clone()]);
    h.run(cx, Command::NewTab);
    let scratch = h.current(cx);
    h.press_tool(cx, scratch, Command::ToggleWordWrap);
    assert!(!h.toolbar(cx).unwrap().is_on(Command::ToggleWordWrap));

    // The path commit Save As performs on success (state.mark_doc_saved,
    // exactly what write_editor calls) keeps the same tab.
    let target = dir.join("saved-notes.txt");
    std::fs::write(&target, "notes").unwrap();
    cx.update(|cx| {
        h.workspace.update(cx, |ws, _| {
            let omni_core::Resource::Editor(doc) = ws.state.tab(scratch).unwrap().resource else {
                panic!("scratch is an editor");
            };
            ws.state.mark_doc_saved(doc, target);
        });
    });
    assert!(
        !h.toolbar(cx).unwrap().is_on(Command::ToggleWordWrap),
        "saving keeps the tab's wrapping"
    );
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
            [
                "Undo",
                "Redo",
                "Toggle Word Wrap",
                "Transform ▾",
                "Convert ▾"
            ],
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

/// #733: the wrap control on a text tab, its per-tab state, and the promise
/// that toggling never touches the document.
#[gpui::test]
fn wrap_starts_on_and_toggles_its_own_tab_only(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-wrap", "log.txt", "b\na\n");
    let tab = h.current(cx);

    // Every editor tab starts wrapped: the tool is offered and on.
    let toolbar = h.toolbar(cx).unwrap();
    assert!(
        toolbar.available().contains(&Command::ToggleWordWrap),
        "the wrap tool is on the text toolbar"
    );
    assert!(toolbar.is_on(Command::ToggleWordWrap));
    h.assert_toolbar_agrees(cx);

    // A second tab on the same file keeps its own state.
    h.run(cx, Command::DuplicateTab);
    let tabs = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = h.workspace.read(cx);
            let mut tabs: Vec<_> = ws.state.tabs().keys().copied().collect();
            tabs.sort();
            tabs
        })
    };
    let [first, second] = tabs(cx)[..] else {
        panic!("two tabs after duplicating");
    };
    let other = if first == tab { second } else { first };
    let wrapped = |cx: &mut TestAppContext, tab: omni_core::Id| {
        cx.update(|cx| h.workspace.read(cx).tab_wrapped(tab))
    };
    assert!(wrapped(cx, other), "the duplicate starts wrapped");

    // Pressing the tool flips only its own tab, through the same command ⌘K
    // runs.
    h.press_tool(cx, tab, Command::ToggleWordWrap);
    assert!(!wrapped(cx, tab));
    assert!(wrapped(cx, other));
    assert!(
        !h.toolbar_of(cx, tab)
            .unwrap()
            .is_on(Command::ToggleWordWrap),
        "the toggle reports its off state"
    );
    assert!(
        h.toolbar_of(cx, other)
            .unwrap()
            .is_on(Command::ToggleWordWrap),
        "the other tab's toggle stays on"
    );
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn toggling_wrap_changes_no_text_dirty_undo_or_caret(cx: &mut TestAppContext) {
    let h = open_one(cx, "tb-wrap-safe", "a.txt", "b\na\n");
    let tab = h.current(cx);
    let doc = cx.update(
        |cx| match h.workspace.read(cx).state.tab(tab).unwrap().resource {
            omni_core::Resource::Editor(doc) => doc,
            _ => panic!("not an editor"),
        },
    );
    // Something to protect: an edit and a caret inside the second line.
    cx.update(|cx| {
        h.workspace.update(cx, |ws, _| {
            ws.buffers
                .apply_edit(doc, "b\na long line here\n".to_owned());
        });
    });
    let editor = |cx: &App| {
        let ws = h.workspace.read(cx);
        ws.views
            .get(&tab)
            .and_then(|view| view.as_editor())
            .cloned()
            .expect("an editor view")
    };
    let (before_text, before_cursor, before_range) = cx.update(|cx| {
        let input = editor(cx);
        (
            input.read(cx).value().to_string(),
            input.read(cx).cursor(),
            input.read(cx).selected_range(),
        )
    });
    let was_dirty = cx.update(|cx| h.workspace.read(cx).dirty(tab, cx));
    let could_undo = cx.update(|cx| {
        h.workspace
            .read(cx)
            .buffers
            .get(doc)
            .is_some_and(|b| b.can_undo())
    });

    h.press_tool(cx, tab, Command::ToggleWordWrap);
    cx.run_until_parked();

    let (after_text, after_cursor, after_range) = cx.update(|cx| {
        let input = editor(cx);
        (
            input.read(cx).value().to_string(),
            input.read(cx).cursor(),
            input.read(cx).selected_range(),
        )
    });
    assert_eq!(before_text, after_text, "no text change");
    assert_eq!(before_cursor, after_cursor, "the caret stays");
    assert_eq!(before_range, after_range, "the selection stays");
    assert_eq!(
        was_dirty,
        cx.update(|cx| h.workspace.read(cx).dirty(tab, cx)),
        "the edited flag is untouched"
    );
    assert_eq!(
        could_undo,
        cx.update(|cx| {
            h.workspace
                .read(cx)
                .buffers
                .get(doc)
                .is_some_and(|b| b.can_undo())
        }),
        "no undo step"
    );

    // A second toggle does not add anything either.
    h.press_tool(cx, tab, Command::ToggleWordWrap);
    assert_eq!(
        after_text,
        cx.update(|cx| editor(cx).read(cx).value().to_string())
    );
}
