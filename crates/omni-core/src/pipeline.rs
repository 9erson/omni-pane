//! Chained multi-step pipelines (#637): an ordered chain of local transforms,
//! optionally closed by one fan-in step over every per-item output.
//!
//! [`validate_pipeline`] checks the whole chain before anything touches disk
//! and yields a [`PipelinePlan`]; [`PipelinePlan::into_job`] runs it with every
//! intermediate inside one private [`JobStage`].

mod pdf;
mod run;
mod transforms;

use transforms::PdfAction;
pub use transforms::PdfFlattener;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::convert::{
    BatchSource, EngineTier, FidelityNote, FidelitySeverity, FormatCategory, FormatId,
    OperationKind, OptionValue, OptionValues, RouteProvider, SourceInfo, fidelity_notes,
    registry_routes, resolve_route_for_options, validate_options_for,
};
use crate::jobs::Collision;
use crate::media_transforms::{SourceImageFormat, source_format_for};
use crate::presets::{from_toml, without_secrets};
use crate::tools::ToolCapabilities;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

/// Where page numbers are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NumberAt {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    #[default]
    BottomCenter,
    BottomRight,
}

impl NumberAt {
    /// Its index in [`crate::pdf_stamp::ZONES`] order.
    fn zone(self) -> usize {
        self as usize
    }
}

fn first_number() -> u32 {
    1
}

fn allowed() -> bool {
    true
}

/// The name a target is saved under: its extension, or its label when the
/// extension belongs to another format (ALAC shares `.m4a`).
pub fn target_key(format: FormatId) -> String {
    let ext = format.extension();
    if FormatId::from_extension(ext) == Some(format) {
        ext.to_owned()
    } else {
        format.label().to_ascii_lowercase()
    }
}

/// The format [`target_key`] saved as `key`, or any of its extensions.
pub fn target_named(key: &str) -> Option<FormatId> {
    FormatId::ALL
        .iter()
        .copied()
        .find(|format| format.label().eq_ignore_ascii_case(key))
        .filter(|format| target_key(*format) == key.to_ascii_lowercase())
        .or_else(|| FormatId::from_extension(key))
}

/// One stage of a chain. [`Self::MergePdf`] and [`Self::Zip`] are fan-in
/// stages: ZIP comes last, and only PDF steps may follow a merge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PipelineStep {
    Convert {
        target: String,
        #[serde(default, serialize_with = "without_secrets")]
        options: BTreeMap<String, toml::Value>,
    },
    Optimize {
        #[serde(default, serialize_with = "without_secrets")]
        options: BTreeMap<String, toml::Value>,
    },
    /// Shrink to fit inside `width` × `height`, keeping the format.
    Resize {
        width: u32,
        height: u32,
    },
    Watermark {
        text: String,
        #[serde(default)]
        corner: Corner,
    },
    StripMetadata,
    /// Stamp a header or footer on every PDF page. `{n}`, `{n:06}`, `{total}`
    /// and `{filename}` are filled in.
    PageNumbers {
        text: String,
        #[serde(default)]
        at: NumberAt,
        #[serde(default = "first_number")]
        start: u32,
        /// One Bates sequence running through every file of the batch.
        #[serde(default)]
        bates: bool,
    },
    /// Bake annotations and form fields into the page.
    Flatten {
        #[serde(default)]
        print: bool,
    },
    /// Encrypt with a password asked for at run time and never stored.
    Protect {
        #[serde(default = "allowed")]
        printing: bool,
        #[serde(default = "allowed")]
        copying: bool,
        #[serde(default = "allowed")]
        annotating: bool,
        #[serde(default = "allowed")]
        assembly: bool,
        #[serde(default = "allowed")]
        forms: bool,
    },
    /// One PDF per range, every `every` pages, or per page.
    Split {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        ranges: String,
        #[serde(default)]
        every: usize,
    },
    MergePdf,
    Zip {
        /// Ask for a password when the pipeline runs. It is never stored.
        #[serde(default)]
        encrypt: bool,
    },
}

