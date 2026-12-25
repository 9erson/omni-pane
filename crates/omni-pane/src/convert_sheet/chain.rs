//! The compact step-chain builder inside `ConvertSheet` (#637). The form above
//! configures a step; this list orders them. Every change re-runs the core
//! pre-flight, and Run submits one managed pipeline job.

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::PressUnless as _;
use crate::text_input::SetText as _;
use std::path::PathBuf;

use gpui::{AnyElement, App, Context, Entity, Focusable as _, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use omni_core::convert::{
    self, BatchSource, FidelityNote, OperationKind, OptionValues, Secret, SourceInfo,
};
use omni_core::pipeline::{
    Corner, OutputNaming, PipelinePlan, PipelineRecipe, PipelineStep, target_key, validate_pipeline,
};
use omni_core::presets::{self, ConvertPreset, PresetOperation};

use super::{ConvertSheet, ConvertSource, pdf_steps};
use crate::Workspace;
use crate::jobs::JobManager;
use crate::presets_ui::{library, preset_key, presets_file, reload};
use omni_core::Id;

/// How many skipped files and output names are listed.
const LINES: usize = 4;

pub(crate) struct ChainState {
    pub(crate) sources: Vec<BatchSource>,
    /// The recipe being edited or run: its naming and source filter are kept.
    pub(crate) recipe: PipelineRecipe,
    pub(crate) plan: Result<PipelinePlan, String>,
    pub(crate) resize: Entity<InputState>,
    pub(crate) watermark: Entity<InputState>,
    pub(crate) numbers: Entity<InputState>,
    pub(crate) split: Entity<InputState>,
    /// Masked; its text never leaves the sheet except into the job.
    pub(crate) password: Entity<InputState>,
}

impl ChainState {
    fn new(
        sources: Vec<BatchSource>,
        recipe: PipelineRecipe,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let resize = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Max px");
            input.set_text("1600", window, cx);
            input
        });
        let watermark = cx.new(|cx| InputState::new(window, cx).placeholder("Watermark text"));
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Password (never saved)")
        });
        let numbers = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("{n} or DOC-{n:06}");
            input.set_text("Page {n} of {total}", window, cx);
            input
        });
        let split = cx.new(|cx| InputState::new(window, cx).placeholder("Per page, N or 1-3"));
        cx.subscribe(&password, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let mut chain = Self {
            sources,
            recipe,
            plan: Err(String::new()),
            resize,
            watermark,
            numbers,
            split,
            password,
        };
        chain.revalidate(cx);
        chain
    }

    pub(crate) fn revalidate(&mut self, cx: &App) {
        self.plan = validate_pipeline(
            &self.recipe,
            &self.sources,
            &crate::engines::capabilities(cx),
        );
    }

    pub(crate) fn can_run(&self, cx: &App) -> bool {
        self.plan
            .as_ref()
            .is_ok_and(|plan| !plan.needs_password() || !self.password.read(cx).value().is_empty())
    }

    pub(crate) fn input_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.resize, &self.watermark, &self.numbers, &self.split]
            .iter()
            .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }
}

/// The buttons that append a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewStep {
    Form,
    Resize,
    Watermark,
    StripMetadata,
    MergePdf,
    Zip { encrypt: bool },
    PageNumbers,
    Flatten,
    Compress,
    Protect { read_only: bool },
    Split,
}

