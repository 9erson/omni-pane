//! Reusable, keyboard-first, runtime-only Convert & Optimize options sheet
//! (#622). Renders any [`omni_core::convert::OptionSchema`] dynamically with
//! fuzzy target-format filtering, live validation errors, engine availability
//! badges, honest fidelity disclosures, and a never-overwrite sibling filename
//! preview. Submitting dispatches a managed job onto [`crate::jobs::JobManager`].

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::OnTick as _;
use crate::surface_a11y::PressUnless as _;
use crate::text_input::SetText as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui::{AnyElement, App, Context, Entity, Focusable, FontWeight, Window, div, prelude::*, px};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{
    ActiveTheme, Sizable,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};
use omni_core::convert::{
    self, BatchPlan, BatchRequest, BatchSource, EngineAvailability, FidelitySeverity,
    FormatCategory, FormatId, OperationKind, OptionField, OptionKind, OptionSchema, OptionValue,
    OptionValues, OutputPolicy, RouteProvider, SourceInfo, TargetOption, ValidationError,
};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use omni_core::tools::ToolCapabilities;

pub(crate) mod chain;
mod pdf_steps;
mod presets;

use crate::Workspace;
use crate::commands::{Command, Overlay};
use crate::jobs::JobManager;

/// Source snapshot captured when `ConvertSheet` opens. Runtime-only; dropped
/// with the overlay and never persisted.
pub(crate) struct ConvertSource {
    pub(crate) info: SourceInfo,
    /// Display name shown in the sheet header.
    pub(crate) display_name: String,
    /// Directory + base path used for sibling naming (for unsaved scratchpads,
    /// `<home>/Untitled.txt`).
    pub(crate) base_path: PathBuf,
    /// Live editor text snapshot for editor tabs so unsaved drafts convert
    /// without touching the file on disk.
    pub(crate) editor_snapshot: Option<(String, String)>,
    /// Values from the source tab (video trim markers and playhead) that
    /// override a route's defaults.
    pub(crate) prefill: OptionValues,
    /// A browser tab's live view, rendered as it stands (#595).
    pub(crate) page: Option<objc2::rc::Retained<objc2_web_kit::WKWebView>>,
}

/// Live `InputState` handles backing text/numeric option fields for the
/// currently selected route.
pub(crate) struct FieldInputs {
    pub(crate) primary: Entity<InputState>,
    pub(crate) secondary: Option<Entity<InputState>>,
}

/// How many output names and skipped members the batch summary lists.
const BATCH_LINES: usize = 5;

/// The multi-file half of an open sheet (#624).
pub(crate) struct BatchState {
    pub(crate) sources: Vec<BatchSource>,
    pub(crate) output: OutputPolicy,
    pub(crate) plan: BatchPlan,
    /// `source → output` lines for the first runnable members.
    pub(crate) previews: Vec<String>,
    /// #641: every output goes into one ZIP instead.
    pub(crate) pack: bool,
    /// The engine the user picked, when not the default.
    engine: Option<convert::EngineTier>,
    caps: ToolCapabilities,
    /// Holds keyboard focus when there is no target filter (`Optimize`).
    focus: gpui::FocusHandle,
}

impl BatchState {
    fn replan(
        &mut self,
        operation: OperationKind,
        target: Option<FormatId>,
        values: &OptionValues,
        suffix: Option<&str>,
    ) {
        let request = BatchRequest {
            operation,
            target,
            values: values.clone(),
            output: self.output.clone(),
        };
        self.plan =
            convert::plan_batch_with_engine(&self.sources, &request, self.engine, &self.caps);
        if let Some(suffix) = suffix {
            self.plan.apply_suffix(suffix);
        }
        self.previews = self
            .plan
            .preview_outputs(BATCH_LINES)
            .into_iter()
            .map(|(source, output)| format!("{} → {}", crate::name(source), crate::name(&output)))
            .collect();
    }

    fn targets(&self, operation: OperationKind, info: &SourceInfo) -> Vec<TargetOption> {
        if !matches!(
            operation,
            OperationKind::Optimize | OperationKind::Watermark
        ) {
            return convert::batch_targets(&self.sources, operation, &self.caps);
        }
        // Every file keeps its own format: one stand-in carries the form.
        vec![TargetOption {
            route_id: "batch.optimize",
            target: info.format,
            operation,
            engine: convert::EngineTier::BuiltIn,
            availability: EngineAvailability::Available,
            // Every file's watermark route asks the same questions.
            schema: convert::registry_routes()
                .iter()
                .find(|route| operation == OperationKind::Watermark && route.operation == operation)
                .map_or_else(OptionSchema::empty, |route| route.schema.clone()),
            notes: Vec::new(),
            summary: "Each file is re-encoded in its own format",
            provider: RouteProvider::PlannedOnly,
        }]
    }
}

/// The file a vector job reads: the unsaved text written into the job's own
/// stage, or `source` when the file on disk already matches.
fn draft_source(
    draft: &Option<(String, String)>,
    stage: &JobStage,
    source: &Path,
) -> Result<PathBuf, String> {
    let Some((extension, text)) = draft else {
        return Ok(source.to_path_buf());
    };
    if std::fs::read(source).is_ok_and(|bytes| bytes == text.as_bytes()) {
        return Ok(source.to_path_buf());
    }
    let staged = stage.file(&format!("draft.{extension}"));
    std::fs::write(&staged, text).map_err(|e| e.to_string())?;
    Ok(staged)
}

/// Whether one of the named vector commands (#630) applies to `format`.
pub(crate) fn vector_command_offers(format: FormatId, command: Command) -> bool {
    match command {
        Command::ExportSvgPdf | Command::OptimizeSvg => format == FormatId::Svg,
        Command::TraceImage => matches!(
            format,
            FormatId::Png | FormatId::Jpeg | FormatId::WebP | FormatId::Bmp | FormatId::Tiff
        ),
        Command::ExportDrawingSvg | Command::ExportDrawingPdf | Command::ExportDrawingPng => {
            format == FormatId::Dxf
        }
        Command::ExportFont | Command::SubsetFont => {
            format.category() == FormatCategory::Font && format != FormatId::Ttc
        }
        Command::ExportEpub => matches!(
            format,
            FormatId::Markdown
                | FormatId::Html
                | FormatId::PlainText
                | FormatId::Docx
                | FormatId::Odt
                | FormatId::Fb2
        ),
        Command::ExportSlidesMarkdown | Command::ExportSlidesText | Command::ExportSlidesMedia => {
            matches!(format, FormatId::Pptx | FormatId::Ppsx | FormatId::Odp)
        }
        Command::ExportSlidesPdf | Command::ExportSlidesImages => {
            format.category() == FormatCategory::Presentation
        }
        Command::ExportMesh => {
            format == FormatId::Usdz || omni_core::mesh_convert::SOURCES.contains(&format)
        }
        _ => false,
    }
}

/// Runtime-only state of an open `ConvertSheet` overlay.
pub(crate) struct ConvertSheet {
    pub(crate) operation: OperationKind,
    pub(crate) source: ConvertSource,
    pub(crate) filter: Entity<InputState>,
    pub(crate) targets: Vec<TargetOption>,
    pub(crate) target_focus: BTreeMap<FormatId, gpui::FocusHandle>,
    pub(crate) selected_target: Option<FormatId>,
    pub(crate) schema: OptionSchema,
    pub(crate) values: OptionValues,
    pub(crate) field_inputs: BTreeMap<&'static str, FieldInputs>,
    pub(crate) parse_errors: BTreeMap<(&'static str, u8), String>,
    pub(crate) errors: Vec<ValidationError>,
    pub(crate) preview_name: Option<String>,
    pub(crate) batch: Option<BatchState>,
    /// Output stem suffix from the loaded preset.
    pub(crate) suffix: Option<String>,
    /// Name field while saving the form as a preset.
    pub(crate) save_name: Option<Entity<InputState>>,
    /// The step chain, once "+ Add Step" was used (#637).
    pub(crate) chain: Option<chain::ChainState>,
    /// Engines that can run the selected target, offered when more than one.
    pub(crate) engines: Vec<(convert::EngineTier, gpui::FocusHandle)>,
    /// The targets the user picked an engine for. A batch keeps only the
    /// selected target's pick.
    picks: Vec<(FormatId, convert::EngineTier)>,
    /// The files a thumbnail or contact-sheet form works on (#643).
    pub(crate) stills: Vec<PathBuf>,
}

impl ConvertSheet {
    pub(crate) fn filtered_targets(&self, cx: &App) -> Vec<&TargetOption> {
        let query = self.filter.read(cx).value();
        let query = query.trim();
        self.targets
            .iter()
            .filter(|opt| {
                query.is_empty()
                    || crate::palette::fuzzy_matches(opt.target.label(), query)
                    || crate::palette::fuzzy_matches(opt.target.extension(), query)
            })
            .collect()
    }

    pub(crate) fn selected_option(&self) -> Option<&TargetOption> {
        let target = self.selected_target?;
        self.targets.iter().find(|opt| opt.target == target)
    }

    pub(crate) fn error_for(&self, key: &str) -> Option<&str> {
        self.errors
            .iter()
            .find(|err| err.key == key)
            .map(|err| err.message.as_str())
    }

    pub(crate) fn can_run(&self) -> bool {
        if let Some(batch) = &self.batch {
            return batch.plan.runnable() > 0 && self.errors.is_empty();
        }
        let Some(opt) = self.selected_option() else {
            return false;
        };
        opt.is_available()
            && !matches!(opt.provider, RouteProvider::PlannedOnly)
            && self.errors.is_empty()
    }

    pub(crate) fn preview_name(&self) -> Option<&str> {
        self.preview_name.as_deref()
    }