impl PipelineStep {
    pub fn is_fan_in(&self) -> bool {
        matches!(self, Self::MergePdf | Self::Zip { .. })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Convert { target, .. } => match target_named(target) {
                Some(format) => format!("Convert to {}", format.label()),
                None => format!("Convert to {target}"),
            },
            Self::Optimize { .. } => "Optimize".into(),
            Self::Resize { width, height } => format!("Resize to {width}×{height}"),
            Self::Watermark { .. } => "Watermark".into(),
            Self::StripMetadata => "Strip Metadata".into(),
            Self::PageNumbers { bates: false, .. } => "Page Numbers".into(),
            Self::PageNumbers { bates: true, .. } => "Bates Numbering".into(),
            Self::Flatten { .. } => "Flatten".into(),
            Self::Protect { .. } => "Protect".into(),
            Self::Split { .. } => "Split".into(),
            Self::MergePdf => "Merge into PDF".into(),
            Self::Zip { encrypt: false } => "Create ZIP".into(),
            Self::Zip { encrypt: true } => "Create Encrypted ZIP".into(),
        }
    }
}

/// How final outputs are named. Publication never overwrites either way.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputNaming {
    /// Appended to each per-item output stem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    /// Stem of the single fan-in output; the recipe name otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PipelineRecipe {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Accepted source extensions. Empty means whatever the first step takes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    pub steps: Vec<PipelineStep>,
    #[serde(skip_serializing_if = "is_default_naming")]
    pub naming: OutputNaming,
    /// Ships with the app; read-only.
    #[serde(skip)]
    pub builtin: bool,
}

fn is_default_naming(naming: &OutputNaming) -> bool {
    *naming == OutputNaming::default()
}

impl PipelineRecipe {
    /// Whether the first step can take `path`, from its name alone, so menus
    /// can call it freely.
    pub fn accepts_path(&self, path: &Path) -> bool {
        let info = SourceInfo::from_path_hint(path);
        self.accepts_source(info.as_ref())
            && match self.steps.first() {
                None => false,
                Some(PipelineStep::Zip { .. }) => true,
                Some(step) => info.is_some_and(|info| first_step_takes(step, &info)),
            }
    }

    fn accepts_source(&self, info: Option<&SourceInfo>) -> bool {
        self.sources.is_empty()
            || info.is_some_and(|info| {
                self.sources
                    .iter()
                    .any(|ext| FormatId::from_extension(ext) == Some(info.format))
            })
    }
}

fn first_step_takes(step: &PipelineStep, info: &SourceInfo) -> bool {
    let routed = |operation, target| {
        registry_routes().iter().any(|route| {
            route.operation == operation
                && route.target == target
                && route.provider.is_batchable()
                && route.supports_source(info)
        })
    };
    match step {
        PipelineStep::Convert { target, .. } => target_named(target)
            .is_some_and(|target| target != info.format && routed(OperationKind::Convert, target)),
        PipelineStep::Optimize { .. } => routed(OperationKind::Optimize, info.format),
        PipelineStep::Resize { .. } => writable_image(info.format),
        PipelineStep::Watermark { .. } => {
            info.format == FormatId::Pdf || writable_image(info.format)
        }
        PipelineStep::StripMetadata => info.format == FormatId::Pdf || strippable(info.format),
        PipelineStep::PageNumbers { .. }
        | PipelineStep::Flatten { .. }
        | PipelineStep::Protect { .. }
        | PipelineStep::Split { .. } => info.format == FormatId::Pdf,
        PipelineStep::MergePdf => mergeable(info.format),
        PipelineStep::Zip { .. } => true,
    }
}

/// Formats a pixel step can read and write back.
fn writable_image(format: FormatId) -> bool {
    use FormatId as F;
    matches!(
        format,
        F::Png | F::Jpeg | F::WebP | F::Bmp | F::Tiff | F::Gif | F::Heic | F::Avif | F::Jpeg2000
    ) && (cfg!(target_os = "macos")
        || matches!(format, F::Png | F::Jpeg | F::WebP | F::Bmp | F::Tiff))
}

fn strippable(format: FormatId) -> bool {
    source_format_for(Path::new(&format!("x.{}", format.extension())))
        .is_some_and(|f: SourceImageFormat| !f.is_native_decode_only())
}

