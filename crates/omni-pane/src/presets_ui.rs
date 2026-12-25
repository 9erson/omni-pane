//! Conversion presets in the app (#626): the live library with `presets.toml`
//! hot-reload, the `Run Preset:` rows shared by ⌘K and the Inspector, and the
//! Settings management list.

use crate::surface_a11y::OnPress as _;
use crate::text_input::SetText as _;
use std::path::PathBuf;

use gpui::{AnyElement, App, Context, Entity, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Sizable,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
};
use omni_core::convert::SourceInfo;
use omni_core::presets::{self, ConvertPreset, PresetLibrary};

use crate::Workspace;
use crate::commands::Command;
use omni_core::Id;

/// The presets in effect in every window.
struct PresetStore(PresetLibrary);

impl gpui::Global for PresetStore {}

/// `presets.toml` lives beside `settings.toml`.
pub(crate) fn presets_file() -> PathBuf {
    // Tests that did not redirect settings must not read the real presets.
    #[cfg(test)]
    if crate::TEST_SETTINGS_FILE.with(|slot| slot.borrow().is_none()) {
        return PathBuf::from("/nonexistent-omni-pane-test/presets.toml");
    }
    crate::settings_file().with_file_name("presets.toml")
}

pub(crate) fn library(cx: &App) -> Option<&PresetLibrary> {
    cx.try_global::<PresetStore>().map(|store| &store.0)
}

/// Re-read the file, publishing only an actual change.
pub(crate) fn reload(cx: &mut App) {
    let next = PresetLibrary::load(&presets_file());
    if library(cx) != Some(&next) {
        cx.set_global(PresetStore(next));
    }
}

/// Debounced view of `presets.toml`, as for `settings.toml`. `None` is a
/// missing or unreadable file.
pub(crate) struct PresetWatch {
    seen: Option<String>,
    pending: Option<Option<String>>,
}

impl PresetWatch {
    pub(crate) fn new() -> Self {
        Self {
            seen: std::fs::read_to_string(presets_file()).ok(),
            pending: None,
        }
    }

    /// Reload once changed content has held for two polls.
    pub(crate) fn poll(&mut self, cx: &mut App) {
        let content = std::fs::read_to_string(presets_file()).ok();
        if content == self.seen {
            self.pending = None;
        } else if self.pending.as_ref() != Some(&content) {
            self.pending = Some(content);
        } else {
            self.seen = self.pending.take().flatten();
            reload(cx);
        }
    }
}

pub(crate) fn watch(cx: &mut App) {
    let mut watch = PresetWatch::new();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            cx.update(|cx| watch.poll(cx));
        }
    })
    .detach();
}

/// Runtime-only state of the Settings preset list.
#[derive(Default)]
pub(crate) struct PresetManager {
    rename: Option<(String, Entity<InputState>)>,
    confirm_delete: Option<String>,
    reported_error: Option<String>,
}

/// What a preset would act on right now.
pub(crate) enum PresetSubject {
    Tab(SourceInfo),
    Files(Vec<PathBuf>),
}

impl PresetSubject {
    pub(crate) fn accepted_by(&self, preset: &ConvertPreset) -> bool {
        match self {
            Self::Tab(info) => preset.accepts(info),
            Self::Files(paths) => paths.iter().any(|path| {
                SourceInfo::from_path_hint(path).is_some_and(|info| preset.accepts(&info))
                    && !path.is_dir()
            }),
        }
    }
}