    /// The sources whose engines the picker covers, with each one's target.
    fn engine_sources(&self, target: FormatId) -> Vec<(&SourceInfo, FormatId)> {
        let own_format = matches!(
            self.operation,
            OperationKind::Optimize | OperationKind::Watermark
        );
        match &self.batch {
            Some(batch) => batch
                .sources
                .iter()
                .filter_map(|source| source.info.as_ref())
                .map(|info| (info, if own_format { info.format } else { target }))
                .collect(),
            None => vec![(&self.source.info, target)],
        }
    }

    fn engine_choices(
        &self,
        target: FormatId,
        caps: &ToolCapabilities,
    ) -> Vec<convert::EngineTier> {
        let mut engines = Vec::new();
        // Still forms (#643) are always built in.
        if !self.stills.is_empty() {
            return engines;
        }
        for (info, target) in self.engine_sources(target) {
            for engine in convert::engine_choices(info, self.operation, target, caps) {
                // A batch cannot drive an open tab's own exporter.
                let runs = self.batch.is_none()
                    || convert::target_option(info, self.operation, target, Some(engine), caps)
                        .is_some_and(|option| option.provider.is_batchable());
                if runs && !engines.contains(&engine) {
                    engines.push(engine);
                }
            }
        }
        engines
    }

    /// Run the selected target with `engine`, and show that engine's options.
    fn select_engine(
        &mut self,
        engine: convert::EngineTier,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let Some(target) = self.selected_target else {
            return;
        };
        let caps = crate::engines::capabilities(cx);
        if !self.slot_engine(target, engine, &caps) {
            return;
        }
        self.picks.retain(|(to, _)| *to != target);
        self.picks.push((target, engine));
        if let Some(batch) = &mut self.batch {
            batch.engine = Some(engine);
        }
        self.select_target(target, window, cx);
    }

    /// Put `engine`'s entry in `target`'s slot. False when it cannot run.
    fn slot_engine(
        &mut self,
        target: FormatId,
        engine: convert::EngineTier,
        caps: &ToolCapabilities,
    ) -> bool {
        let picked = self
            .engine_sources(target)
            .into_iter()
            .find(|(info, to)| {
                convert::engine_choices(info, self.operation, *to, caps).contains(&engine)
            })
            .and_then(|(info, to)| {
                convert::target_option(info, self.operation, to, Some(engine), caps)
            });
        let Some(mut picked) = picked else {
            return false;
        };
        // Optimize batches list their files' own formats under one entry.
        picked.target = target;
        if let Some(slot) = self.targets.iter_mut().find(|o| o.target == target) {
            *slot = picked;
        }
        true
    }

    /// The listed targets for `caps`, before any engine pick.
    fn default_targets(&self, caps: &ToolCapabilities) -> Vec<TargetOption> {
        match &self.batch {
            Some(batch) => batch.targets(self.operation, &self.source.info),
            None => convert::available_targets_for_source(&self.source.info, self.operation, caps),
        }
    }

    fn replan(&mut self) {
        if let Some(batch) = &mut self.batch {
            batch.replan(
                self.operation,
                self.selected_target,
                &self.values,
                self.suffix.as_deref(),
            );
        }
    }

    fn refresh_preview_name(&mut self) {
        if self.batch.is_some() {
            return;
        }
        self.preview_name = self.selected_option().map(|opt| {
            convert::preview_suffixed_name(
                &self.source.base_path,
                self.operation,
                opt.target,
                self.suffix.as_deref(),
            )
        });
    }

    fn revalidate(&mut self) {
        self.replan();
        self.errors =
            match convert::validate_options_for(&self.schema, &self.source.info, &self.values) {
                Ok(()) => Vec::new(),
                Err(errs) => errs,
            };
        self.check_website();
        for (&(key, _slot), message) in &self.parse_errors {
            if let Some(existing) = self.errors.iter_mut().find(|err| err.key == key) {
                existing.message = message.clone();
            } else {
                self.errors.push(ValidationError {
                    key,
                    message: message.clone(),
                });
            }
        }
    }