fn mergeable(format: FormatId) -> bool {
    format == FormatId::Pdf || format.category() == FormatCategory::Image
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanIn {
    MergePdf,
    Zip { encrypt: bool },
}

impl FanIn {
    fn extension(self) -> &'static str {
        match self {
            Self::MergePdf => "pdf",
            Self::Zip { .. } => "zip",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Route {
        target: FormatId,
        provider: RouteProvider,
        engine: EngineTier,
        values: OptionValues,
    },
    Watermark {
        text: String,
        corner: Corner,
        format: FormatId,
    },
    Strip,
    Pdf(PdfAction),
}

#[derive(Clone, Debug, PartialEq)]
struct PlannedStep {
    label: String,
    action: Action,
    /// The format this step writes.
    output: FormatId,
}

#[derive(Clone, Debug, PartialEq)]
struct PlannedItem {
    source: PathBuf,
    /// The linear steps to run, or why this file is left out.
    steps: Result<Vec<PlannedStep>, String>,
}

/// A validated pipeline over concrete files.
#[derive(Clone, Debug, PartialEq)]
pub struct PipelinePlan {
    name: String,
    items: Vec<PlannedItem>,
    fan_in: Option<FanIn>,
    /// PDF steps run on the merged document.
    after: Vec<PlannedStep>,
    naming: OutputNaming,
    /// Distinct disclosures across every step.
    pub notes: Vec<FidelityNote>,
    /// Linear steps plus the fan-in stage.
    step_count: usize,
    /// Where outputs go; beside each original otherwise.
    output_dir: Option<PathBuf>,
    /// What publication does when a wanted name is taken.
    collision: Collision,
}

impl PipelinePlan {
    /// Write every output into `folder`.
    pub fn set_output_dir(&mut self, folder: PathBuf) {
        self.output_dir = Some(folder);
    }

    /// Fail an output whose name is taken instead of numbering around it.
    pub fn refuse_collisions(&mut self) {
        self.collision = Collision::Refuse;
    }

    /// `(source, wanted output)`; one pair, for the first file, after a fan-in.
    pub fn planned_outputs(&self) -> Vec<(&Path, PathBuf)> {
        let runnable = self.items.iter().filter(|i| i.steps.is_ok());
        match self.fan_in {
            Some(fan_in) => runnable
                .take(1)
                .map(|item| {
                    let output = self.fan_in_output(&item.source, fan_in);
                    (item.source.as_path(), output)
                })
                .collect(),
            None => runnable
                .filter_map(|item| {
                    let format = item.steps.as_ref().ok()?.last()?.output;
                    let output = self.item_output(&item.source, format);
                    Some((item.source.as_path(), output))
                })
                .collect(),
        }
    }

    /// `path`'s name in the chosen folder, if there is one.
    fn placed(&self, path: PathBuf) -> PathBuf {
        match (&self.output_dir, path.file_name()) {
            (Some(folder), Some(name)) => folder.join(name),
            _ => path,
        }
    }

    pub fn needs_password(&self) -> bool {
        matches!(self.fan_in, Some(FanIn::Zip { encrypt: true }))
            || self
                .all_steps()
                .any(|step| matches!(step.action, Action::Pdf(PdfAction::Protect(_))))
    }

    /// Whether a step needs the app's PDFium to run.
    pub fn needs_flattener(&self) -> bool {
        self.all_steps()
            .any(|step| matches!(step.action, Action::Pdf(PdfAction::Flatten(_))))
    }

    fn all_steps(&self) -> impl Iterator<Item = &PlannedStep> {
        self.items
            .iter()
            .flat_map(|item| item.steps.iter().flatten())
            .chain(&self.after)
    }

    pub fn runnable(&self) -> usize {
        self.items.iter().filter(|i| i.steps.is_ok()).count()
    }

    pub fn skipped(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.items.iter().filter_map(|item| {
            let reason = item.steps.as_ref().err()?;
            Some((item.source.as_path(), reason.as_str()))
        })
    }

    /// The output names the run would use now, before collision numbering.
    pub fn wanted_outputs(&self) -> Vec<PathBuf> {
        self.planned_outputs().into_iter().map(|(_, p)| p).collect()
    }

    fn item_output(&self, source: &Path, format: FormatId) -> PathBuf {
        let name = output_name(source, format, self.naming.suffix.as_deref());
        self.placed(source.with_file_name(name))
    }

    fn fan_in_output(&self, first: &Path, fan_in: FanIn) -> PathBuf {
        let stem = self.naming.name.as_deref().unwrap_or(&self.name);
        let stem = crate::jobs::sanitize_name(stem);
        self.placed(first.with_file_name(format!("{stem}.{}", fan_in.extension())))
    }
}

/// `source`'s name carried to `format`, never equal to the source's own name.
fn output_name(source: &Path, format: FormatId, suffix: Option<&str>) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let ext = format.extension();
    let name = format!("{stem}{}.{ext}", suffix.unwrap_or_default());
    let same = source
        .file_name()
        .is_some_and(|own| own.to_string_lossy().eq_ignore_ascii_case(&name));
    if same {
        format!("{stem}-processed.{ext}")
    } else {
        name
    }
}

/// Why a step cannot take a file.
enum Refusal {
    /// The format does not fit: a skip at step one, an invalid chain later.
    Format(String),
    /// Wrong whatever the file, such as bad options.
    Chain(String),
    /// A local engine the step needs is not installed.
    Engine(String),
}

impl Refusal {
    /// As the error of the step at `index`, which no file choice can fix.
    fn at(self, index: usize) -> PipelineError {
        let missing_engine = matches!(self, Self::Engine(_));
        let (Self::Format(reason) | Self::Chain(reason) | Self::Engine(reason)) = self;
        PipelineError {
            message: format!("Step {}: {reason}", index + 1),
            missing_engine,
        }
    }
}

/// Why a whole pipeline cannot run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelineError {
    pub message: String,
    pub missing_engine: bool,
}

