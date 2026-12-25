//! Loading, saving and running presets through the sheet (#626). Running a
//! preset fills the sheet and submits it, so presets share every check and job
//! the sheet already has.

use crate::surface_a11y::OnPress as _;
use gpui::{AnyElement, App, Context, Focusable as _, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use omni_core::convert;
use omni_core::convert::{OperationKind, OptionKind};
use omni_core::presets::{self, ConvertPreset, PresetOperation};
use omni_core::tools::ToolCapabilities;

use super::ConvertSheet;
use crate::Workspace;
use crate::commands::{Command, Overlay};
use crate::presets_ui::{PresetSubject, library, preset_key, presets_file, reload};

const NOT_ACCEPTED: &str = "Not accepted by this preset";

fn operation_of(kind: OperationKind) -> Option<PresetOperation> {
    match kind {
        OperationKind::Convert => Some(PresetOperation::Convert),
        OperationKind::Optimize => Some(PresetOperation::Optimize),
        _ => None,
    }
}

impl ConvertSheet {
    /// A form with a password field always waits for the user.
    pub(crate) fn needs_secret(&self) -> bool {
        self.schema
            .visible_fields(&self.source.info, &self.values)
            .iter()
            .any(|field| field.kind == OptionKind::Secret)
    }

    /// Presets that fit what this sheet was opened on.
    fn applicable_presets<'a>(&self, cx: &'a App) -> Vec<&'a ConvertPreset> {
        let Some(library) = library(cx) else {
            return Vec::new();
        };
        library
            .presets
            .iter()
            .filter(|preset| Some(preset.operation) == operation_of(self.operation))
            .filter(|preset| match &self.batch {
                Some(batch) => batch
                    .sources
                    .iter()
                    .filter_map(|source| source.info.as_ref())
                    .any(|info| preset.accepts(info)),
                None => preset.accepts(&self.source.info),
            })
            .collect()
    }

    /// Fill the form from `preset`. The values go into `prefill`, so they
    /// survive an engine rescan.
    pub(crate) fn apply_preset(
        &mut self,
        preset: &ConvertPreset,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Result<(), String> {
        if let Some(batch) = &mut self.batch {
            for source in &mut batch.sources {
                if source.problem.as_deref() == Some(NOT_ACCEPTED) {
                    source.problem = None;
                }
                if source.problem.is_none()
                    && source
                        .info
                        .as_ref()
                        .is_some_and(|info| !preset.accepts(info))
                {
                    source.problem = Some(NOT_ACCEPTED.into());
                }
            }
        }
        let target = match (&self.batch, self.operation) {
            // A batch Optimize has one stand-in target.
            (Some(_), OperationKind::Optimize) => self.targets.first().map(|t| t.target),
            _ => preset
                .target_format()
                .or_else(|| (preset.target.is_none()).then_some(self.source.info.format)),
        }
        .filter(|target| self.targets.iter().any(|t| t.target == *target))
        .ok_or_else(|| format!("“{}” has no target for this file", preset.name))?;
        self.suffix = preset.suffix.clone();
        self.select_target(target, window, cx);
        self.use_engine_for(target, preset, crate::engines::capabilities(cx));
        let loaded = preset.values_for(&self.schema);
        self.source.prefill.extend(loaded.values);
        self.select_target(target, window, cx);
        let mut problems = loaded.problems;
        if self.batch.is_none() {
            problems.extend(
                loaded
                    .unknown
                    .iter()
                    .map(|key| format!("unknown option {key}")),
            );
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(format!("“{}”: {}", preset.name, problems.join(", ")))
        }
    }

    /// Switch `target` to the engine that understands `preset`'s options.
    fn use_engine_for(
        &mut self,
        target: convert::FormatId,
        preset: &ConvertPreset,
        caps: ToolCapabilities,
    ) {
        let Some(native) = convert::resolve_route_for_options(
            &self.source.info,
            self.operation,
            target,
            preset.options.keys(),
            &caps,
        ) else {
            return;
        };
        if let Some(option) = self.targets.iter_mut().find(|o| o.target == target) {
            option.route_id = native.route.id;
            option.engine = native.route.engine;
            option.availability = native.availability;
            option.summary = native.route.summary;
            option.provider = native.route.provider;
            option.schema = native.route.schema.clone();
            option.notes = native.notes;
            self.schema = native.route.schema;
        }
    }

    pub(crate) fn save_name_focused(&self, window: &Window, cx: &App) -> bool {
        self.save_name
            .as_ref()
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }
}

impl Workspace {
    pub(crate) fn run_preset(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let preset = library(cx)
            .and_then(|library| library.presets.iter().find(|p| preset_key(&p.id) == key))
            .cloned();
        let Some(preset) = preset else {
            self.report_toast("That preset no longer exists", cx);
            return;
        };
        let subject = self
            .preset_subject(cx)
            .filter(|subject| subject.accepted_by(&preset));
        let operation = preset.operation.kind();
        // Never submit a sheet that was already open.
        self.convert_sheet_cancel(window, cx);
        match subject {
            Some(PresetSubject::Tab(_)) => {
                self.open_convert_sheet(operation, window, cx);
                self.apply_and_run_preset(preset, window, cx);
            }
            Some(PresetSubject::Files(paths)) => {
                self.open_batch_sheet_then(operation, paths, window, cx, |this, window, cx| {
                    this.apply_and_run_preset(preset, window, cx)
                })
            }
            None => self.report_toast(
                format!("“{}” does not apply to the current file", preset.name),
                cx,
            ),
        }
    }