    pub(crate) fn select_target(
        &mut self,
        target: FormatId,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        // A batch pick belongs to the target it was made for; leaving it also
        // puts that target's default engine back in the list.
        if let Some(batch) = &mut self.batch
            && self.selected_target != Some(target)
        {
            batch.engine = None;
            let dropped: Vec<FormatId> = self.picks.drain(..).map(|(to, _)| to).collect();
            if !dropped.is_empty() {
                let caps = batch.caps.clone();
                for fresh in self.default_targets(&caps) {
                    if dropped.contains(&fresh.target)
                        && let Some(slot) =
                            self.targets.iter_mut().find(|o| o.target == fresh.target)
                    {
                        *slot = fresh;
                    }
                }
            }
        }
        let Some(opt) = self.targets.iter().find(|o| o.target == target).cloned() else {
            return;
        };
        // A typed address and window survive switching between PDF and images.
        let typed = if self.is_website() {
            self.values.clone()
        } else {
            OptionValues::new()
        };
        self.selected_target = Some(target);
        self.schema = opt.schema;
        let caps = crate::engines::capabilities(cx);
        let choices = self.engine_choices(target, &caps);
        self.engines = if choices.len() > 1 {
            choices
                .into_iter()
                .map(|engine| (engine, cx.focus_handle()))
                .collect()
        } else {
            Vec::new()
        };
        if let Some(batch) = &mut self.batch {
            batch.replan(
                self.operation,
                Some(target),
                // A preset's options decide which engine each file uses.
                &self.source.prefill,
                self.suffix.as_deref(),
            );
            self.schema = batch.plan.schema.clone();
        }
        self.values = self.schema.defaults(&self.source.info);
        for (key, value) in self.source.prefill.iter().chain(&typed) {
            if let Some(slot) = self.values.get_mut(key) {
                *slot = value.clone();
            }
        }
        self.field_inputs = build_field_inputs(&self.schema, &self.values, window, cx);
        self.parse_errors.clear();
        self.revalidate();
        self.refresh_preview_name();
    }
}

#[cfg(test)]
pub(crate) fn build_field_inputs_for_test(
    schema: &OptionSchema,
    values: &OptionValues,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> BTreeMap<&'static str, FieldInputs> {
    build_field_inputs(schema, values, window, cx)
}

fn build_target_focus(
    targets: &[TargetOption],
    existing: &BTreeMap<FormatId, gpui::FocusHandle>,
    cx: &mut Context<Workspace>,
) -> BTreeMap<FormatId, gpui::FocusHandle> {
    targets
        .iter()
        .map(|opt| {
            let handle = existing
                .get(&opt.target)
                .cloned()
                .unwrap_or_else(|| cx.focus_handle());
            (opt.target, handle)
        })
        .collect()
}

fn build_field_inputs(
    schema: &OptionSchema,
    values: &OptionValues,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> BTreeMap<&'static str, FieldInputs> {
    let mut map = BTreeMap::new();
    for field in &schema.fields {
        let value = values.get(field.key);
        let key = field.key;
        match field.kind {
            OptionKind::IntRange { .. } => {
                let text = value
                    .and_then(OptionValue::as_int)
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let primary = make_input(text, "", window, cx, move |ws, text, cx| {
                    ws.convert_set_int_text(key, text, cx);
                });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::FloatRange { .. } => {
                let text = value
                    .and_then(OptionValue::as_float)
                    .map(|n| format!("{n}"))
                    .unwrap_or_default();
                let primary = make_input(text, "", window, cx, move |ws, text, cx| {
                    ws.convert_set_float_text(key, text, cx);
                });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::Secret => {
                let primary = make_input(
                    String::new(),
                    "Password",
                    window,
                    cx,
                    move |ws, text, cx| {
                        ws.convert_set_value(key, OptionValue::Secret(text.as_str().into()), cx);
                    },
                );
                primary.update(cx, |input, cx| input.set_masked(true, window, cx));
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::Text { placeholder, .. } => {
                let text = value
                    .and_then(OptionValue::as_text)
                    .unwrap_or_default()
                    .to_owned();
                let primary = make_input(text, placeholder, window, cx, move |ws, text, cx| {
                    ws.convert_set_value(key, OptionValue::Text(text), cx);
                });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::ColorHex { .. } => {
                let text = value
                    .and_then(OptionValue::as_text)
                    .unwrap_or("#FFFFFF")
                    .to_owned();
                let primary = make_input(text, "#RRGGBB", window, cx, move |ws, text, cx| {
                    ws.convert_set_value(key, OptionValue::ColorHex(text), cx);
                });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::PageRange { placeholder, .. } => {
                let text = value
                    .and_then(OptionValue::as_text)
                    .unwrap_or_default()
                    .to_owned();
                let primary = make_input(text, placeholder, window, cx, move |ws, text, cx| {
                    ws.convert_set_value(key, OptionValue::PageRange(text), cx);
                });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: None,
                    },
                );
            }
            OptionKind::TimeRange { .. } => {
                let (start, end) = match value {
                    Some(OptionValue::TimeRange { start_ms, end_ms }) => (*start_ms, *end_ms),
                    _ => (0, 0),
                };
                let primary = make_input(
                    start.to_string(),
                    "Start ms",
                    window,
                    cx,
                    move |ws, text, cx| {
                        ws.convert_set_time_text(key, true, text, cx);
                    },
                );
                let secondary = make_input(
                    end.to_string(),
                    "End ms",
                    window,
                    cx,
                    move |ws, text, cx| {
                        ws.convert_set_time_text(key, false, text, cx);
                    },
                );
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: Some(secondary),
                    },
                );
            }
            OptionKind::Dimensions { .. } => {
                let (w, h) = match value {
                    Some(OptionValue::Dimensions { width, height, .. }) => (*width, *height),
                    _ => (1, 1),
                };
                let primary =
                    make_input(w.to_string(), "Width", window, cx, move |ws, text, cx| {
                        ws.convert_set_dim_text(key, true, text, cx);
                    });
                let secondary =
                    make_input(h.to_string(), "Height", window, cx, move |ws, text, cx| {
                        ws.convert_set_dim_text(key, false, text, cx);
                    });
                map.insert(
                    key,
                    FieldInputs {
                        primary,
                        secondary: Some(secondary),
                    },
                );
            }
            OptionKind::Bool { .. } | OptionKind::EnumChoice { .. } => {}
        }
    }
    map
}

fn make_input(
    initial: String,
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    on_change: impl Fn(&mut Workspace, String, &mut Context<Workspace>) + 'static,
) -> Entity<InputState> {
    let input = cx.new(|cx| {
        let mut state = InputState::new(window, cx);
        if !placeholder.is_empty() {
            state = state.placeholder(placeholder);
        }
        state.set_text(initial, window, cx);
        state
    });
    cx.subscribe_in(
        &input,
        window,
        move |this, field, event: &InputEvent, w, cx| match event {
            InputEvent::Change => {
                let text = field.read(cx).value().to_string();
                on_change(this, text, cx);
            }
            InputEvent::PressEnter { .. } => {
                this.convert_sheet_run(w, cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        },
    )
    .detach();
    input
}

impl Workspace {
    /// Resolve the active conversion source cheaply (extension-only, zero disk
    /// I/O) for command-palette gating of `Convert…` / `Optimize / Compress…`.
    pub(crate) fn convert_source_info(&self, _cx: &App) -> Option<SourceInfo> {
        let tab = self.state.tab(self.state.current())?;
        match &tab.resource {
            omni_core::Resource::Editor(doc) => {
                let path = self.state.docs().get(doc).and_then(|d| d.path.as_deref());
                let (sniffed, pathed) = self.json_gate_languages(*doc);
                let is_json = sniffed == "json" || pathed == "json";
                Some(SourceInfo::for_editor_hint(path, is_json))
            }
            omni_core::Resource::Media { path, .. } => SourceInfo::from_path_hint(path),
            // The archive listing (#649); other large files offer nothing.
            omni_core::Resource::File(path) => SourceInfo::from_path_hint(path)
                .filter(|info| info.format.category() == FormatCategory::Archive),
            _ => None,
        }
    }

    /// Capture the full [`ConvertSource`] snapshot when opening `ConvertSheet`.
    fn capture_convert_source(&self, _cx: &App) -> Option<ConvertSource> {
        let tab = self.state.tab(self.state.current())?;
        match &tab.resource {
            omni_core::Resource::Editor(doc) => {
                let path = self.state.docs().get(doc).and_then(|d| d.path.clone());
                let (sniffed, pathed) = self.json_gate_languages(*doc);
                let is_json = sniffed == "json" || pathed == "json";
                let info = SourceInfo::for_editor(path.as_deref(), is_json);
                let snapshot = self.editor_text(*doc)?;
                let ext = path
                    .as_deref()
                    .and_then(Path::extension)
                    .and_then(|e| e.to_str())
                    .unwrap_or(if is_json { "json" } else { "txt" })
                    .to_ascii_lowercase();
                let display_name = path
                    .as_deref()
                    .and_then(Path::file_name)
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.title(self.state.current(), _cx));
                let base_path =
                    path.unwrap_or_else(|| crate::home().join(format!("Untitled.{ext}")));
                Some(ConvertSource {
                    info,
                    display_name,
                    base_path,
                    editor_snapshot: Some((ext, snapshot)),
                    prefill: OptionValues::new(),
                    page: None,
                })
            }
            omni_core::Resource::Media { path, .. } => {
                let mut info = SourceInfo::from_path(path)?;
                let display_name = crate::name(path);
                let mut prefill = self.video_prefill(info.duration_ms, _cx);
                if let Some((start_ms, end_ms, duration)) = self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_audio())
                    .and_then(|v| v.read(_cx).convert_prefill())
                {
                    info.duration_ms = Some(duration);
                    prefill.insert("trim".into(), OptionValue::TimeRange { start_ms, end_ms });
                }
                let draft = match self.views.get(&self.state.current()) {
                    Some(crate::tab_view::TabView::Image(view)) => {
                        view.read(_cx).convert_draft(_cx)
                    }
                    _ => None,
                };
                Some(ConvertSource {
                    prefill,
                    page: None,
                    info,
                    display_name,
                    base_path: path.clone(),
                    editor_snapshot: draft.map(|text| ("svg".to_owned(), text)),
                })
            }
            omni_core::Resource::File(path) => Some(ConvertSource {
                info: SourceInfo::from_path(path)
                    // Archives, and DWG drawings, which no viewer opens (#646).
                    .filter(|info| {
                        info.format.category() == FormatCategory::Archive
                            || info.format == FormatId::Dwg
                    })?,
                display_name: crate::name(path),
                base_path: path.clone(),
                editor_snapshot: None,
                prefill: OptionValues::new(),
                page: None,
            }),
            _ => None,
        }
    }

    /// Open `ConvertSheet` for `operation` (`Convert` or `Optimize`).
    pub(crate) fn open_convert_sheet(
        &mut self,
        operation: OperationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.capture_convert_source(cx) else {
            self.report_toast("No convertible file in the active tab", cx);
            return;
        };
        if self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_audio())
            .is_some_and(|v| v.read(cx).is_dirty())
        {
            self.report_toast("Unsaved audio edits are not included; save them first", cx);
        }
        if matches!(
            self.views.get(&self.state.current()),
            Some(crate::tab_view::TabView::Image(view)) if view.read(cx).is_dirty()
        ) {
            self.report_toast("Unsaved image edits are not included; save them first", cx);
        }
        if match self.views.get(&self.state.current()) {
            Some(crate::tab_view::TabView::Doc(view)) => view.read(cx).is_dirty(cx),
            Some(crate::tab_view::TabView::Sheet(view)) => view.read(cx).is_dirty(),
            Some(crate::tab_view::TabView::Pdf(view)) => view.read(cx).is_dirty(),
            _ => false,
        } {
            self.report_toast("Unsaved edits are not included; save them first", cx);
        }
        let caps = crate::engines::capabilities(cx);
        let targets = convert::available_targets_for_source(&source.info, operation, &caps);
        self.rescan_engines_for_sheet(window, cx);
        if targets.is_empty() {
            self.report_toast(
                format!(
                    "No {} targets available for {}",
                    operation.label(),
                    source.info.format.label()
                ),
                cx,
            );
            return;
        }
        self.present_convert_sheet(operation, source, targets, None, window, cx);
    }

    /// The active browser page, or editor text as HTML, Markdown or plain.
    pub(crate) fn web_source(&self, cx: &App) -> Option<ConvertSource> {
        let current = self.state.current();
        match self.views.get(&current) {
            Some(crate::tab_view::TabView::Browser(browser)) => {
                let browser = browser.read(cx);
                browser
                    .native_page(cx)
                    .map(|page| crate::web_pdf::page_source(&browser.title(), page))
            }
            _ => self.capture_convert_source(cx).map(|mut source| {
                if !matches!(
                    source.info.format,
                    FormatId::Html | FormatId::Markdown | FormatId::Epub | FormatId::Fb2
                ) {
                    source.info.format = FormatId::PlainText;
                }
                // An unsaved import's own folder is internal staging (#460).
                if self.is_import(current) {
                    source.base_path = crate::home().join(&source.display_name);
                }
                source
            }),
        }
    }

    /// The sheet narrowed to Export as PDF through WebKit (#595).
    pub(crate) fn open_web_pdf_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.web_source(cx);
        let Some(source) = source else {
            self.report_toast("Nothing to export as PDF in the active tab", cx);
            return;
        };
        let caps = crate::engines::capabilities(cx);
        let mut targets =
            convert::available_targets_for_source(&source.info, OperationKind::Convert, &caps);
        targets.retain(|option| option.provider == RouteProvider::WebPdf);
        if source.page.is_some() {
            // The page is already laid out at the tab's width.
            for option in &mut targets {
                option.schema.fields.retain(|field| field.key != "viewport");
            }
        }
        if let Some(reason) = targets.first().and_then(|t| t.availability.reason()) {
            let reason = reason.to_owned();
            self.report_toast(reason, cx);
            return;
        }
        if targets.is_empty() {
            self.report_toast("Nothing to export as PDF in the active tab", cx);
            return;
        }
        self.present_convert_sheet(OperationKind::Convert, source, targets, None, window, cx);
    }