impl From<String> for PipelineError {
    fn from(message: String) -> Self {
        Self {
            message,
            missing_engine: false,
        }
    }
}

/// Check the whole chain against `sources` without writing anything.
pub fn validate_pipeline(
    recipe: &PipelineRecipe,
    sources: &[BatchSource],
    caps: &ToolCapabilities,
) -> Result<PipelinePlan, String> {
    check_pipeline(recipe, sources, caps).map_err(|error| error.message)
}

/// [`validate_pipeline`], telling a missing engine apart.
pub fn check_pipeline(
    recipe: &PipelineRecipe,
    sources: &[BatchSource],
    caps: &ToolCapabilities,
) -> Result<PipelinePlan, PipelineError> {
    if recipe.steps.is_empty() {
        return Err(String::from("Add at least one step").into());
    }
    check_order(&recipe.steps)?;
    let fan_in_at = recipe.steps.iter().position(PipelineStep::is_fan_in);
    let linear = &recipe.steps[..fan_in_at.unwrap_or(recipe.steps.len())];
    let fan_in = match fan_in_at.map(|at| &recipe.steps[at]) {
        Some(PipelineStep::MergePdf) => Some(FanIn::MergePdf),
        Some(PipelineStep::Zip { encrypt }) => Some(FanIn::Zip { encrypt: *encrypt }),
        _ => None,
    };

    let mut notes = Vec::new();
    let mut items = Vec::with_capacity(sources.len());
    for source in sources {
        let steps = plan_item(recipe, linear, fan_in, source, caps, &mut notes)?;
        items.push(PlannedItem {
            source: source.path.clone(),
            steps,
        });
    }
    if !items.iter().any(|item| item.steps.is_ok()) {
        let reason = items
            .iter()
            .find_map(|item| item.steps.as_ref().err())
            .cloned()
            .unwrap_or_else(|| "No file is selected".into());
        return Err(format!("No file can run this pipeline: {reason}").into());
    }
    // Steps after a merge see one PDF.
    let mut after = Vec::new();
    if let Some(at) = fan_in_at {
        let merged = SourceInfo::new(FormatId::Pdf);
        for (index, step) in recipe.steps.iter().enumerate().skip(at + 1) {
            let (action, output) = plan_step(step, index, &merged, caps, &mut notes)
                .map_err(|refusal| refusal.at(index))?;
            if !matches!(action, Action::Pdf(_)) {
                return Err(format!(
                    "Step {}: “{}” cannot follow a merge",
                    index + 1,
                    step.label()
                )
                .into());
            }
            after.push(PlannedStep {
                label: step.label(),
                action,
                output,
            });
        }
    }
    match fan_in {
        Some(FanIn::MergePdf) => note(
            &mut notes,
            FidelitySeverity::Info,
            "Merged PDF",
            "Images become one page each at one point per pixel, without metadata.",
        ),
        Some(FanIn::Zip { encrypt: true }) => note(
            &mut notes,
            FidelitySeverity::Info,
            "AES-256 ZIP",
            "Contents are encrypted; file names stay readable.",
        ),
        _ => {}
    }
    Ok(PipelinePlan {
        name: recipe.name.clone(),
        items,
        fan_in,
        after,
        naming: recipe.naming.clone(),
        notes,
        step_count: recipe.steps.len(),
        output_dir: None,
        collision: Collision::NumberFrom(1),
    })
}

