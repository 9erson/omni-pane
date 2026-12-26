//! Windowed test for the one apply function (issue #56): the same
//! un-recreated editor view flips Python → non-Python → Python through
//! `apply_language` — the exact function Save As drives — with the
//! completion provider attaching and detaching while the text and the
//! cursor stay untouched (undo history is the component's edit path and
//! is not asserted here).

use crate::text_input::SetText as _;
use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, TestAppContext, Window, div,
};
use gpui_component::input::{Editor, EditorState};
use std::cell::Cell;
use std::rc::Rc;

use crate::{Preferences, commands, editor};

struct Shell(Entity<EditorState>);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(Editor::new(&self.0))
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
        let input = cx.new(|cx| EditorState::new(window, cx).language("python"));
        Shell(input)
    });
    let _ = window.update(cx, |shell, w, cx| {
        let view = shell.0.clone();
        let entity_id = view.entity_id();
        let text = "def abc():\n    pass\n";

        // Construction path: python applies the provider.
        editor::apply_language(&view, "python", cx);
        assert!(
            view.read(cx).lsp().completion_provider.is_some(),
            "python attaches the completion provider"
        );
        view.update(cx, |input, cx| {
            input.set_text(text, w, cx);
        });
        let cursor_before = view.read(cx).cursor_position();

        // Flip to non-Python on the SAME view: provider detaches, text and
        // cursor survive.
        editor::apply_language(&view, "markdown", cx);
        assert!(
            view.read(cx).lsp().completion_provider.is_none(),
            "non-Python detaches the provider"
        );
        assert_eq!(view.entity_id(), entity_id, "no view recreation");
        assert_eq!(view.read(cx).value().to_string(), text);
        assert_eq!(view.read(cx).cursor_position(), cursor_before);

        // Flip back: the provider re-attaches on the same view.
        editor::apply_language(&view, "python", cx);
        assert!(view.read(cx).lsp().completion_provider.is_some());
        assert_eq!(view.read(cx).value().to_string(), text);
        assert_eq!(view.entity_id(), entity_id);
    });
}

/// The provider's results resume from the executor rather than completing
/// inline: the continuation only runs after the executor gets a cycle, and
/// it yields a non-empty response for a seeded identifier.
#[gpui::test]
fn provider_results_resume_from_the_executor(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let ran = Rc::new(Cell::new(false));
    let window = cx.add_window(|window, cx| {
        let input = cx.new(|cx| EditorState::new(window, cx).language("python"));
        Shell(input)
    });
    {
        let ran_in_task = ran.clone();
        window
            .update(cx, |shell, window, cx| {
                shell.0.update(cx, |input, cx| {
                    input.set_text("def f():\n    passwords\npassword", window, cx);
                    let provider = crate::completions::provider();
                    let rope = ropey::Rope::from("def f():\n    passwords\npassword");
                    let task = provider.completions(
                        &rope,
                        rope.len(),
                        lsp_types::CompletionContext {
                            trigger_kind: lsp_types::CompletionTriggerKind::INVOKED,
                            trigger_character: None,
                        },
                        window,
                        cx,
                    );
                    cx.spawn(async move |_, cx| {
                        let response = task.await.expect("provider task completes with Ok");
                        ran_in_task.set(true);
                        let lsp_types::CompletionResponse::Array(items) = response else {
                            panic!("expected an array response");
                        };
                        assert!(!items.is_empty(), "the seeded identifier completes");
                        assert!(
                            items.iter().any(|i| i.label == "passwords"),
                            "the query completes to the sibling identifier"
                        );
                        let _ = cx;
                    })
                    .detach();
                    // Synchronously after the call the continuation has
                    // not run: the result is not produced inline in the
                    // component's call frame.
                    assert!(
                        !ran.get(),
                        "the result must not complete inline at call time"
                    );
                });
            })
            .unwrap();
    }
    assert!(!ran.get(), "still not run before the executor gets a cycle");
    cx.run_until_parked();
    assert!(ran.get(), "the continuation ran from the executor");
}