/// Stable for the session; `Command` must stay `Copy`.
pub(crate) fn preset_key(id: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

impl Workspace {
    /// Load the library for this window and toast parse errors as they appear.
    pub(crate) fn watch_preset_errors(&mut self, cx: &mut Context<Self>) {
        if library(cx).is_none() {
            reload(cx);
        }
        cx.observe_global::<PresetStore>(|this, cx| {
            this.report_preset_error(cx);
            cx.notify();
        })
        .detach();
        self.report_preset_error(cx);
    }

    fn report_preset_error(&mut self, cx: &mut Context<Self>) {
        let error = library(cx).and_then(|library| library.error.clone());
        if error == self.preset_manager.reported_error {
            return;
        }
        self.preset_manager.reported_error = error.clone();
        if let Some(error) = error {
            self.report_failure(
                format!("presets.toml was ignored; built-in presets still work. {error}"),
                cx,
            );
        }
    }

    /// The multi-selection, else the active tab, else one selected file.
    pub(crate) fn preset_subject(&self, cx: &App) -> Option<PresetSubject> {
        self.preset_subject_of(self.state.current(), cx)
    }

    /// [`Self::preset_subject`] with `tab` as the active one.
    pub(crate) fn preset_subject_of(&self, tab: Id, cx: &App) -> Option<PresetSubject> {
        let multi = self.multi_selection_for(tab, cx);
        if !multi.is_empty() {
            return Some(PresetSubject::Files(multi));
        }
        if let Some(info) = self.convert_source_info_of(tab) {
            return Some(PresetSubject::Tab(info));
        }
        let mut selected = self
            .views
            .get(&tab)
            .and_then(|v| v.as_directory())
            .map(|files| files.read(cx).selected_paths())
            .unwrap_or_default();
        if selected.is_empty() && self.state.explorer() && !self.toolbar_scope.get() {
            selected = self.explorer.read(cx).selected_paths();
        }
        (selected.len() == 1 && selected[0].is_file()).then_some(PresetSubject::Files(selected))
    }

    /// `Run Preset: <name>` and `Run Pipeline: <name>` rows for ⌘K, the
    /// Inspector's Transforms and the toolbar's Convert menu.
    pub(crate) fn preset_rows(&self, cx: &App) -> Vec<(String, Command)> {
        self.preset_rows_of(self.state.current(), cx)
    }

    /// [`Self::preset_rows`] with `tab` as the active one.
    pub(crate) fn preset_rows_of(&self, tab: Id, cx: &App) -> Vec<(String, Command)> {
        let pipelines = self
            .pipeline_rows(tab, cx)
            .into_iter()
            .map(|(key, name)| (format!("Run Pipeline: {name}"), Command::RunPipeline(key)));
        let (Some(subject), Some(library)) = (self.preset_subject_of(tab, cx), library(cx)) else {
            return pipelines.collect();
        };
        library
            .presets
            .iter()
            .filter(|preset| subject.accepted_by(preset))
            .map(|preset| {
                (
                    format!("Run Preset: {}", preset.name),
                    Command::RunPreset(preset_key(&preset.id)),
                )
            })
            .chain(pipelines)
            .collect()
    }

    /// Apply one management edit, then publish the new file.
    fn edit_presets(
        &mut self,
        edit: impl FnOnce(&std::path::Path) -> anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = edit(&presets_file()) {
            self.report_failure(format!("{error:#}"), cx);
        }
        reload(cx);
        cx.notify();
    }

    pub(crate) fn preset_start_rename(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = library(cx).and_then(|library| {
            library.get(&id).map(|p| p.name.clone()).or_else(|| {
                let recipe = library.recipes.iter().find(|r| r.id == id)?;
                Some(recipe.name.clone())
            })
        }) else {
            return;
        };
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_text(name, window, cx);
            input
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.preset_commit_rename(cx);
            }
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.preset_manager.rename = Some((id, input));
        cx.notify();
    }

    pub(crate) fn preset_commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some((id, input)) = self.preset_manager.rename.take() else {
            return;
        };
        let name = input.read(cx).value().to_string();
        self.edit_presets(|path| presets::rename(path, &id, &name), cx);
    }

    pub(crate) fn preset_duplicate(&mut self, id: &str, cx: &mut Context<Self>) {
        self.edit_presets(|path| presets::duplicate(path, id).map(drop), cx);
    }

    /// The first click arms, the second deletes. Hiding a built-in is
    /// reversible, so it takes one.
    pub(crate) fn preset_delete(&mut self, id: &str, builtin: bool, cx: &mut Context<Self>) {
        if !builtin && self.preset_manager.confirm_delete.as_deref() != Some(id) {
            self.preset_manager.confirm_delete = Some(id.to_owned());
            cx.notify();
            return;
        }
        self.preset_manager.confirm_delete = None;
        self.edit_presets(|path| presets::delete(path, id), cx);
    }

    pub(crate) fn open_presets_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = presets_file();
        if let Err(error) = presets::ensure_file(&path) {
            self.report_failure(format!("Cannot create presets.toml: {error:#}"), cx);
            return;
        }
        self.dismiss_overlay();
        self.open_path(path, false, window, cx);
        self.ensure_visible(window, cx);
    }
}

