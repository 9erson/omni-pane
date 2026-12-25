//! A snapshot beside the editor leaves the real document in charge of Save and Undo.
use crate::text_input::{DEFAULT_INDENT, SetText as _, fit_tabs};
use crate::{Workspace, commands::Command};
use gpui::{AnyElement, Context, Entity, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme,
    input::{Textarea, TextareaState},
};
use omni_core::{Id, Resource};
use std::rc::Rc;

pub(super) struct Snapshot {
    generation: Rc<()>,
    compare: bool,
    input: Option<Entity<TextareaState>>,
}

impl Workspace {
    pub(super) fn show_reading(&mut self, compare: bool, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let Resource::Editor(doc) = self.state.tabs()[&tab].resource else {
            return;
        };
        let Some(buffer) = self.buffers.get(doc) else {
            return;
        };
        let draft = buffer.text().to_owned();
        let saved = compare.then(|| buffer.saved().to_owned());
        let path = self.path(tab);
        let ext = if path.is_some_and(|p| p.file_name().is_some_and(|name| name == ".env")) {
            "env".to_owned()
        } else {
            path.and_then(|p| p.extension()?.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase()
        };
        let generation = Rc::new(());
        self.readings.insert(
            tab,
            Snapshot {
                generation: generation.clone(),
                compare,
                input: None,
            },
        );
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let mut output = if let Some(saved) = saved {
                omni_core::reading::compare(&saved, &draft)
            } else {
                omni_core::reading::read(&ext, &draft)
                    .unwrap_or_else(|e| format!("Cannot render this snapshot\n\n{e}"))
            };
            if output.len() > 2_000_000 {
                let mut end = 2_000_000;
                while !output.is_char_boundary(end) {
                    end -= 1
                }
                output.truncate(end);
                output.push_str("\n… snapshot truncated");
            }
            output
        });
        cx.spawn_in(w, async move |weak, cx| {
            let output = task.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                let Some(snapshot) = this.readings.get_mut(&tab) else {
                    return;
                };
                if !Rc::ptr_eq(&snapshot.generation, &generation) {
                    return;
                }
                snapshot.input = Some(cx.new(|cx| {
                    let mut input = TextareaState::new(w, cx);
                    input.set_text(output, w, cx);
                    fit_tabs(&mut input, DEFAULT_INDENT, cx);
                    input
                }));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn with_reading(
        &self,
        tab: Id,
        editor: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(snapshot) = self.readings.get(&tab) else {
            return editor;
        };
        if !self
            .views
            .get(&tab)
            .is_some_and(|v| v.as_editor().is_some())
        {
            return editor;
        }
        let compare = snapshot.compare;
        let title = if compare {
            "Saved ↔ Draft · Snapshot"
        } else {
            "Reading snapshot"
        };
        let mut side = div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(28.))
                    .child(div().flex_1().truncate().child(gpui::text!(title)))
                    .child(
                        div()
                            .id(("refresh-reading", tab))
                            .cursor_pointer()
                            .role(gpui::Role::Button)
                            .aria_label("Refresh")
                            .child("Refresh")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.activate(tab, w, cx);
                                this.run(
                                    if compare {
                                        Command::CompareSaved
                                    } else {
                                        Command::ReadingView
                                    },
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        div()
                            .id(("close-reading", tab))
                            .cursor_pointer()
                            .role(gpui::Role::Button)
                            .aria_label("Close")
                            .child("Close")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.activate(tab, w, cx);
                                this.run(Command::CloseReading, w, cx);
                            })),
                    ),
            );
        if let Some(input) = &snapshot.input {
            side = side.child(
                div().flex_1().min_h_0().child(
                    Textarea::new(input)
                        .aria_label(title)
                        .disabled(true)
                        .appearance(false)
                        .bordered(false)
                        .h(gpui::relative(1.)),
                ),
            );
        } else {
            side = side.child(gpui::text!("Preparing snapshot…"))
        }
        div()
            .flex()
            .size_full()
            .child(div().flex_1().min_w_0().h_full().child(editor))
            .child(side)
            .into_any_element()
    }
}