    /// `ConvertSheet` for one of the named vector commands (#630), with its
    /// target preselected.
    pub(crate) fn open_vector_sheet(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .convert_source_info(cx)
            .is_some_and(|info| vector_command_offers(info.format, command))
        {
            self.report_toast("Not available for the active tab", cx);
            return;
        }
        let (operation, target) = match command {
            Command::OptimizeSvg => (OperationKind::Optimize, FormatId::Svg),
            Command::ExportSvgPdf => (OperationKind::Convert, FormatId::Pdf),
            Command::ExportDrawingSvg => (OperationKind::Convert, FormatId::Svg),
            Command::ExportDrawingPdf => (OperationKind::Convert, FormatId::Pdf),
            Command::ExportDrawingPng => (OperationKind::Convert, FormatId::Png),
            Command::ExportSlidesMarkdown => (OperationKind::Convert, FormatId::Markdown),
            Command::ExportSlidesText => (OperationKind::Convert, FormatId::PlainText),
            Command::ExportSlidesMedia => (OperationKind::Convert, FormatId::Zip),
            Command::ExportSlidesPdf => (OperationKind::Convert, FormatId::Pdf),
            Command::ExportSlidesImages => (OperationKind::Convert, FormatId::Png),
            Command::ExportFont => {
                self.open_convert_sheet(OperationKind::Convert, window, cx);
                return;
            }
            Command::SubsetFont => {
                self.open_convert_sheet(OperationKind::Optimize, window, cx);
                return;
            }
            // Any mesh target will do; the sheet picks its first.
            Command::ExportMesh => {
                self.open_convert_sheet(OperationKind::Convert, window, cx);
                return;
            }
            Command::ExportEpub => (OperationKind::Convert, FormatId::Epub),
            _ => (OperationKind::Convert, FormatId::Svg),
        };
        self.open_convert_sheet(operation, window, cx);
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.select_target(target, window, cx);
        }
    }

    /// `Convert Animated GIF ↔ Animated WebP…`, with the other one selected.
    pub(crate) fn open_animation_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match self.convert_source_info(cx).map(|info| info.format) {
            Some(FormatId::Gif) => FormatId::WebP,
            Some(FormatId::WebP) => FormatId::Gif,
            _ => {
                self.report_toast("Not available for the active tab", cx);
                return;
            }
        };
        self.open_convert_sheet(OperationKind::Convert, window, cx);
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.select_target(target, window, cx);
        }
    }

    /// Select `target` and fill one text field, for `Convert From PDF` (#581).
    pub(crate) fn preset_convert_sheet(
        &mut self,
        target: FormatId,
        (key, text): (&'static str, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        sheet.select_target(target, window, cx);
        if text.is_empty() {
            return;
        }
        if let Some(inputs) = sheet.field_inputs.get(key) {
            inputs
                .primary
                .update(cx, |input, cx| input.set_text(text.clone(), window, cx));
            self.convert_set_value(key, OptionValue::Text(text), cx);
        }
    }

    /// Append `note` to the open sheet's file name, as long as it is still the
    /// sheet for `source`.
    pub(crate) fn annotate_convert_sheet(
        &mut self,
        source: &Path,
        note: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = self.convert_sheet_mut()
            && sheet.source.base_path == source
        {
            sheet.source.display_name = format!("{} · {note}", sheet.source.display_name);
            cx.notify();
        }
    }

    /// Fill the logo path of a watermark form from the open panel.
    fn convert_choose_image(
        &mut self,
        key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                if key == "subtitle_file" {
                    "Choose Subtitles"
                } else {
                    "Choose Image"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(Ok(Some(mut paths))) = chosen.await
                && let Some(logo) = paths.pop()
            {
                let _ = weak.update_in(cx, |this, window, cx| {
                    let path = logo.display().to_string();
                    let Some(sheet) = this.convert_sheet_mut() else {
                        return;
                    };
                    if let Some(inputs) = sheet.field_inputs.get(key) {
                        inputs.primary.update(cx, |input, cx| {
                            input.set_text(path.clone(), window, cx);
                        });
                    }
                    this.convert_set_value(key, OptionValue::Text(path), cx);
                });
            }
        })
        .detach();
    }

    /// Inspect `paths` on the background executor, then carry on with what was
    /// found. Probing decodes headers, too slow for the window thread.
    pub(crate) fn probe_then(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Vec<BatchSource>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let probe = cx.background_executor().spawn(async move {
            paths
                .iter()
                .map(|p| BatchSource::probe(p))
                .collect::<Vec<_>>()
        });
        self.probe_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let sources = probe.await;
            let _ = weak.update_in(cx, |this, window, cx| then(this, sources, window, cx));
        }));
    }

    /// Open `ConvertSheet` over a file selection (#624).
    pub(crate) fn open_batch_sheet(
        &mut self,
        operation: OperationKind,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_batch_sheet_then(operation, paths, window, cx, |_, _, _| {});
    }

    /// [`Self::open_batch_sheet`], running `opened` once the sheet is up.
    pub(crate) fn open_batch_sheet_then(
        &mut self,
        operation: OperationKind,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
        opened: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.probe_then(
            paths.clone(),
            window,
            cx,
            move |this, sources, window, cx| {
                this.present_batch_sheet(operation, paths, sources, window, cx);
                opened(this, window, cx);
            },
        );
    }

    fn present_batch_sheet(
        &mut self,
        operation: OperationKind,
        paths: Vec<PathBuf>,
        sources: Vec<BatchSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let infos = || sources.iter().filter_map(|s| s.info.as_ref());
        if !convert::batch_applicable(&paths, operation) {
            self.report_toast("No convertible file in the selection", cx);
            return;
        }
        let Some(mut info) = infos().next().cloned() else {
            self.report_toast("No convertible file in the selection", cx);
            return;
        };
        info.has_alpha = infos().any(|i| i.has_alpha);
        info.is_animated = infos().any(|i| i.is_animated);
        // One trim range cannot default to every file's own length.
        info.duration_ms = None;
        let source = ConvertSource {
            info,
            display_name: match paths.as_slice() {
                [only] => crate::name(only),
                _ => format!("{} items selected", paths.len()),
            },
            base_path: paths[0].clone(),
            editor_snapshot: None,
            prefill: OptionValues::new(),
            page: None,
        };
        let batch = BatchState {
            sources,
            output: OutputPolicy::Sibling,
            plan: convert::plan_batch(
                &[],
                &BatchRequest {
                    operation,
                    target: None,
                    values: OptionValues::new(),
                    output: OutputPolicy::Sibling,
                },
                &crate::engines::capabilities(cx),
            ),
            previews: Vec::new(),
            pack: false,
            engine: None,
            caps: crate::engines::capabilities(cx),
            focus: cx.focus_handle(),
        };
        let targets = batch.targets(operation, &source.info);
        self.rescan_engines_for_sheet(window, cx);
        self.present_convert_sheet(operation, source, targets, Some(batch), window, cx);
    }

    /// The files `Generate Thumbnail…` and `Create Contact Sheet…` act on:
    /// the multi-selection, else the file of the active tab.
    pub(crate) fn still_sources(&self, cx: &App) -> Vec<PathBuf> {
        let mut paths = self.multi_selection(cx);
        if paths.is_empty()
            && let Some(omni_core::Resource::Media { path, .. }) =
                self.state.tab(self.state.current()).map(|t| &t.resource)
        {
            paths.push(path.clone());
        }
        if omni_core::thumbnail::applicable(&paths) {
            paths
        } else {
            Vec::new()
        }
    }

    /// `ConvertSheet` for a thumbnail per file or one contact sheet (#643).
    pub(crate) fn open_still_sheet(
        &mut self,
        operation: OperationKind,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::thumbnail::{self, MediaKind};
        let paths = explicit.unwrap_or_else(|| self.still_sources(cx));
        let kinds: Vec<MediaKind> = paths.iter().filter_map(|p| MediaKind::of(p)).collect();
        let Some(first) = paths.iter().find(|p| MediaKind::of(p).is_some()).cloned() else {
            self.report_toast("No image, PDF, video or presentation in the selection", cx);
            return;
        };
        let Some(info) = SourceInfo::from_path_hint(&first) else {
            return;
        };
        if matches!(
            self.views.get(&self.state.current()),
            Some(crate::tab_view::TabView::Image(view)) if view.read(cx).is_dirty()
        ) {
            self.report_toast("Unsaved image edits are not included; save them first", cx);
        }
        // A video tab's playhead picks the frame; at the start, choose one.
        let mut prefill = OptionValues::new();
        if let Some(at) = self.video_prefill(None, cx).remove("timestamp_ms")
            && at != OptionValue::Int(0)
        {
            prefill.insert("frame_ms".into(), at);
        }
        let source = ConvertSource {
            info,
            display_name: match paths.as_slice() {
                [only] => crate::name(only),
                _ => format!("{} items selected", paths.len()),
            },
            base_path: first,
            editor_snapshot: None,
            prefill,
            page: None,
        };
        crate::pdf::register_thumbnail_pages();
        let targets = thumbnail::targets(operation, &kinds, paths.len() == 1);
        self.present_convert_sheet(operation, source, targets, None, window, cx);
        if let Some(sheet) = self.convert_sheet_mut() {
            sheet.stills = paths;
        }
    }

    /// First open of a session: probe local engines, then refresh the sheet.
    fn rescan_engines_for_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::engines::has_scanned(cx) {
            return;
        }
        let registry = crate::engines::current_registry(cx);
        let scan = cx
            .background_executor()
            .spawn(async move { registry.rescan() });
        cx.spawn_in(window, async move |weak, cx| {
            let found = scan.await;
            let _ = cx.update(|_w, cx| {
                crate::engines::store_scan(found.clone(), cx);
            });
            let _ = weak.update_in(cx, |this, w, cx| {
                this.apply_engine_scan(found, w, cx);
            });
        })
        .detach();
    }

    /// Relist the open sheet's targets for a finished engine scan, keeping
    /// the selection and any engine the user already picked.
    pub(crate) fn apply_engine_scan(
        &mut self,
        found: ToolCapabilities,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        // Still forms (#643) need no engines.
        if !sheet.stills.is_empty() {
            return;
        }
        if let Some(batch) = &mut sheet.batch {
            batch.caps = found.clone();
        }
        sheet.targets = sheet.default_targets(&found);
        for (target, engine) in sheet.picks.clone() {
            sheet.slot_engine(target, engine, &found);
        }
        sheet.target_focus = build_target_focus(&sheet.targets, &sheet.target_focus, cx);
        if let Some(target) = sheet
            .selected_target
            .filter(|t| sheet.targets.iter().any(|opt| opt.target == *t))
            .or_else(|| sheet.targets.first().map(|opt| opt.target))
        {
            sheet.select_target(target, window, cx);
        } else {
            sheet.preview_name = None;
        }
        cx.notify();
    }

    pub(crate) fn present_convert_sheet(
        &mut self,
        operation: OperationKind,
        source: ConvertSource,
        targets: Vec<TargetOption>,
        batch: Option<BatchState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A sheet opened now wins over one still being probed for.
        self.probe_task = None;
        crate::svg_raster::register_converters();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter target format…"));
        cx.subscribe_in(
            &filter,
            window,
            |this, _, event: &InputEvent, w, cx| match event {
                InputEvent::Change => {
                    this.convert_filter_changed(w, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.convert_sheet_run(w, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        )
        .detach();
        match &batch {
            Some(batch)
                if matches!(
                    operation,
                    OperationKind::Optimize | OperationKind::Watermark
                ) =>
            {
                batch.focus.focus(window, cx);
            }
            _ => filter.update(cx, |input, cx| input.focus(window, cx)),
        }

        let initial_target = targets
            .iter()
            .find(|t| t.is_available() && !matches!(t.provider, RouteProvider::PlannedOnly))
            .or_else(|| targets.first())
            .map(|t| t.target);
        let target_focus = build_target_focus(&targets, &BTreeMap::new(), cx);
        let mut sheet = ConvertSheet {
            operation,
            source,
            filter,
            targets,
            target_focus,
            selected_target: None,
            schema: OptionSchema::empty(),
            values: OptionValues::new(),
            field_inputs: BTreeMap::new(),
            parse_errors: BTreeMap::new(),
            errors: Vec::new(),
            preview_name: None,
            batch,
            suffix: None,
            save_name: None,
            chain: None,
            stills: Vec::new(),
            engines: Vec::new(),
            picks: Vec::new(),
        };
        if let Some(target) = initial_target {
            sheet.select_target(target, window, cx);
        }
        self.set_overlay(Overlay::Convert(sheet));
        // Ensure embedded browser and video views hide immediately beneath the sheet.
        self.ensure_visible(window, cx);
        cx.notify();
    }

    pub(crate) fn convert_sheet_mut(&mut self) -> Option<&mut ConvertSheet> {
        match &mut self.overlay {
            Some(Overlay::Convert(sheet)) => Some(sheet),
            _ => None,
        }
    }

    fn convert_filter_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let filtered_target = {
            let filtered = sheet.filtered_targets(cx);
            let current = sheet.selected_target;
            if current.is_some_and(|c| filtered.iter().any(|opt| opt.target == c)) {
                None
            } else {
                filtered.first().map(|opt| opt.target)
            }
        };
        if let Some(next) = filtered_target {
            sheet.select_target(next, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn convert_target_stepping_allowed(&self, window: &Window, cx: &App) -> bool {
        let Some(Overlay::Convert(sheet)) = &self.overlay else {
            return false;
        };
        !sheet.field_inputs.values().any(|inputs| {
            inputs.primary.read(cx).focus_handle(cx).is_focused(window)
                || inputs
                    .secondary
                    .as_ref()
                    .is_some_and(|sec| sec.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    pub(crate) fn convert_step_target(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let filtered: Vec<FormatId> = sheet
            .filtered_targets(cx)
            .into_iter()
            .map(|opt| opt.target)
            .collect();
        if filtered.is_empty() {
            return;
        }
        let current = sheet
            .selected_target
            .and_then(|t| filtered.iter().position(|f| *f == t))
            .unwrap_or(0);
        let len = filtered.len() as isize;
        let next_idx = ((current as isize + delta).rem_euclid(len)) as usize;
        let next = filtered[next_idx];
        sheet.select_target(next, window, cx);
        cx.notify();
    }

    pub(crate) fn convert_select_target(
        &mut self,
        target: FormatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        sheet.select_target(target, window, cx);
        cx.notify();
    }

    pub(crate) fn convert_select_engine(
        &mut self,
        engine: convert::EngineTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        sheet.select_engine(engine, window, cx);
        cx.notify();
    }

    pub(crate) fn convert_set_value(
        &mut self,
        key: &'static str,
        value: OptionValue,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        sheet.values.insert(key.to_owned(), value);
        sheet.revalidate();
        cx.notify();
    }

    fn convert_set_int_text(&mut self, key: &'static str, text: String, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        match text.trim().parse::<i64>() {
            Ok(v) => {
                sheet.parse_errors.remove(&(key, 0));
                sheet.values.insert(key.to_owned(), OptionValue::Int(v));
            }
            Err(_) => {
                sheet.values.remove(key);
                sheet
                    .parse_errors
                    .insert((key, 0), "Enter a whole number".into());
            }
        }
        sheet.revalidate();
        cx.notify();
    }

    fn convert_set_float_text(&mut self, key: &'static str, text: String, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        match text.trim().parse::<f64>() {
            Ok(v) if v.is_finite() => {
                sheet.parse_errors.remove(&(key, 0));
                sheet.values.insert(key.to_owned(), OptionValue::Float(v));
            }
            _ => {
                sheet.values.remove(key);
                sheet
                    .parse_errors
                    .insert((key, 0), "Enter a valid number".into());
            }
        }
        sheet.revalidate();
        cx.notify();
    }

    fn convert_set_time_text(
        &mut self,
        key: &'static str,
        is_start: bool,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let slot = u8::from(!is_start);
        let (mut start_ms, mut end_ms) = match sheet.values.get(key) {
            Some(OptionValue::TimeRange { start_ms, end_ms }) => (*start_ms, *end_ms),
            _ => (0, 0),
        };
        match text.trim().parse::<u64>() {
            Ok(v) => {
                sheet.parse_errors.remove(&(key, slot));
                if is_start {
                    start_ms = v;
                } else {
                    end_ms = v;
                }
                sheet
                    .values
                    .insert(key.to_owned(), OptionValue::TimeRange { start_ms, end_ms });
            }
            Err(_) => {
                sheet
                    .parse_errors
                    .insert((key, slot), "Enter milliseconds (0 or higher)".into());
            }
        }
        sheet.revalidate();
        cx.notify();
    }

    fn convert_set_dim_text(
        &mut self,
        key: &'static str,
        is_width: bool,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let slot = u8::from(!is_width);
        let (mut width, mut height, lock_aspect) = match sheet.values.get(key) {
            Some(OptionValue::Dimensions {
                width,
                height,
                lock_aspect,
            }) => (*width, *height, *lock_aspect),
            _ => (1, 1, false),
        };
        match text.trim().parse::<u32>() {
            Ok(v) => {
                sheet.parse_errors.remove(&(key, slot));
                if is_width {
                    width = v;
                } else {
                    height = v;
                }
                sheet.values.insert(
                    key.to_owned(),
                    OptionValue::Dimensions {
                        width,
                        height,
                        lock_aspect,
                    },
                );
            }
            Err(_) => {
                sheet
                    .parse_errors
                    .insert((key, slot), "Enter pixel dimensions".into());
            }
        }
        sheet.revalidate();
        cx.notify();
    }

    /// Where a batch writes: a chosen folder, or beside each original.
    pub(crate) fn convert_set_destination(
        &mut self,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        let Some(batch) = &mut sheet.batch else {
            return;
        };
        batch.output = folder.map_or(OutputPolicy::Sibling, OutputPolicy::Folder);
        sheet.replan();
        cx.notify();
    }

    fn convert_choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(Ok(Some(mut paths))) = chosen.await
                && let Some(folder) = paths.pop()
            {
                let _ = weak.update(cx, |this, cx| {
                    this.convert_set_destination(Some(folder), cx);
                });
            }
        })
        .detach();
    }

    /// The selection of two or more files that batch commands act on, in the
    /// order the Inspector summarises it. Empty otherwise.
    pub(crate) fn multi_selection(&self, cx: &App) -> Vec<PathBuf> {
        if let Some(paths) = &self.inspected_multi {
            return if paths.len() >= 2 {
                paths.clone()
            } else {
                Vec::new()
            };
        }
        let live = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_directory())
            .map(|files| files.read(cx).selected_paths())
            .unwrap_or_default();
        if live.len() >= 2 {
            return live;
        }
        if self.state.explorer() {
            let sidebar = self.explorer.read(cx).selected_paths();
            if sidebar.len() >= 2 {
                return sidebar;
            }
        }
        Vec::new()
    }

    /// Inspector `Transforms` rows for a multi-selection.
    pub(crate) fn batch_transforms(&self, cx: &App) -> Vec<(&'static str, Command)> {
        let paths = self.multi_selection(cx);
        [
            (
                "Batch Convert…",
                Command::BatchConvert,
                OperationKind::Convert,
            ),
            (
                "Batch Optimize…",
                Command::BatchOptimize,
                OperationKind::Optimize,
            ),
            (
                "Watermark Image…",
                Command::WatermarkImage,
                OperationKind::Watermark,
            ),
        ]
        .into_iter()
        .filter(|(_, _, operation)| convert::batch_applicable(&paths, *operation))
        .map(|(label, command, _)| (label, command))
        .chain(
            omni_core::pdf_compress::selection_applicable(&paths)
                .then_some(("Compress Selected PDFs…", Command::CompressSelectedPdfs)),
        )
        .chain(omni_core::images_to_pdf::combinable(&paths).then_some((
            "Combine Selected Images to PDF…",
            Command::CombineImagesToPdf,
        )))
        .chain((paths.len() >= 2).then_some(("Create Archive…", Command::CreateArchive)))
        .chain(
            omni_core::pdf_compress::selection_applicable(&paths)
                .then_some(("Run Pipeline on Selected PDFs…", Command::RunPdfPipeline)),
        )
        .chain(
            omni_core::pdf_compare::selection_applicable(&paths)
                .then_some(("Compare Selected PDFs", Command::ComparePdfs)),
        )
        .chain(
            omni_core::pdf_merge::selection_applicable(&paths)
                .then_some(("Merge Selected PDFs…", Command::MergeSelectedPdfs)),
        )
        .chain(
            omni_core::pdf_stamp::numberable(&paths)
                .then_some(("Bates Number Selected PDFs…", Command::BatesNumberPdfs)),
        )
        .chain(
            omni_core::sheet_convert::merge_applicable(&paths)
                .then_some(("Merge CSVs / Sheets into Workbook…", Command::MergeSheets)),
        )
        .chain(
            (paths.len() >= 2 && paths.iter().all(|p| omni_core::audio_tags::is_taggable(p)))
                .then_some(("Edit Audio Metadata…", Command::EditAudioMetadata)),
        )
        .chain(
            omni_core::thumbnail::applicable(&paths)
                .then_some([
                    ("Generate Thumbnail…", Command::GenerateThumbnail),
                    ("Create Contact Sheet…", Command::CreateContactSheet),
                ])
                .into_iter()
                .flatten(),
        )
        .collect()
    }

    pub(crate) fn convert_set_pack(&mut self, pack: bool, cx: &mut Context<Self>) {
        if let Some(batch) = self.convert_sheet_mut().and_then(|s| s.batch.as_mut()) {
            batch.pack = pack;
            cx.notify();
        }
    }

    pub(crate) fn convert_sheet_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.probe_task = None;
        if self.convert_sheet_mut().is_none() {
            return;
        }
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_after_overlay(window, cx);
        cx.notify();
    }

    pub(crate) fn convert_sheet_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.convert_sheet_mut() else {
            return;
        };
        if sheet.chain.is_some() {
            self.chain_run(window, cx);
            return;
        }
        if !sheet.can_run() {
            cx.notify();
            return;
        }
        if let Some(batch) = &sheet.batch {
            let job = if batch.pack {
                batch.plan.clone().into_packed_job()
            } else {
                Ok(batch.plan.clone().into_job())
            };
            match job {
                Ok(job) => self.submit_convert_job(job, window, cx),
                Err(message) => self.report_failure(&message, cx),
            }
            return;
        }
        let Some(opt) = sheet.selected_option().cloned() else {
            return;
        };
        let operation = sheet.operation;
        let sheet_format = sheet.source.info.format;
        let base_path = sheet.source.base_path.clone();
        let editor_snapshot = sheet.source.editor_snapshot.clone();
        let values = sheet.values.clone();
        let title = format!("{} to {}", operation.label(), opt.target.label());
        let mut wanted = convert::wanted_output_path(&base_path, operation, opt.target);
        if let Some(suffix) = &sheet.suffix {
            wanted = convert::suffixed_path(&wanted, suffix);
        }
        if matches!(opt.provider, RouteProvider::Viewer { .. }) {
            let source = (sheet_format, base_path);
            self.run_viewer_convert(source, &opt, &values, wanted, window, cx);
            return;
        }
        if values.get("layout").and_then(OptionValue::as_choice) == Some("text") {
            self.run_text_only_epub_pdf(window, cx);
            return;
        }
        // Vector sources convert what is on screen, saved or not.
        if opt.provider == RouteProvider::WebPdf {
            let page = sheet.source.page.clone();
            let (job, served) = crate::web_pdf::job(
                title,
                base_path.clone(),
                wanted,
                omni_core::web_pdf::PageSetup::from_values(&values),
                crate::web_pdf::input(sheet_format, base_path, editor_snapshot, page.is_some()),
                page,
                cx.background_executor().clone(),
            );
            cx.spawn(async move |_, _| served.await).detach();
            self.submit_convert_job(job, window, cx);
            return;
        }
        if opt.provider == RouteProvider::Website {
            self.run_website_capture(opt.target, &values, base_path, window, cx);
            return;
        }
        if opt.provider == RouteProvider::Capture {
            let page = sheet.source.page.clone();
            let (job, served) = crate::web_capture::job(
                title,
                base_path.clone(),
                wanted,
                omni_core::capture::CaptureSetup::from_values(opt.target, &values),
                crate::web_pdf::input(sheet_format, base_path, editor_snapshot, page.is_some()),
                page,
                cx.background_executor().clone(),
            );
            cx.spawn(async move |_, _| served.await).detach();
            self.submit_convert_job(job, window, cx);
            return;
        }
        let draft = editor_snapshot.clone().filter(|_| {
            sheet_format.category() == FormatCategory::Vector
                || sheet_format == FormatId::Dxf
                || matches!(
                    opt.provider,
                    RouteProvider::Table { .. }
                        | RouteProvider::Office { .. }
                        | RouteProvider::Book { .. }
                )
        });

        let job = match opt.provider {
            RouteProvider::Image { target } => Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                title,
                vec![base_path],
                move |ctx, source| {
                    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                    let name = wanted
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("output.{}", target.extension()));
                    let staged = stage.file(&name);
                    let source = draft_source(&draft, &stage, source)?;
                    let source = source.as_path();
                    convert::exec::execute_image(source, &staged, target, &values)?;
                    let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    if operation == OperationKind::Optimize {
                        ctx.completion_message(crate::jobs::size_delta_message(source, &output));
                    }
                    Ok(())
                },
            ),
            RouteProvider::PdfStamp => Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                title,
                vec![base_path],
                move |ctx, source| {
                    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                    let staged = stage.file(&crate::name(&wanted));
                    let source = draft_source(&draft, &stage, source)?;
                    convert::exec::execute_pdf_stamp(&source, &staged, &values)?;
                    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    Ok(())
                },
            ),
            RouteProvider::TextExport { export } => {
                let Some((ext, text)) = editor_snapshot else {
                    self.report_toast("Missing text snapshot", cx);
                    return;
                };
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    title,
                    vec![base_path],
                    move |ctx, _source| {
                        let bytes = convert::exec::execute_text(export, &ext, &text, &values)?;
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let name = wanted
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| format!("output.{}", opt.target.extension()));
                        let staged = stage.file(&name);
                        std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
                        ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                        Ok(())
                    },
                )
            }
            RouteProvider::Table { target } => Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                title,
                vec![base_path],
                move |ctx, source| {
                    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                    let input = draft_source(&draft, &stage, source)?;
                    let bytes = std::fs::read(input).map_err(|e| e.to_string())?;
                    let name = source.file_stem().unwrap_or_default().to_string_lossy();
                    let out = omni_core::sheet_convert::convert(
                        &bytes,
                        sheet_format,
                        target,
                        &name,
                        &values,
                    )
                    .map_err(|e| format!("{e:#}"))?;
                    let staged = stage.file(&crate::name(&wanted));
                    std::fs::write(&staged, out).map_err(|e| e.to_string())?;
                    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    Ok(())
                },
            ),
            RouteProvider::Book { target } => {
                let engines = crate::engines::current_registry(cx);
                let class = if matches!(opt.engine, convert::EngineTier::OptionalCli(_)) {
                    ConcurrencyClass::HeavyExclusive
                } else {
                    ConcurrencyClass::CpuBounded
                };
                Job::new(
                    JobKind::Convert,
                    class,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let made = omni_core::book_convert::execute(
                            ctx,
                            engines,
                            source,
                            draft.as_ref().map(|(_, text)| text.as_str()),
                            target,
                            &values,
                            &stage,
                            &wanted,
                        )?;
                        for (staged, name) in made {
                            let wanted = wanted.with_file_name(name);
                            ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                        }
                        Ok(())
                    },
                )
            }
            RouteProvider::Office { engine, target } => {
                let engines = crate::engines::current_registry(cx);
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::HeavyExclusive,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let input = draft_source(&draft, &stage, source)?;
                        let staged = stage.file(&crate::name(&wanted));
                        omni_core::office_convert::execute(
                            engines,
                            engine,
                            &input,
                            target,
                            &staged,
                            &|| ctx.is_cancelled(),
                        )?;
                        ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                        Ok(())
                    },
                )
            }
            RouteProvider::Audio { target } => Job::new(
                JobKind::AudioExport,
                ConcurrencyClass::HeavyExclusive,
                title,
                vec![base_path],
                move |ctx, source| {
                    let parent = wanted.parent().unwrap_or_else(|| Path::new("."));
                    let (_stage, staged) =
                        convert::exec::execute_audio(source, parent, target, &values, &|| {
                            ctx.is_cancelled()
                        })?;
                    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    Ok(())
                },
            ),
            RouteProvider::Video { target } => Job::new(
                JobKind::Convert,
                ConcurrencyClass::HeavyExclusive,
                title,
                vec![base_path],
                move |ctx, source| {
                    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                    let staged = stage.file(&crate::name(&wanted));
                    omni_core::video_convert::execute(
                        source,
                        &staged,
                        target,
                        &values,
                        &|| ctx.is_cancelled(),
                        &|fraction| ctx.fraction(fraction),
                    )?;
                    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    Ok(())
                },
            ),
            RouteProvider::Ffmpeg { target } => {
                let engines = crate::engines::current_registry(cx);
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::HeavyExclusive,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let staged = stage.file(&crate::name(&wanted));
                        omni_core::video_convert::ffmpeg::execute(
                            engines,
                            source,
                            &staged,
                            target,
                            &values,
                            &|| ctx.is_cancelled(),
                            &|fraction| ctx.fraction(fraction),
                        )?;
                        ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                        Ok(())
                    },
                )
            }
            RouteProvider::Vector { op, target } => {
                let engines = crate::engines::current_registry(cx);
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let input = draft_source(&draft, &stage, source)?;
                        let staged = omni_core::vector_convert::execute(
                            op,
                            target,
                            &input,
                            &stage,
                            &values,
                            engines,
                            &|| ctx.is_cancelled(),
                        )?;
                        let output = omni_core::vector_convert::publish(
                            ctx,
                            &staged,
                            &wanted,
                            Collision::NumberFrom(1),
                        )?;
                        if operation == OperationKind::Optimize {
                            ctx.completion_message(crate::jobs::size_delta_message(
                                &input, &output,
                            ));
                        } else if let Some(note) = staged.note {
                            ctx.completion_message(note);
                        }
                        Ok(())
                    },
                )
            }
            RouteProvider::Still { target } => {
                let Some(sheet) = self.convert_sheet_mut() else {
                    return;
                };
                let (stills, suffix) = (sheet.stills.clone(), sheet.suffix.clone());
                let engines = crate::engines::current_registry(cx);
                match omni_core::thumbnail::job(operation, target, stills, values, suffix, engines)
                {
                    Some(job) => job,
                    None => return,
                }
            }
            RouteProvider::Slides { target } => {
                // Slide pictures are drawn by the app's own PDF engine.
                crate::pdf::register_thumbnail_pages();
                let engines = crate::engines::current_registry(cx);
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::HeavyExclusive,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let files = omni_core::slides::convert(
                            engines,
                            source,
                            target,
                            &values,
                            &stage,
                            &|| ctx.is_cancelled(),
                        )?;
                        omni_core::slides::publish(ctx, &files, &wanted, Collision::NumberFrom(1))?;
                        Ok(())
                    },
                )
            }
            RouteProvider::Font { target } => {
                let engines = crate::engines::current_registry(cx);
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    title,
                    vec![base_path],
                    move |ctx, source| {
                        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                        let staged = stage.file(&crate::name(&wanted));
                        omni_core::fonts::convert_file(
                            engines,
                            source,
                            &staged,
                            target,
                            &values,
                            &|| ctx.is_cancelled(),
                        )?;
                        ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                        Ok(())
                    },
                )
            }
            RouteProvider::PdfExport(kind) => crate::pdf::job(title, base_path, kind, values),
            RouteProvider::PdfCompress => Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                title,
                vec![base_path],
                move |ctx, source| {
                    let settings = omni_core::pdf_compress::Settings::from_values(&values);
                    let input = omni_core::pdf_compress::load_file(source)?;
                    ctx.step("Compressing");
                    let done =
                        omni_core::pdf_compress::compress(&input, &settings, &mut |fraction| {
                            ctx.check()?;
                            ctx.fraction(fraction);
                            Ok(())
                        })?;
                    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                    let staged = stage.file(&crate::name(&wanted));
                    std::fs::write(&staged, &done.bytes).map_err(|e| e.to_string())?;
                    ctx.check()?;
                    let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
                    let mut message = crate::jobs::size_delta_message(source, &output);
                    if !done.reduced {
                        message.push_str(" · already optimized, no further reduction");
                    }
                    ctx.completion_message(message);
                    Ok(())
                },
            ),
            RouteProvider::Archive { target } => Job::new(
                JobKind::Convert,
                ConcurrencyClass::CpuBounded,
                title,
                vec![base_path],
                move |ctx, source| {
                    omni_core::archive_convert::publish_repack(
                        ctx, source, target, &values, &wanted,
                    )
                },
            ),
            RouteProvider::Viewer { .. }
            | RouteProvider::WebPdf
            | RouteProvider::Capture
            | RouteProvider::Website
            | RouteProvider::ImagesToPdf
            | RouteProvider::PlannedOnly => return,
        };
        self.submit_convert_job(job, window, cx);
    }

    pub(crate) fn submit_convert_job(
        &mut self,
        job: Job,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(job, cx);
        });
        self.focus_current(window, cx);
        cx.notify();
    }
}