pub(crate) fn render_section(
    this: &Workspace,
    query: &str,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let library = library(cx)?.clone();
    let heading = "conversion presets pipelines recipes presets.toml";
    let all = heading.contains(query);
    let shown: Vec<(&str, &str, bool)> = library
        .presets
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str(), p.builtin))
        .chain(
            library
                .recipes
                .iter()
                .map(|r| (r.id.as_str(), r.name.as_str(), r.builtin)),
        )
        .filter(|(_, name, _)| all || name.to_lowercase().contains(query))
        .collect();
    if !all && shown.is_empty() {
        return None;
    }
    let muted = cx.theme().muted_foreground;
    let rows: Vec<AnyElement> = shown
        .into_iter()
        .enumerate()
        .map(|(index, (id, name, builtin))| render_row(this, index, id, name, builtin, cx))
        .collect();
    Some(
        div()
            .debug_selector(|| "settings-presets".into())
            .flex()
            .flex_col()
            .gap_1()
            .child(crate::settings_panel::heading(
                "settings-presets-heading",
                "Conversion Presets & Pipelines",
            ))
            .when_some(library.error.clone(), |el, error| {
                el.child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().danger)
                        .child(format!("presets.toml was ignored: {error}")),
                )
            })
            .child(
                div()
                    .id("settings-preset-list")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .text_color(muted)
                    .child(
                        crate::ui::labeled_button("presets-open", gpui_component::Size::XSmall)
                            .label("Open presets.toml")
                            .on_press(cx.listener(|this, _, w, cx| this.open_presets_file(w, cx))),
                    )
                    .when(!library.hidden_builtins.is_empty(), |el| {
                        el.child(
                            crate::ui::labeled_button(
                                "presets-restore",
                                gpui_component::Size::XSmall,
                            )
                            .label("Restore Built-ins")
                            .on_press(cx.listener(|this, _, _, cx| {
                                this.edit_presets(presets::restore_builtins, cx);
                            })),
                        )
                    }),
            )
            .into_any_element(),
    )
}

fn render_row(
    this: &Workspace,
    index: usize,
    id: &str,
    name: &str,
    builtin: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let renaming = this
        .preset_manager
        .rename
        .as_ref()
        .filter(|(renamed, _)| renamed == id)
        .map(|(_, input)| input.clone());
    let confirming = this.preset_manager.confirm_delete.as_deref() == Some(id);
    let (rename_id, copy_id, delete_id) = (id.to_owned(), id.to_owned(), id.to_owned());
    div()
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(12.))
        .child(match &renaming {
            Some(input) => div()
                .flex_1()
                .child(Input::new(input).xsmall().aria_label("Preset name")),
            None => div().flex_1().min_w_0().truncate().child(gpui::Text::new(
                ("preset-name", index).into(),
                if builtin {
                    format!("{name} · Built-in").into()
                } else {
                    name.to_owned().into()
                },
            )),
        })
        .when(renaming.is_some(), |el| {
            el.child(
                crate::ui::labeled_button(
                    ("preset-rename-save", index),
                    gpui_component::Size::XSmall,
                )
                .primary()
                .label("Save")
                .on_press(cx.listener(|this, _, _, cx| this.preset_commit_rename(cx))),
            )
        })
        .when(!builtin && renaming.is_none(), |el| {
            el.child(
                crate::ui::labeled_button(("preset-rename", index), gpui_component::Size::XSmall)
                    .label("Rename")
                    .accessibility_label(format!("Rename {name}"))
                    .on_press(cx.listener(move |this, _, w, cx| {
                        this.preset_start_rename(rename_id.clone(), w, cx);
                    })),
            )
        })
        .child(
            crate::ui::labeled_button(("preset-duplicate", index), gpui_component::Size::XSmall)
                .label("Duplicate")
                .accessibility_label(format!("Duplicate {name}"))
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.preset_duplicate(&copy_id, cx);
                })),
        )
        .child(
            crate::ui::labeled_button(("preset-delete", index), gpui_component::Size::XSmall)
                .accessibility_label(format!(
                    "{} {name}",
                    match (builtin, confirming) {
                        (true, _) => "Hide",
                        (false, true) => "Confirm Delete",
                        (false, false) => "Delete",
                    }
                ))
                .label(match (builtin, confirming) {
                    (true, _) => "Hide",
                    (false, true) => "Confirm Delete",
                    (false, false) => "Delete",
                })
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.preset_delete(&delete_id, builtin, cx);
                })),
        )
        .into_any_element()
}