/// The rules that hold whatever the files are.
fn check_order(steps: &[PipelineStep]) -> Result<(), PipelineError> {
    let count = |wanted: fn(&PipelineStep) -> bool| steps.iter().filter(|s| wanted(s)).count();
    if count(|s| matches!(s, PipelineStep::Protect { .. })) > 1 {
        return Err(String::from("Protect the PDF only once").into());
    }
    if count(|s| matches!(s, PipelineStep::MergePdf)) > 1 {
        return Err(String::from("Merge only once").into());
    }
    let rest = steps.iter().take(steps.len().saturating_sub(1));
    for step in rest {
        let why = match step {
            PipelineStep::Zip { .. } => "combines every file",
            PipelineStep::Protect { .. } => "locks the PDF",
            PipelineStep::Split { .. } => "writes several files",
            _ => continue,
        };
        return Err(format!("“{}” {why}, so it must be the last step", step.label()).into());
    }
    Ok(())
}

fn note(
    notes: &mut Vec<FidelityNote>,
    severity: FidelitySeverity,
    title: &str,
    detail: impl Into<String>,
) {
    let note = FidelityNote {
        severity,
        title: title.into(),
        detail: detail.into(),
    };
    if !notes.contains(&note) {
        notes.push(note);
    }
}

fn plan_item(
    recipe: &PipelineRecipe,
    linear: &[PipelineStep],
    fan_in: Option<FanIn>,
    source: &BatchSource,
    caps: &ToolCapabilities,
    notes: &mut Vec<FidelityNote>,
) -> Result<Result<Vec<PlannedStep>, String>, PipelineError> {
    // A ZIP with no transforms takes any readable file.
    let zips_as_is = linear.is_empty() && matches!(fan_in, Some(FanIn::Zip { .. }));
    let info = match &source.info {
        Some(info) if source.problem.is_none() => Some(info),
        _ if zips_as_is && source.path.is_file() => None,
        _ => {
            return Ok(Err(source
                .problem
                .clone()
                .unwrap_or_else(|| "Unsupported format".into())));
        }
    };
    if !recipe.accepts_source(info) {
        return Ok(Err("Not accepted by this pipeline".into()));
    }
    let Some(info) = info else {
        return Ok(Ok(Vec::new()));
    };
    let mut current = info.clone();
    let mut planned = Vec::with_capacity(linear.len());
    for (index, step) in linear.iter().enumerate() {
        match plan_step(step, index, &current, caps, notes) {
            Ok((action, output)) => {
                let animated = current.is_animated && keeps_frames(&action, current.format);
                planned.push(PlannedStep {
                    label: step.label(),
                    action,
                    output,
                });
                let mut next = SourceInfo::new(output);
                next.has_alpha = current.has_alpha && output.supports_alpha();
                next.duration_ms = current.duration_ms;
                next.is_animated = animated;
                current = next;
            }
            Err(Refusal::Format(reason)) if index == 0 => return Ok(Err(reason)),
            Err(Refusal::Format(reason)) => {
                return Err(
                    format!("Step {} cannot follow step {index}: {reason}", index + 1).into(),
                );
            }
            Err(refusal) => return Err(refusal.at(index)),
        }
    }
    if fan_in == Some(FanIn::MergePdf) && !mergeable(current.format) {
        let reason = format!("{} cannot be merged into a PDF", current.format.label());
        return if linear.is_empty() {
            Ok(Err(reason))
        } else {
            Err(format!("Step {}: {reason}", linear.len() + 1).into())
        };
    }
    Ok(Ok(planned))
}

