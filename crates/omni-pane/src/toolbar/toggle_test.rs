//! Toggle Toolbar and its remembered setting (#717).

use gpui::{TestAppContext, VisualTestContext};
use omni_core::Settings;

use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::{Preferences, clear_test_settings_file, set_test_settings_file};

fn drawn(h: &Harness, cx: &mut TestAppContext) -> bool {
    let tab = h.current(cx);
    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let selector = format!("tab-toolbar-{tab}");
    visual
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .is_some()
}

#[gpui::test]
fn the_choice_reaches_every_window_and_is_remembered(cx: &mut TestAppContext) {
    let dir = folder("tb-toggle", &[("a.md", b"# One\n"), ("b.txt", b"b\n")]);
    let settings = dir.join("settings.toml");
    set_test_settings_file(settings.clone());
    let a = open(cx, vec![dir.join("a.md")]);
    let b = open(cx, vec![dir.join("b.txt")]);
    assert!(drawn(&a, cx) && drawn(&b, cx), "shown by default");

    a.run(cx, Command::ToggleToolbar);
    assert!(!drawn(&a, cx) && !drawn(&b, cx));
    let saved = || Settings::parse(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert!(!saved().show_toolbar);

    // Its commands are still offered, the view switch's among them.
    let tab = a.current(cx);
    a.run(cx, Command::EditMarkdownSource);
    let offered = a.offered(cx, tab);
    for command in [
        Command::ToggleToolbar,
        Command::PreviewMarkdown,
        Command::SplitMarkdown,
        Command::SortLines,
        Command::Undo,
        Command::Save,
    ] {
        assert!(offered.contains(&command), "{command:?}");
    }
    assert!(
        !offered.contains(&Command::FocusToolbar),
        "nothing to focus"
    );

    // A window opened after a restart reads the saved choice.
    let c = open(cx, vec![dir.join("b.txt")]);
    cx.update(|cx| cx.set_global(Preferences(saved())));
    cx.run_until_parked();
    assert!(!drawn(&c, cx));

    b.run(cx, Command::ToggleToolbar);
    assert!(drawn(&a, cx) && drawn(&b, cx) && drawn(&c, cx));
    assert!(saved().show_toolbar);
    clear_test_settings_file();
}

#[gpui::test]
fn zen_hides_it_only_for_a_single_tab_whatever_the_setting(cx: &mut TestAppContext) {
    let dir = folder("tb-zen", &[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
    set_test_settings_file(dir.join("settings.toml"));
    let h = open(cx, vec![dir.join("a.txt")]);
    h.run(cx, Command::Zen);
    assert!(!drawn(&h, cx), "one tab");
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                workspace.open_paths(vec![dir.join("b.txt")], window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(drawn(&h, cx), "two tabs");
    h.run(cx, Command::ToggleToolbar);
    assert!(!drawn(&h, cx), "hidden everywhere");
    h.run(cx, Command::Zen);
    assert!(!drawn(&h, cx), "leaving Zen does not bring it back");
    clear_test_settings_file();
}