    fn apply_and_run_preset(
        &mut self,
        preset: ConvertPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        match sheet.apply_preset(&preset, window, cx) {
            Ok(()) if sheet.can_run() && !sheet.needs_secret() => {
                self.convert_sheet_run(window, cx);
            }
            // The sheet stays open showing what still needs an answer.
            Ok(()) => cx.notify(),
            Err(problem) => self.report_toast(problem, cx),
        }
    }

    pub(crate) fn convert_load_preset(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = library(cx).and_then(|library| library.get(id)).cloned() else {
            return;
        };
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        if let Err(problem) = sheet.apply_preset(&preset, window, cx) {
            self.report_toast(problem, cx);
        }
        cx.notify();
    }

    /// Show the name field for Save as Preset.
    pub(crate) fn convert_start_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.convert_save_preset(cx);
            }
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.save_name = Some(input);
            cx.notify();
        }
    }

    pub(crate) fn convert_save_preset(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let Some(name) = sheet
            .save_name
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
        else {
            return;
        };
        if sheet.chain.is_some() {
            self.chain_save(name, cx);
            return;
        }
        let Some(operation) = operation_of(sheet.operation) else {
            return;
        };
        let result = if !sheet.errors.is_empty() {
            Err(anyhow::anyhow!("Fix the highlighted options first"))
        } else {
            // A batch Optimize keeps every file's own format.
            let target = if sheet.batch.is_some() && operation == PresetOperation::Optimize {
                None
            } else {
                sheet.selected_target
            };
            ConvertPreset::capture(
                &name,
                operation,
                target,
                &sheet.schema,
                &sheet.source.info,
                &sheet.values,
            )
            .and_then(|mut preset| {
                preset.suffix = sheet.suffix.clone();
                let name = preset.name.clone();
                presets::add(&presets_file(), preset)?;
                Ok(name)
            })
        };
        match result {
            Ok(name) => {
                sheet.save_name = None;
                reload(cx);
                self.report_toast(format!("Saved preset “{name}”"), cx);
            }
            Err(error) => self.report_failure(format!("{error:#}"), cx),
        }
        cx.notify();
    }
}

pub(super) fn render_row(sheet: &ConvertSheet, cx: &mut Context<Workspace>) -> AnyElement {
    // A preset would write the typed address to disk.
    if sheet.is_website() {
        return div().into_any_element();
    }
    let chips: Vec<(String, String)> = sheet
        .applicable_presets(cx)
        .into_iter()
        .map(|preset| (preset.id.clone(), preset.name.clone()))
        .collect();
    div()
        .debug_selector(|| "convert-presets".into())
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .text_size(px(11.))
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("Presets"),
                )
                .children(chips.into_iter().enumerate().map(|(index, (id, name))| {
                    crate::ui::labeled_button(
                        ("convert-preset", index),
                        gpui_component::Size::XSmall,
                    )
                    .tab_index(700 + index as isize)
                    .label(name)
                    .on_press(cx.listener(move |this, _, w, cx| {
                        this.convert_load_preset(&id, w, cx);
                    }))
                }))
                .child(
                    Button::new("convert-save-preset")
                        .xsmall()
                        .ghost()
                        .tab_index(880)
                        .label(if sheet.chain.is_some() {
                            "Save as Recipe…"
                        } else {
                            "Save as Preset…"
                        })
                        .on_press(cx.listener(|this, _, w, cx| this.convert_start_save(w, cx))),
                )
                .child(
                    Button::new("convert-manage-presets")
                        .xsmall()
                        .ghost()
                        .tab_index(881)
                        .label("Manage Presets…")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.convert_sheet_cancel(w, cx);
                            this.run(Command::Settings, w, cx);
                        })),
                ),
        )
        .when_some(sheet.save_name.as_ref(), |el, input| {
            el.child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(input).xsmall().aria_label("Name")),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "convert-save-preset-confirm",
                            gpui_component::Size::XSmall,
                        )
                        .primary()
                        .label("Save")
                        .on_press(cx.listener(|this, _, _, cx| this.convert_save_preset(cx))),
                    ),
            )
        })
        .into_any_element()
}

/// Whether `overlay` is a sheet whose name field has focus.
pub(super) fn naming(overlay: Option<&Overlay>, window: &Window, cx: &App) -> bool {
    matches!(overlay, Some(Overlay::Convert(sheet)) if sheet.save_name_focused(window, cx)
        || sheet.chain.as_ref().is_some_and(|chain| chain.input_focused(window, cx)))
}