/// Whether a step run over an animated `input` writes every frame.
fn keeps_frames(action: &Action, input: FormatId) -> bool {
    let animates = |f: FormatId| matches!(f, FormatId::Gif | FormatId::WebP);
    match action {
        Action::Route { target, .. } => animates(input) && animates(*target),
        Action::Strip => true,
        Action::Watermark { .. } | Action::Pdf(_) => false,
    }
}

fn plan_step(
    step: &PipelineStep,
    index: usize,
    info: &SourceInfo,
    caps: &ToolCapabilities,
    notes: &mut Vec<FidelityNote>,
) -> Result<(Action, FormatId), Refusal> {
    let format = info.format;
    match step {
        PipelineStep::Convert { target, options } => {
            let target = target_named(target)
                .ok_or_else(|| Refusal::Chain(format!("Unknown target “{target}”")))?;
            // Mid-chain, an image "converted" to its own format is re-encoded.
            let reencode = index > 0 && target == format && writable_image(format);
            let routed_as = if reencode {
                let other = if format == FormatId::Png {
                    FormatId::Jpeg
                } else {
                    FormatId::Png
                };
                SourceInfo::new(other)
            } else if target == format
                && format != FormatId::Plist
                && format.category() != FormatCategory::Video
            {
                return Err(Refusal::Format(format!("Already {}", format.label())));
            } else {
                info.clone()
            };
            routed(
                &routed_as,
                OperationKind::Convert,
                target,
                options,
                info,
                caps,
                notes,
            )
        }
        PipelineStep::Optimize { options } => {
            let (action, output) = routed(
                info,
                OperationKind::Optimize,
                format,
                options,
                info,
                caps,
                notes,
            )?;
            // A PDF is compressed in memory, like every other PDF step.
            match action {
                Action::Route {
                    provider: RouteProvider::PdfCompress,
                    values,
                    ..
                } => Ok((
                    Action::Pdf(PdfAction::Compress(
                        crate::pdf_compress::Settings::from_values(&values),
                    )),
                    output,
                )),
                action => Ok((action, output)),
            }
        }
        PipelineStep::Resize { width, height } => {
            if *width == 0 || *height == 0 {
                return Err(Refusal::Chain("Enter a size of at least 1 pixel".into()));
            }
            // Resizing a GIF or WebP rewrites every frame.
            let flattens = !matches!(format, FormatId::Gif | FormatId::WebP);
            pixel_step(info, "resized", flattens, notes)?;
            let mut values = same_format_values(format);
            values.insert("fit".into(), OptionValue::Choice("max".into()));
            values.insert(
                "fit_size".into(),
                OptionValue::Dimensions {
                    width: *width,
                    height: *height,
                    lock_aspect: false,
                },
            );
            Ok((
                Action::Route {
                    target: format,
                    provider: RouteProvider::Image { target: format },
                    engine: EngineTier::BuiltIn,
                    values,
                },
                format,
            ))
        }
        PipelineStep::Watermark { text, corner } => {
            let text = text.trim();
            if text.is_empty() || text.chars().count() > 120 {
                return Err(Refusal::Chain(
                    "Watermark text is 1 to 120 characters".into(),
                ));
            }
            if format == FormatId::Pdf {
                return Ok((
                    Action::Pdf(PdfAction::Watermark {
                        text: text.to_owned(),
                        corner: *corner,
                    }),
                    format,
                ));
            }
            pixel_step(info, "watermarked", true, notes)?;
            note(
                notes,
                FidelitySeverity::Info,
                "Watermark",
                "The text is burned into the pixels of the new copy.",
            );
            Ok((
                Action::Watermark {
                    text: text.to_owned(),
                    corner: *corner,
                    format,
                },
                format,
            ))
        }
        PipelineStep::PageNumbers {
            text,
            at,
            start,
            bates,
        } => {
            let text = text.trim();
            if text.is_empty() || text.chars().count() > 120 {
                return Err(Refusal::Chain(
                    "Page number text is 1 to 120 characters".into(),
                ));
            }
            pdf_only(info, "numbered")?;
            Ok((
                Action::Pdf(PdfAction::Number {
                    text: text.to_owned(),
                    at: *at,
                    start: *start,
                    bates: *bates,
                }),
                format,
            ))
        }
        PipelineStep::Flatten { print } => {
            pdf_only(info, "flattened")?;
            let mode = if *print {
                crate::pdf_flatten::FlattenMode::Print
            } else {
                crate::pdf_flatten::FlattenMode::Display
            };
            Ok((Action::Pdf(PdfAction::Flatten(mode)), format))
        }
        PipelineStep::Protect {
            printing,
            copying,
            annotating,
            assembly,
            forms,
        } => {
            pdf_only(info, "protected")?;
            let allowed = [*printing, *copying, *annotating, *assembly, *forms];
            if allowed != [true; 5] {
                note(
                    notes,
                    FidelitySeverity::Info,
                    "Restrictions",
                    "A random owner password is used and not kept, so restrictions cannot be lifted.",
                );
            }
            Ok((Action::Pdf(PdfAction::Protect(allowed)), format))
        }
        PipelineStep::Split { ranges, every } => {
            pdf_only(info, "split")?;
            let ranges = ranges.trim();
            let mode = if !ranges.is_empty() {
                // Checked against each document's page count when it runs.
                crate::pdf_split::parse_ranges(ranges, 100_000)
                    .map_err(|_| Refusal::Chain("Use page ranges such as 1-4, 10".into()))?;
                crate::pdf_split::SplitMode::Ranges {
                    ranges: ranges.to_owned(),
                    merge: false,
                }
            } else if *every > 0 {
                crate::pdf_split::SplitMode::Every(*every)
            } else {
                crate::pdf_split::SplitMode::Burst
            };
            Ok((Action::Pdf(PdfAction::Split(mode)), format))
        }
        PipelineStep::StripMetadata if format == FormatId::Pdf => {
            Ok((Action::Pdf(PdfAction::Strip), format))
        }
        PipelineStep::StripMetadata => {
            if !strippable(format) {
                return Err(Refusal::Format(format!(
                    "Metadata cannot be stripped from {}",
                    format.label()
                )));
            }
            note(
                notes,
                FidelitySeverity::Info,
                "Metadata stripped",
                "EXIF, XMP, and IPTC metadata are omitted from the new copy.",
            );
            Ok((Action::Strip, format))
        }
        PipelineStep::MergePdf | PipelineStep::Zip { .. } => {
            Err(Refusal::Chain("A fan-in step must be last".into()))
        }
    }
}