impl ConvertSheet {
    /// The form above as a step, keeping only what differs from the defaults.
    fn form_step(&self) -> Option<PipelineStep> {
        let operation = match self.operation {
            OperationKind::Convert => PresetOperation::Convert,
            OperationKind::Optimize => PresetOperation::Optimize,
            _ => return None,
        };
        let defaults = self.schema.defaults(&self.source.info);
        let changed: OptionValues = self
            .values
            .iter()
            .filter(|(key, value)| defaults.get(*key) != Some(value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let options = ConvertPreset::capture(
            "step",
            operation,
            None,
            &self.schema,
            &self.source.info,
            &changed,
        )
        .ok()?
        .options;
        Some(match operation {
            PresetOperation::Optimize => PipelineStep::Optimize { options },
            PresetOperation::Convert => PipelineStep::Convert {
                target: target_key(self.selected_target?),
                options,
            },
        })
    }
}

impl Workspace {
    fn chain_mut(&mut self) -> Option<&mut ChainState> {
        self.convert_sheet_mut()?.chain.as_mut()
    }

    fn chain_edit(&mut self, edit: impl FnOnce(&mut Vec<PipelineStep>), cx: &mut Context<Self>) {
        if let Some(chain) = self.chain_mut() {
            edit(&mut chain.recipe.steps);
            chain.revalidate(cx);
            cx.notify();
        }
    }

    /// "+ Add Step": turn the sheet into a chain seeded with the form.
    pub(crate) fn chain_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let batch = sheet.batch.as_ref().map(|batch| batch.sources.clone());
        let base = sheet.source.base_path.clone();
        match batch {
            Some(sources) => self.chain_seed(sources, window, cx),
            None => self.probe_then(vec![base], window, cx, Self::chain_seed),
        }
    }

    fn chain_seed(
        &mut self,
        sources: Vec<BatchSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let editor = sheet.source.editor_snapshot.is_some();
        let seed = sheet.form_step();
        if editor && self.dirty(self.state.current(), cx)
            || sources.iter().any(|source| !source.path.is_file())
        {
            self.report_toast("Save the file before building a pipeline", cx);
            return;
        }
        let recipe = PipelineRecipe {
            name: "Pipeline".into(),
            steps: seed.into_iter().collect(),
            ..PipelineRecipe::default()
        };
        let chain = ChainState::new(sources, recipe, window, cx);
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.chain = Some(chain);
            cx.notify();
        }
    }

    pub(crate) fn chain_add(&mut self, new: NewStep, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let form = sheet.form_step();
        let Some(chain) = &sheet.chain else {
            return;
        };
        let step = match new {
            NewStep::Form => form,
            NewStep::Resize => {
                let text = chain.resize.read(cx).value();
                let side = text.trim().parse().unwrap_or(0);
                Some(PipelineStep::Resize {
                    width: side,
                    height: side,
                })
            }
            NewStep::Watermark => Some(PipelineStep::Watermark {
                text: chain.watermark.read(cx).value().to_string(),
                corner: Corner::default(),
            }),
            NewStep::StripMetadata => Some(PipelineStep::StripMetadata),
            NewStep::MergePdf => Some(PipelineStep::MergePdf),
            NewStep::Zip { encrypt } => Some(PipelineStep::Zip { encrypt }),
            NewStep::PageNumbers
            | NewStep::Flatten
            | NewStep::Compress
            | NewStep::Protect { .. }
            | NewStep::Split => pdf_steps::step(
                new,
                &chain.numbers.read(cx).value(),
                &chain.split.read(cx).value(),
            ),
        };
        let Some(step) = step else {
            self.report_toast("Choose a target format first", cx);
            return;
        };
        self.chain_edit(|steps| steps.push(step), cx);
    }

    pub(crate) fn chain_remove(&mut self, index: usize, cx: &mut Context<Self>) {
        self.chain_edit(
            |steps| {
                if index < steps.len() {
                    steps.remove(index);
                }
            },
            cx,
        );
    }

    /// Put a saved pipeline in the builder, to run or edit.
    pub(crate) fn chain_load(&mut self, id: &str, cx: &mut Context<Self>) {
        let recipe = library(cx).and_then(|l| l.recipes.iter().find(|r| r.id == id).cloned());
        if let (Some(recipe), Some(chain)) = (recipe, self.chain_mut()) {
            chain.recipe = recipe;
            chain.revalidate(cx);
            cx.notify();
        }
    }

    /// Swap step `index` with the one above it.
    pub(crate) fn chain_raise(&mut self, index: usize, cx: &mut Context<Self>) {
        self.chain_edit(
            |steps| {
                if index > 0 && index < steps.len() {
                    steps.swap(index - 1, index);
                }
            },
            cx,
        );
    }

