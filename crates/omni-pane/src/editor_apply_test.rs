//! Windowed test for the one apply function (issue #56): the same
//! un-recreated editor view flips Python → non-Python → Python through
//! `apply_language` — the exact function Save As drives — with the
//! completion provider attaching and detaching and text, cursor and undo
//! state untouched.

use gpui::{
    Context, Entity, IntoElement, ParentElement, Render, TestAppContext, Window, div, prelude::*,
};
use gpui_component::input::{Input, InputState};

use crate::{Preferences, commands, editor};

struct Shell(Entity<InputState>);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(Input::new(&self.0))
    }
}

#[gpui::test]
fn apply_language_flips_a_view_in_place(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        commands::install(cx);
    });
    let window = cx.add_window(|window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).code_editor("python"));
        Shell(input)
    });
    window.update(cx, |shell, w, cx| {
        let view = shell.0.clone();
        let entity_id = view.entity_id();
        let text = "def abc():\n    pass\n";

        // Construction path: python applies the provider.
        editor::apply_language(&view, "python", cx);
        assert!(
            view.read(cx).lsp.completion_provider.is_some(),
            "python attaches the completion provider"
        );
        view.update(cx, |input, cx| {
            input.set_value(text, w, cx);
        });
        let cursor_before = view.read(cx).cursor_position();

        // Flip to non-Python on the SAME view: provider detaches, text and
        // cursor survive.
        editor::apply_language(&view, "markdown", cx);
        assert!(
            view.read(cx).lsp.completion_provider.is_none(),
            "non-Python detaches the provider"
        );
        assert_eq!(view.entity_id(), entity_id, "no view recreation");
        assert_eq!(view.read(cx).value().to_string(), text);
        assert_eq!(view.read(cx).cursor_position(), cursor_before);

        // Flip back: the provider re-attaches on the same view.
        editor::apply_language(&view, "python", cx);
        assert!(view.read(cx).lsp.completion_provider.is_some());
        assert_eq!(view.read(cx).value().to_string(), text);
        assert_eq!(view.entity_id(), entity_id);
    });
}