fn pdf_only(info: &SourceInfo, verb: &str) -> Result<(), Refusal> {
    if info.format == FormatId::Pdf {
        Ok(())
    } else {
        Err(Refusal::Format(format!(
            "{} cannot be {verb}; this step takes PDFs",
            info.format.label()
        )))
    }
}

fn pixel_step(
    info: &SourceInfo,
    verb: &str,
    flattens: bool,
    notes: &mut Vec<FidelityNote>,
) -> Result<(), Refusal> {
    let format = info.format;
    if !writable_image(format) {
        return Err(Refusal::Format(format!(
            "{} cannot be {verb}",
            format.label()
        )));
    }
    if info.is_animated && flattens {
        note(
            notes,
            FidelitySeverity::Warning,
            "Animation will be flattened",
            "Only the first frame is written.",
        );
    }
    if format.is_lossy() {
        note(
            notes,
            FidelitySeverity::Warning,
            "Lossy re-encode",
            format!("{} pixels are compressed again.", format.label()),
        );
    }
    note(
        notes,
        FidelitySeverity::Info,
        "Metadata stripped",
        "EXIF, XMP, and IPTC metadata are omitted from the new copy.",
    );
    Ok(())
}

/// Encoder settings for a step that keeps its input's format.
fn same_format_values(format: FormatId) -> OptionValues {
    let mut values = OptionValues::new();
    values.insert("quality".into(), OptionValue::Int(92));
    values.insert(
        "lossless".into(),
        OptionValue::Bool(format == FormatId::WebP),
    );
    values
}