    /// Validate once more against the disk and submit.
    pub(crate) fn chain_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chain) = self.chain_mut() else {
            return;
        };
        let paths = chain.sources.iter().map(|s| s.path.clone()).collect();
        self.probe_then(paths, window, cx, Self::chain_submit);
    }

    fn chain_submit(
        &mut self,
        sources: Vec<BatchSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chain) = self.chain_mut() else {
            return;
        };
        chain.sources = sources;
        chain.revalidate(cx);
        if !chain.can_run(cx) {
            cx.notify();
            return;
        }
        let Ok(plan) = chain.plan.clone() else {
            return;
        };
        let password = plan
            .needs_password()
            .then(|| Secret::from(chain.password.read(cx).value().as_ref()));
        self.submit_pipeline(plan, password, window, cx);
    }

    fn submit_pipeline(
        &mut self,
        plan: PipelinePlan,
        password: Option<Secret>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A recipe can run without any sheet having opened.
        crate::svg_raster::register_converters();
        crate::pdf::register_thumbnail_pages();
        let flatten = plan.needs_flattener().then(crate::pdf::pipeline_flattener);
        match plan.into_job_with(crate::engines::current_registry(cx), password, flatten) {
            Ok(job) => {
                if self.convert_sheet_mut().is_some() {
                    self.submit_convert_job(job, window, cx);
                } else {
                    JobManager::global(cx).update(cx, |jobs, cx| {
                        jobs.submit(job, cx);
                    });
                }
            }
            Err(error) => self.report_failure(error, cx),
        }
    }

    pub(crate) fn chain_save(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(chain) = self.chain_mut() else {
            return;
        };
        // Saving a loaded pipeline under its own name edits it; any other name
        // makes a new one.
        let edited = library(cx).is_some_and(|library| {
            library.recipes.iter().any(|saved| {
                !saved.builtin && saved.id == chain.recipe.id && saved.name == name.trim()
            })
        });
        let result = match &chain.plan {
            Err(error) => Err(anyhow::anyhow!("{error}")),
            Ok(_) => {
                let recipe = PipelineRecipe {
                    name: name.clone(),
                    description: String::new(),
                    builtin: false,
                    naming: OutputNaming {
                        name: None,
                        ..chain.recipe.naming.clone()
                    },
                    id: if edited {
                        chain.recipe.id.clone()
                    } else {
                        String::new()
                    },
                    ..chain.recipe.clone()
                };
                presets::save_recipe(&presets_file(), recipe)
            }
        };
        match result {
            Ok(_) => {
                if let Some(sheet) = self.convert_sheet_mut() {
                    sheet.save_name = None;
                }
                reload(cx);
                self.report_toast(format!("Saved pipeline “{}”", name.trim()), cx);
            }
            Err(error) => self.report_failure(format!("{error:#}"), cx),
        }
        cx.notify();
    }

    /// What a recipe would act on: the multi-selection, else the file behind
    /// the active tab, else one selected file.
    fn pipeline_paths(&self, current: Id, cx: &App) -> Result<Vec<PathBuf>, &'static str> {
        let multi = self.multi_selection_for(current, cx);
        if !multi.is_empty() {
            return Ok(multi);
        }
        if self.dirty(current, cx) {
            return Err("Save the file before running a pipeline");
        }
        match self.state.tab(current).map(|tab| &tab.resource) {
            Some(omni_core::Resource::Media { path, .. }) => return Ok(vec![path.clone()]),
            Some(omni_core::Resource::Editor(doc)) => {
                let path = self.state.docs().get(doc).and_then(|d| d.path.clone());
                return match path {
                    Some(path) if !self.dirty(current, cx) => Ok(vec![path]),
                    _ => Err("Save the file before running a pipeline"),
                };
            }
            _ => {}
        }
        match self.preset_subject_of(current, cx) {
            Some(crate::presets_ui::PresetSubject::Files(paths)) => Ok(paths),
            _ => Err("Select a file first"),
        }
    }

    /// `Run Pipeline: <name>` subjects with `current` as the active tab.
    pub(crate) fn pipeline_rows(&self, current: Id, cx: &App) -> Vec<(u64, String)> {
        let Some(library) = library(cx) else {
            return Vec::new();
        };
        let editor_path = match self.state.tab(current).map(|tab| &tab.resource) {
            Some(omni_core::Resource::Editor(doc)) => {
                self.state.docs().get(doc).and_then(|d| d.path.clone())
            }
            _ => None,
        };
        // An unsaved editor still lists its recipes; running asks to save.
        let paths = match self.pipeline_paths(current, cx) {
            Ok(paths) => paths,
            Err(_) => editor_path.into_iter().collect(),
        };
        library
            .recipes
            .iter()
            .filter(|recipe| {
                paths
                    .iter()
                    .any(|path| !path.is_dir() && recipe.accepts_path(path))
            })
            .map(|recipe| (preset_key(&recipe.id), recipe.name.clone()))
            .collect()
    }

    pub(crate) fn run_pipeline(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let recipe = library(cx)
            .and_then(|library| library.recipes.iter().find(|r| preset_key(&r.id) == key))
            .cloned();
        let Some(recipe) = recipe else {
            self.report_toast("That pipeline no longer exists", cx);
            return;
        };
        let paths = match self.pipeline_paths(self.state.current(), cx) {
            Ok(paths) => paths,
            Err(problem) => {
                self.report_toast(problem, cx);
                return;
            }
        };
        // Never submit a sheet that was already open.
        self.convert_sheet_cancel(window, cx);
        self.probe_then(paths, window, cx, move |this, sources, window, cx| {
            let plan = validate_pipeline(&recipe, &sources, &crate::engines::capabilities(cx));
            match plan {
                Ok(plan) if !plan.needs_password() => this.submit_pipeline(plan, None, window, cx),
                // The sheet shows what still needs an answer.
                _ => this.open_chain_sheet(sources, recipe, window, cx),
            }
        });
    }

    /// `Run PDF Pipeline…`: the builder over the selected PDFs.
    pub(crate) fn open_pdf_pipeline(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = match explicit.map_or_else(|| self.pipeline_paths(self.state.current(), cx), Ok)
        {
            Ok(paths) => paths,
            Err(problem) => {
                self.report_toast(problem, cx);
                return;
            }
        };
        let pdf = |p: &PathBuf| {
            convert::FormatId::from_path(p) == Some(convert::FormatId::Pdf) && p.is_file()
        };
        if paths.is_empty() || !paths.iter().all(pdf) {
            self.report_toast("Select PDF files to run a pipeline on", cx);
            return;
        }
        self.convert_sheet_cancel(window, cx);
        let recipe = PipelineRecipe {
            name: "Pipeline".into(),
            ..PipelineRecipe::default()
        };
        self.probe_then(paths, window, cx, move |this, sources, window, cx| {
            this.open_chain_sheet(sources, recipe, window, cx);
        });
    }

    fn open_chain_sheet(
        &mut self,
        sources: Vec<BatchSource>,
        recipe: PipelineRecipe,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = sources.first() else {
            return;
        };
        let info = first
            .info
            .clone()
            .unwrap_or_else(|| SourceInfo::new(convert::FormatId::PlainText));
        let source = ConvertSource {
            display_name: match sources.as_slice() {
                [only] => crate::name(&only.path),
                _ => format!("{} items selected", sources.len()),
            },
            base_path: first.path.clone(),
            editor_snapshot: None,
            prefill: OptionValues::new(),
            page: None,
            info,
        };
        let targets = convert::available_targets_for_source(
            &source.info,
            OperationKind::Convert,
            &crate::engines::capabilities(cx),
        );
        self.present_convert_sheet(OperationKind::Convert, source, targets, None, window, cx);
        let chain = ChainState::new(sources, recipe, window, cx);
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.chain = Some(chain);
            cx.notify();
        }
    }
}