pub(crate) fn render_overlay_convert(
    _this: &Workspace,
    overlay: &Overlay,
    _w: &Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::Convert(sheet) = overlay else {
        return div().into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let filtered = sheet.filtered_targets(cx);
    let selected = sheet.selected_option();
    let chain = sheet.chain.as_ref();
    let can_run = chain.map_or_else(|| sheet.can_run(), |chain| chain.can_run(cx));
    // A chain lists its own outputs and skipped files.
    let preview = sheet
        .preview_name()
        .filter(|_| chain.is_none())
        .map(str::to_owned);
    let batch = sheet.batch.as_ref();
    let choosing_target = batch.is_none()
        || !matches!(
            sheet.operation,
            OperationKind::Optimize | OperationKind::Watermark
        );
    let batch_summary = batch
        .filter(|_| chain.is_none())
        .map(|batch| render_batch_summary(batch, cx));

    let target_chips: Vec<_> = filtered
        .into_iter()
        .enumerate()
        .map(|(chip_idx, opt)| {
            let target = opt.target;
            let is_selected = sheet.selected_target == Some(target);
            let available =
                opt.is_available() && !matches!(opt.provider, RouteProvider::PlannedOnly);
            let focus = sheet.target_focus.get(&target).cloned();
            div()
                .id(("convert-target", target as usize))
                .debug_selector(move || format!("convert-target-{}", target.extension()))
                .when_some(focus, |el, handle| {
                    el.track_focus(&handle.tab_stop(true).tab_index((10 + chip_idx) as isize))
                        .focusable()
                })
                .px_2()
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .text_size(px(12.))
                .cursor_pointer()
                .border_color(if is_selected {
                    cx.theme().accent
                } else {
                    cx.theme().border
                })
                .bg(if is_selected {
                    cx.theme().secondary
                } else {
                    cx.theme().background
                })
                .when(!available, |el| el.text_color(muted))
                .role(gpui::Role::RadioButton)
                .aria_label(target.label())
                .aria_toggled(crate::ui::toggled(is_selected))
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, w, cx| {
                    if event.keystroke.key == "space" {
                        this.convert_select_target(target, w, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_press(cx.listener(move |this, _, w, cx| {
                    this.convert_select_target(target, w, cx);
                }))
                .child(target.label())
                .a11y_disabled(!available)
        })
        .collect();

    let engine_badge = selected.filter(|_| choosing_target).map(|opt| {
        let (text, is_ok) = match &opt.availability {
            EngineAvailability::Available if matches!(opt.provider, RouteProvider::PlannedOnly) => {
                (format!("{} · Planned", opt.engine.badge_label()), false)
            }
            EngineAvailability::Available => (opt.engine.badge_label(), true),
            other => (other.reason().unwrap_or("Unavailable").to_owned(), false),
        };
        div()
            .id("convert-engine-badge")
            .debug_selector(|| "convert-engine-badge".into())
            .role(gpui::Role::Label)
            .aria_value(text.clone())
            .px_2()
            .py(px(2.))
            .rounded(px(4.))
            .border_1()
            .text_size(px(11.))
            .border_color(if is_ok { cx.theme().border } else { danger })
            .text_color(if is_ok { muted } else { danger })
            .child(text)
    });

    let engine_row = (chain.is_none() && !sheet.engines.is_empty()).then(|| {
        let current = selected.map(|opt| opt.engine);
        // A batch with no pick runs each file's own default.
        let automatic = batch.is_some_and(|batch| batch.engine.is_none());
        let chips = sheet
            .engines
            .iter()
            .enumerate()
            .map(|(index, (engine, focus))| {
                let engine = *engine;
                let is_selected = !automatic && current == Some(engine);
                div()
                    .id(("convert-engine", index))
                    .role(gpui::Role::RadioButton)
                    .aria_label(format!("Engine: {}", engine.badge_label()))
                    .aria_toggled(crate::ui::toggled(is_selected))
                    .track_focus(
                        &focus
                            .clone()
                            .tab_stop(true)
                            .tab_index((60 + index) as isize),
                    )
                    .focusable()
                    .px_2()
                    .py(px(2.))
                    .rounded(px(4.))
                    .border_1()
                    .text_size(px(11.))
                    .cursor_pointer()
                    .border_color(if is_selected {
                        cx.theme().accent
                    } else {
                        cx.theme().border
                    })
                    .when(is_selected, |el| el.bg(cx.theme().secondary))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, w, cx| {
                        if event.keystroke.key == "space" {
                            this.convert_select_engine(engine, w, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .on_press(cx.listener(move |this, _, w, cx| {
                        this.convert_select_engine(engine, w, cx);
                    }))
                    .child(engine.badge_label())
            });
        div()
            .debug_selector(|| "convert-engine-row".into())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().text_size(px(11.)).text_color(muted).child("Engine"))
            .children(chips)
    });

    let visible_fields: Vec<OptionField> = sheet
        .schema
        .visible_fields(&sheet.source.info, &sheet.values)
        .into_iter()
        .copied()
        .collect();

    let form_rows: Vec<_> = visible_fields
        .into_iter()
        .enumerate()
        .map(|(row_idx, field)| render_option_field(field, (100 + row_idx * 2) as isize, sheet, cx))
        .collect();

    let fidelity_notes = selected.map(|opt| {
        if chain.is_some() {
            return Vec::new();
        }
        if let Some(batch) = batch {
            return batch.plan.notes.clone();
        }
        let route = convert::ConversionRoute {
            id: opt.route_id,
            sources: &[],
            operation: sheet.operation,
            target: opt.target,
            engine: opt.engine,
            required_encoders: &[],
            schema: sheet.schema.clone(),
            summary: opt.summary,
            provider: opt.provider,
        };
        convert::fidelity_notes(&route, &sheet.source.info, &sheet.values)
    });
    let fidelity_notes = chain.map(chain::notes).or(fidelity_notes);

    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_3()
        .text_size(px(13.))
        .id("sheet")
        .role(gpui::Role::Group)
        .aria_label(overlay.title())
        .when_some(batch, |el, batch| el.track_focus(&batch.focus))
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            match event.keystroke.key.as_str() {
                "escape" => {
                    this.convert_sheet_cancel(w, cx);
                    cx.stop_propagation();
                }
                "enter" if !presets::naming(this.overlay.as_ref(), w, cx) => {
                    this.convert_sheet_run(w, cx);
                    cx.stop_propagation();
                }
                "down" => {
                    if this.convert_target_stepping_allowed(w, cx) {
                        this.convert_step_target(1, w, cx);
                        cx.stop_propagation();
                    }
                }
                "up" => {
                    if this.convert_target_stepping_allowed(w, cx) {
                        this.convert_step_target(-1, w, cx);
                        cx.stop_propagation();
                    }
                }
                _ => {}
            }
        }))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(gpui::Text::new(
                            "convert-source".into(),
                            if batch.is_some() {
                                sheet.source.display_name.clone().into()
                            } else {
                                format!(
                                    "{} · {}",
                                    sheet.source.display_name,
                                    sheet.source.info.format.label()
                                )
                                .into()
                            },
                        )),
                )
                .children(engine_badge),
        )
        .when(choosing_target, |el| {
            el.child(
                Input::new(&sheet.filter)
                    .tab_index(1)
                    .aria_label("Filter formats"),
            )
            .child(div().flex().flex_wrap().gap_1().children(target_chips))
        })
        .children(engine_row)
        .when_some(selected, |el, opt| {
            el.child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(gpui::Text::new(
                        "convert-summary".into(),
                        opt.summary.into(),
                    )),
            )
        })
        .when(sheet.stills.is_empty(), |el| {
            el.child(presets::render_row(sheet, cx))
        })
        .child(
            // Long forms (FFmpeg video) scroll; the Run button stays put.
            div()
                .id("convert-form")
                .max_h(px(300.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .children(form_rows),
        )
        .when(sheet.stills.is_empty(), |el| {
            el.child(chain::render(sheet, cx))
        })
        .when_some(fidelity_notes.filter(|n| !n.is_empty()), |el, notes| {
            el.child(
                div()
                    .id("convert-fidelity-notes")
                    .debug_selector(|| "convert-fidelity-notes".into())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(notes.into_iter().enumerate().map(|(i, note)| {
                        let color = if note.severity == FidelitySeverity::Warning {
                            cx.theme().warning
                        } else {
                            muted
                        };
                        div()
                            .text_size(px(11.))
                            .text_color(color)
                            .child(gpui::Text::new(
                                ("convert-note", i).into(),
                                format!("{}: {}", note.title, note.detail).into(),
                            ))
                    })),
            )
        })
        .children(batch_summary)
        .when_some(preview, |el, name| {
            el.child(
                div()
                    .id("convert-output-preview")
                    .debug_selector(|| "convert-output-preview".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(12.))
                    .child(div().text_color(muted).child("Output"))
                    .child(
                        div()
                            .id("convert-output-name")
                            .role(gpui::Role::Label)
                            .aria_value(format!("Output: {name}"))
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    crate::ui::labeled_button("convert-cancel", gpui_component::Size::Small)
                        .tab_index(900)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.convert_sheet_cancel(w, cx);
                        })),
                )
                .child(
                    crate::ui::labeled_button("convert-run", gpui_component::Size::Small)
                        .primary()
                        .tab_index(901)
                        .label(if chain.is_some() {
                            "Run Pipeline"
                        } else if sheet.operation == OperationKind::Optimize {
                            "Optimize"
                        } else if sheet.operation == OperationKind::Thumbnail {
                            "Generate"
                        } else if sheet.operation == OperationKind::ContactSheet {
                            "Create"
                        } else if sheet.operation == OperationKind::Watermark {
                            "Watermark"
                        } else {
                            "Convert"
                        })
                        .on_press_unless(
                            !can_run,
                            cx.listener(|this, _, w, cx| {
                                this.convert_sheet_run(w, cx);
                            }),
                        ),
                ),
        )
        .into_any_element()
}

fn render_batch_summary(batch: &BatchState, cx: &mut Context<Workspace>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let runnable = batch.plan.runnable();
    let skipped: Vec<String> = batch
        .plan
        .skipped()
        .map(|(path, why)| format!("{} — {why}", crate::name(path)))
        .collect();
    let destination = match &batch.output {
        OutputPolicy::Sibling => "Beside each original".to_owned(),
        OutputPolicy::Folder(folder) => folder.display().to_string(),
    };
    let line = |text: String| div().text_size(px(11.)).text_color(muted).child(text);
    div()
        .debug_selector(|| "convert-batch-summary".into())
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(12.))
        .child(format!("{runnable} compatible · {} skipped", skipped.len()))
        .when(!skipped.is_empty(), |el| {
            el.child(
                div()
                    .id("convert-batch-skipped")
                    .debug_selector(|| "convert-batch-skipped".into())
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .children(skipped.into_iter().map(line)),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().min_w_0().truncate().child(destination))
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .gap_1()
                        .when(batch.output != OutputPolicy::Sibling, |el| {
                            el.child(
                                crate::ui::labeled_button(
                                    "convert-beside",
                                    gpui_component::Size::XSmall,
                                )
                                .label("Beside Originals")
                                .on_press(cx.listener(
                                    |this, _, _, cx| {
                                        this.convert_set_destination(None, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            crate::ui::labeled_button(
                                "convert-choose-folder",
                                gpui_component::Size::XSmall,
                            )
                            .label("Choose Folder…")
                            .on_press(cx.listener(|this, _, w, cx| {
                                this.convert_choose_folder(w, cx);
                            })),
                        ),
                ),
        )
        .child(
            Checkbox::new("convert-pack-zip")
                .label("Pack outputs into ZIP archive")
                .checked(batch.pack)
                .on_tick(cx.listener(|this, next: &bool, _, cx| {
                    this.convert_set_pack(*next, cx);
                })),
        )
        .children(batch.previews.iter().cloned().map(line))
        .when(runnable > batch.previews.len(), |el| {
            el.child(line(format!(
                "…and {} more",
                runnable - batch.previews.len()
            )))
        })
        .into_any_element()
}

fn render_option_field(
    field: OptionField,
    base_tab_index: isize,
    sheet: &ConvertSheet,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let key = field.key;
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let error = sheet.error_for(key).map(str::to_owned);
    let value = sheet.values.get(key);
    let inputs = sheet.field_inputs.get(key);

    // A rejected value is part of its field's name.
    let named = match &error {
        Some(message) => format!("{}, {message}", field.label),
        None => field.label.to_string(),
    };
    let control: AnyElement = match field.kind {
        OptionKind::Bool { default } => {
            let checked = value.and_then(OptionValue::as_bool).unwrap_or(default);
            Checkbox::new(gpui::SharedString::from(format!("convert-opt-{key}")))
                .tab_index(base_tab_index)
                .label(field.label)
                .checked(checked)
                .on_tick(cx.listener(move |this, next: &bool, _, cx| {
                    this.convert_set_value(key, OptionValue::Bool(*next), cx);
                }))
                .into_any_element()
        }
        OptionKind::EnumChoice { choices, default } => {
            let current = value.and_then(OptionValue::as_choice).unwrap_or(default);
            let choice_els: Vec<_> = choices
                .iter()
                .enumerate()
                .map(|(idx, &(choice_id, label))| {
                    let selected = current == choice_id;
                    div()
                        .id(gpui::SharedString::from(format!(
                            "convert-choice-{key}-{idx}"
                        )))
                        .role(gpui::Role::RadioButton)
                        .aria_label(format!("{}: {label}", field.label))
                        .aria_toggled(crate::ui::toggled(selected))
                        .px_2()
                        .py(px(2.))
                        .rounded(px(4.))
                        .border_1()
                        .text_size(px(11.))
                        .cursor_pointer()
                        .border_color(if selected {
                            cx.theme().accent
                        } else {
                            cx.theme().border
                        })
                        .bg(if selected {
                            cx.theme().secondary
                        } else {
                            cx.theme().background
                        })
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.convert_set_value(
                                key,
                                OptionValue::Choice(choice_id.to_owned()),
                                cx,
                            );
                        }))
                        .child(label)
                })
                .collect();
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(px(12.)).child(field.label))
                .child(div().flex().flex_wrap().gap_1().children(choice_els))
                .into_any_element()
        }
        OptionKind::IntRange { unit, .. } | OptionKind::FloatRange { unit, .. } => {
            let Some(inputs) = inputs else {
                return div().into_any_element();
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(px(12.)).child(field.label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w(px(140.))
                        .child(
                            div().flex_1().child(
                                Input::new(&inputs.primary)
                                    .aria_label(named.clone())
                                    .tab_index(base_tab_index)
                                    .xsmall(),
                            ),
                        )
                        .when(!unit.is_empty(), |el| {
                            el.child(div().text_size(px(11.)).text_color(muted).child(unit))
                        }),
                )
                .into_any_element()
        }
        OptionKind::ColorHex { .. } => {
            let Some(inputs) = inputs else {
                return div().into_any_element();
            };
            let swatch = value
                .and_then(OptionValue::as_text)
                .and_then(convert::parse_color_hex)
                .map(|[r, g, b]| {
                    gpui::rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b))
                });
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(px(12.)).child(field.label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w(px(150.))
                        .when_some(swatch, |el, color| {
                            el.child(
                                div()
                                    .size(px(16.))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(color),
                            )
                        })
                        .child(
                            div().flex_1().child(
                                Input::new(&inputs.primary)
                                    .aria_label(named.clone())
                                    .tab_index(base_tab_index)
                                    .xsmall(),
                            ),
                        ),
                )
                .into_any_element()
        }
        OptionKind::Text { .. } | OptionKind::PageRange { .. } | OptionKind::Secret => {
            let Some(inputs) = inputs else {
                return div().into_any_element();
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(px(12.)).child(field.label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w(px(200.))
                        .child(
                            div().flex_1().child(
                                Input::new(&inputs.primary)
                                    .aria_label(named.clone())
                                    .tab_index(base_tab_index)
                                    .xsmall(),
                            ),
                        )
                        .when(matches!(key, "wm_logo" | "cover" | "subtitle_file"), |el| {
                            el.child(
                                crate::ui::labeled_button(
                                    "convert-choose-logo",
                                    gpui_component::Size::XSmall,
                                )
                                .label("Choose…")
                                .tab_index(base_tab_index + 1)
                                .on_press(cx.listener(
                                    |this, _, w, cx| {
                                        this.convert_choose_image(key, w, cx);
                                    },
                                )),
                            )
                        }),
                )
                .into_any_element()
        }
        OptionKind::TimeRange { .. } | OptionKind::Dimensions { .. } => {
            let Some(inputs) = inputs else {
                return div().into_any_element();
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_size(px(12.)).child(field.label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .w(px(200.))
                        .child(
                            div().flex_1().child(
                                Input::new(&inputs.primary)
                                    .aria_label(named.clone())
                                    .tab_index(base_tab_index)
                                    .xsmall(),
                            ),
                        )
                        .when_some(inputs.secondary.as_ref(), |el, sec| {
                            el.child(div().text_color(muted).child("–")).child(
                                div().flex_1().child(
                                    Input::new(sec)
                                        .aria_label(format!("{named}, second value"))
                                        .tab_index(base_tab_index + 1)
                                        .xsmall(),
                                ),
                            )
                        }),
                )
                .into_any_element()
        }
    };

    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(control)
        .when_some(error, |el, message| {
            el.child(crate::ui::said(
                gpui::SharedString::from(format!("convert-error-said-{key}")),
                message.clone(),
                true,
            ))
            .child(
                div()
                    .debug_selector(move || format!("convert-error-{key}"))
                    .text_size(px(11.))
                    .text_color(danger)
                    .child(message),
            )
        })
        .into_any_element()
}