fn routed(
    routed_as: &SourceInfo,
    operation: OperationKind,
    target: FormatId,
    options: &BTreeMap<String, toml::Value>,
    info: &SourceInfo,
    caps: &ToolCapabilities,
    notes: &mut Vec<FidelityNote>,
) -> Result<(Action, FormatId), Refusal> {
    let refused = || {
        Refusal::Format(match operation {
            OperationKind::Optimize => format!("{} cannot be optimized", info.format.label()),
            _ => format!(
                "{} cannot be converted to {}",
                info.format.label(),
                target.label()
            ),
        })
    };
    let resolved = resolve_route_for_options(routed_as, operation, target, options.keys(), caps)
        .filter(|r| r.route.provider.is_batchable())
        .ok_or_else(refused)?;
    if let Some(reason) = resolved.availability.reason() {
        return Err(Refusal::Engine(reason.to_owned()));
    }
    let route = resolved.route;
    let mut values = route.schema.defaults(info);
    for (key, value) in options {
        let field = route
            .schema
            .fields
            .iter()
            .find(|field| field.key == key)
            .ok_or_else(|| Refusal::Chain(format!("Unknown option {key}")))?;
        let value = from_toml(field.kind, value)
            .ok_or_else(|| Refusal::Chain(format!("{} has the wrong type", field.label)))?;
        values.insert(key.clone(), value);
    }
    if let Err(errors) = validate_options_for(&route.schema, info, &values)
        && let Some(error) = errors.first()
    {
        return Err(Refusal::Chain(error.message.clone()));
    }
    if let RouteProvider::Video { target } = route.provider {
        crate::video_convert::plan(target, &values, info.duration_ms).map_err(Refusal::Chain)?;
    }
    for found in fidelity_notes(&route, info, &values) {
        if !notes.contains(&found) {
            notes.push(found);
        }
    }
    Ok((
        Action::Route {
            target,
            provider: route.provider,
            engine: route.engine,
            values,
        },
        target,
    ))
}

/// The read-only starter recipes.
pub fn builtin_recipes() -> Vec<PipelineRecipe> {
    let images = |exts: &[&str]| exts.iter().map(|e| (*e).to_owned()).collect();
    vec![
        PipelineRecipe {
            id: "builtin-recipe-web-zip".into(),
            name: "Web Photos ZIP".into(),
            description: "Resize to 1600 px, convert to WebP and bundle".into(),
            sources: images(&["png", "jpg", "tiff", "bmp"]),
            steps: vec![
                PipelineStep::Resize {
                    width: 1600,
                    height: 1600,
                },
                PipelineStep::Convert {
                    target: "webp".into(),
                    options: [
                        ("lossless".to_owned(), toml::Value::Boolean(false)),
                        ("quality".to_owned(), toml::Value::Integer(80)),
                    ]
                    .into(),
                },
                PipelineStep::Zip { encrypt: false },
            ],
            naming: OutputNaming::default(),
            builtin: true,
        },
        PipelineRecipe {
            id: "builtin-recipe-images-pdf".into(),
            name: "Images to PDF".into(),
            description: "One page per image, in selection order".into(),
            sources: images(&["png", "jpg", "tiff", "bmp", "webp", "heic", "heif"]),
            steps: vec![PipelineStep::MergePdf],
            naming: OutputNaming::default(),
            builtin: true,
        },
    ]
}

#[cfg(test)]
mod pdf_tests;

/// Shared job and output helpers for the pipeline test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use crate::jobs::{Job, JobItemOutcome, JobQueue};

    /// Run `job` alone on a fresh queue and return its outcomes.
    pub(crate) fn run(job: Job) -> Vec<JobItemOutcome> {
        let mut queue = JobQueue::default();
        let id = queue.enqueue(job, 0);
        for run in queue.start_ready(0) {
            let report = run.run();
            queue.finish(id, report, 0);
        }
        queue.get(id).unwrap().outcomes().to_vec()
    }

    /// Every entry of `dir`, sorted.
    pub(crate) fn listing(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}
#[cfg(test)]
mod tests;