/// The disclosures of the whole chain.
pub(super) fn notes(chain: &ChainState) -> Vec<FidelityNote> {
    chain
        .plan
        .as_ref()
        .map(|plan| plan.notes.clone())
        .unwrap_or_default()
}

pub(super) fn add_button(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    new: NewStep,
    tab: isize,
    cx: &mut Context<Workspace>,
) -> Button {
    crate::ui::labeled_button(id, gpui_component::Size::XSmall)
        .tab_index(tab)
        .label(label)
        .on_press(cx.listener(move |this, _, _, cx| this.chain_add(new, cx)))
}

pub(super) fn render(sheet: &ConvertSheet, cx: &mut Context<Workspace>) -> AnyElement {
    if sheet.is_website() {
        return div().into_any_element();
    }
    let Some(chain) = &sheet.chain else {
        return div()
            .flex()
            .child(
                Button::new("convert-add-step")
                    .xsmall()
                    .ghost()
                    .tab_index(890)
                    .label("+ Add Step")
                    .on_press(cx.listener(|this, _, w, cx| this.chain_start(w, cx))),
            )
            .into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let line = |text: String| div().text_size(px(11.)).text_color(muted).child(text);
    let count = chain.recipe.steps.len();
    let rows: Vec<AnyElement> = chain
        .recipe
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().flex_1().min_w_0().truncate().child(gpui::Text::new(
                    ("chain-step", index).into(),
                    format!("{}. {}", index + 1, step.label()).into(),
                )))
                .child(
                    Button::new(("chain-up", index))
                        .xsmall()
                        .ghost()
                        .tab_index(300 + 2 * index as isize)
                        .label("↑")
                        .accessibility_label(format!("Raise step {}", index + 1))
                        .on_press_unless(
                            index == 0,
                            cx.listener(move |this, _, _, cx| this.chain_raise(index, cx)),
                        ),
                )
                .child(
                    Button::new(("chain-remove", index))
                        .xsmall()
                        .ghost()
                        .tab_index(301 + 2 * index as isize)
                        .label("Remove")
                        .accessibility_label(format!("Remove step {}", index + 1))
                        .on_press(cx.listener(move |this, _, _, cx| this.chain_remove(index, cx))),
                )
                .into_any_element()
        })
        .collect();
    let form_label = match (sheet.operation, sheet.selected_target) {
        (OperationKind::Optimize, _) => "+ Optimize".to_owned(),
        (_, Some(target)) => format!("+ Convert to {}", target.label()),
        _ => "+ Convert".to_owned(),
    };
    let adds = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(add_button(
            "chain-add-form",
            form_label,
            NewStep::Form,
            610,
            cx,
        ))
        .child(div().w(px(70.)).child(Input::new(&chain.resize).xsmall()))
        .child(add_button(
            "chain-add-resize",
            "+ Resize",
            NewStep::Resize,
            611,
            cx,
        ))
        .child(
            div()
                .w(px(130.))
                .child(Input::new(&chain.watermark).xsmall()),
        )
        .child(add_button(
            "chain-add-watermark",
            "+ Watermark",
            NewStep::Watermark,
            612,
            cx,
        ))
        .child(add_button(
            "chain-add-strip",
            "+ Strip Metadata",
            NewStep::StripMetadata,
            613,
            cx,
        ))
        .child(add_button(
            "chain-add-merge",
            "+ Merge into PDF",
            NewStep::MergePdf,
            614,
            cx,
        ))
        .child(add_button(
            "chain-add-zip",
            "+ ZIP",
            NewStep::Zip { encrypt: false },
            615,
            cx,
        ))
        .child(add_button(
            "chain-add-zip-encrypted",
            "+ Encrypted ZIP",
            NewStep::Zip { encrypt: true },
            616,
            cx,
        ));
    let status: Vec<AnyElement> = match &chain.plan {
        Err(error) => vec![
            div()
                .debug_selector(|| "chain-error".into())
                .text_size(px(11.))
                .text_color(danger)
                .child(error.clone())
                .child(crate::ui::said("chain-error-said", error.clone(), true))
                .into_any_element(),
        ],
        Ok(plan) => {
            let skipped = plan.skipped().count();
            let outputs = plan.wanted_outputs();
            std::iter::once(format!(
                "{} compatible · {skipped} skipped",
                plan.runnable()
            ))
            .chain(
                plan.skipped()
                    .take(LINES)
                    .map(|(path, why)| format!("{} — {why}", crate::name(path))),
            )
            .chain(
                outputs
                    .iter()
                    .take(LINES)
                    .map(|path| format!("→ {}", crate::name(path))),
            )
            .enumerate()
            .map(|(i, text)| {
                line(String::new())
                    .child(gpui::Text::new(("chain-line", i).into(), text.into()))
                    .into_any_element()
            })
            .collect()
        }
    };
    let password = chain.plan.as_ref().is_ok_and(|plan| plan.needs_password());
    div()
        .debug_selector(|| "convert-chain".into())
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded(px(5.))
        .border_1()
        .border_color(cx.theme().border)
        .text_size(px(12.))
        .child(line(
            "Pipeline · set options above, then add them as a step".into(),
        ))
        .child(
            div()
                .id("chain-steps")
                .flex()
                .flex_col()
                .max_h(px(130.))
                .overflow_y_scroll()
                .when(count == 0, |el| el.child(line("No steps yet".into())))
                .children(rows),
        )
        .child(adds)
        .when(pdf_steps::applies(chain), |el| {
            el.child(pdf_steps::render(chain, cx))
        })
        .children(status)
        .when(password, |el| {
            el.child(Input::new(&chain.password).xsmall().tab_index(620))
        })
        .into_any_element()
}
