//! The Inspector's media actions and Keywords editor, shared by the image
//! and PDF viewers. Keyword edits are a draft held by the view, so they
//! count as unsaved content until an explicit Save or safe copy.

use crate::commands::Command;
use crate::surface_a11y::OnPress as _;
use crate::text_input::SetText as _;
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, Entity, IntoElement, Subscription,
    Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Selectable, Sizable,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use omni_core::keywords::KeywordDraft;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct KeywordState {
    pub(crate) draft: KeywordDraft,
    input: Option<(Entity<InputState>, Subscription)>,
    /// Why the last add was refused.
    pub(crate) message: Option<String>,
    /// The window the editor lives in, for reloads after a save.
    pub(crate) window: Option<AnyWindowHandle>,
}

pub(crate) trait KeywordHost: Sized + 'static {
    fn keyword_state(&mut self) -> &mut KeywordState;

    fn add_keyword(&mut self, keyword: &str, cx: &mut Context<Self>) -> bool {
        let state = self.keyword_state();
        let added = state.draft.add(keyword);
        state.message = added.err().map(str::to_owned);
        cx.notify();
        added.is_ok()
    }

    fn remove_keyword(&mut self, index: usize, cx: &mut Context<Self>) {
        let state = self.keyword_state();
        state.draft.remove(index);
        state.message = None;
        cx.notify();
    }
}

/// The add field, created on first use; Return adds the typed keyword.
pub(crate) fn keyword_input<V: KeywordHost>(
    view: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<InputState> {
    view.keyword_state().window = Some(window.window_handle());
    if let Some((input, _)) = &view.keyword_state().input {
        return input.clone();
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Add keyword ↩"));
    let subscription = cx.subscribe_in(&input, window, |view, input, event, window, cx| {
        if matches!(event, InputEvent::PressEnter { .. }) {
            let typed = input.read(cx).value().to_string();
            if view.add_keyword(&typed, cx) {
                input.update(cx, |input, cx| input.set_text("", window, cx));
            }
        }
    });
    view.keyword_state().input = Some((input.clone(), subscription));
    input
}

pub(crate) struct KeywordList {
    pub(crate) words: Vec<String>,
    pub(crate) input: Entity<InputState>,
    pub(crate) remove: Rc<dyn Fn(usize, &mut App)>,
    pub(crate) message: Option<String>,
    pub(crate) dirty: bool,
}

pub(crate) fn keyword_list<V: KeywordHost>(
    view: &Entity<V>,
    window: &mut Window,
    cx: &mut App,
) -> KeywordList {
    let input = view.update(cx, |view, cx| keyword_input(view, window, cx));
    let host = view.clone();
    let (words, message, dirty) = view.update(cx, |view, _| {
        let state = view.keyword_state();
        (
            state.draft.list().to_vec(),
            state.message.clone(),
            state.draft.is_dirty(),
        )
    });
    KeywordList {
        words,
        input,
        message,
        dirty,
        remove: Rc::new(move |index, cx| {
            host.update(cx, |view, cx| view.remove_keyword(index, cx));
        }),
    }
}

pub(crate) struct InspectorPart {
    pub(crate) name: String,
    pub(crate) details: String,
    pub(crate) toggles: Vec<PartToggle>,
}

/// A small on/off button on a part's row.
pub(crate) struct PartToggle {
    pub(crate) label: &'static str,
    pub(crate) tooltip: &'static str,
    pub(crate) on: bool,
    pub(crate) command: Command,
}

/// What a media view adds to the Inspector beyond its text rows.
pub(crate) struct InspectorMedia {
    pub(crate) keywords: Option<KeywordList>,
    /// A score's parts.
    pub(crate) parts: Vec<InspectorPart>,
    /// Buttons that dispatch registry commands.
    pub(crate) actions: Vec<(&'static str, Command)>,
}

pub(crate) fn render(
    media: InspectorMedia,
    run: impl Fn(Command, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let mut section = div().mt_2().flex().flex_col().gap_1();
    if let Some(list) = media.keywords {
        section = section
            .child(div().text_size(px(11.)).text_color(muted).child("Keywords"))
            .child(div().flex().flex_wrap().gap_1().children(
                list.words.into_iter().enumerate().map(|(index, word)| {
                    let remove = list.remove.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_size(px(12.))
                        .child(gpui::Text::new(
                            ("keyword", index).into(),
                            word.clone().into(),
                        ))
                        .child(
                            Button::new(("keyword-remove", index))
                                .accessibility_label(format!("Remove keyword {word}"))
                                .label("×")
                                .xsmall()
                                .ghost()
                                .on_press(move |_, _, cx| remove(index, cx)),
                        )
                }),
            ))
            .child(Input::new(&list.input).small())
            .children(list.message.map(|message| {
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().warning)
                    .child(message)
            }))
            .children(list.dirty.then(|| {
                div()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child("Unsaved keywords")
            }));
    }
    if !media.parts.is_empty() {
        section = section
            .child(div().text_size(px(11.)).text_color(muted).child("Parts"))
            .children(media.parts.into_iter().enumerate().map(|(index, part)| {
                let toggles = part.toggles.into_iter().enumerate().map(|(at, toggle)| {
                    let run = run.clone();
                    let id = format!("inspector-part-{index}-{at}");
                    crate::ui::labeled_button(
                        gpui::SharedString::from(id),
                        gpui_component::Size::XSmall,
                    )
                    .label(toggle.label)
                    .accessibility_label(format!("{} {}", toggle.tooltip, part.name))
                    .aria_selected(toggle.on)
                    .selected(toggle.on)
                    .toggled(toggle.on)
                    .accessibility_label(format!("{} {}", toggle.tooltip, part.name))
                    .tooltip(format!("{} {}", toggle.tooltip, part.name))
                    .on_press(move |_, window, cx| run(toggle.command, window, cx))
                });
                let toggles: Vec<_> = toggles.collect();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .child(div().flex_1().min_w_0().truncate().child(part.name))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .text_color(muted)
                            .child(part.details),
                    )
                    .children(toggles)
            }));
    }
    section
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(media.actions.into_iter().enumerate().map(
                    |(index, (label, command))| {
                        let run = run.clone();
                        crate::ui::labeled_button(
                            ("inspector-media-action", index),
                            gpui_component::Size::XSmall,
                        )
                        .label(label)
                        .on_press(move |_, window, cx| run(command, window, cx))
                    },
                )),
        )
        .into_any_element()
}

/// Create `{stem}-{suffix}.ext` beside `source`, numbering past anything that
/// exists. Nothing is ever overwritten.
pub(crate) fn publish_sibling(
    source: &Path,
    suffix: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Missing file name")?;
    let extension = source.extension().and_then(|s| s.to_str()).unwrap_or("");
    for serial in 1..1000 {
        let number = if serial == 1 {
            String::new()
        } else {
            format!("-{serial}")
        };
        let path = source.with_file_name(format!("{stem}-{suffix}{number}.{extension}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|_| file.sync_all());
                if let Err(error) = written {
                    let _ = std::fs::remove_file(&path);
                    return Err(error.to_string());
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("No free file name for the copy".into())
}
