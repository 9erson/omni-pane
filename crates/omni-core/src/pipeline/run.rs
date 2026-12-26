//! Running a [`PipelinePlan`]: every intermediate lives in the job's private
//! stage, and only final outputs are published.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::transforms::{self, PdfAction, StepContext};
use super::{Action, Corner, FanIn, PdfFlattener, PipelinePlan, PlannedItem, PlannedStep, pdf};
use crate::archive_create::{self, Entry};
use crate::convert::{FormatId, OperationKind, OptionValues, RouteProvider, Secret, exec};
use crate::jobs::{
    ConcurrencyClass, Job, JobContext, JobItemOutcome, JobKind, JobStage, publish_no_clobber,
};
use crate::media_transforms::strip_metadata_image;
use crate::route_executor::{self, Route, Source};
use crate::tools::ToolRegistry;
use crate::watermark::{self, Anchor, Mark, Placement, WatermarkSpec};

impl PipelinePlan {
    /// One managed job. `password` is required exactly when
    /// [`PipelinePlan::needs_password`] says so, and lives only in the job.
    pub fn into_job(
        self,
        tools: &'static ToolRegistry,
        password: Option<Secret>,
    ) -> Result<Job, String> {
        self.into_job_with(tools, password, None)
    }

    /// [`Self::into_job`] with the PDFium a Flatten step needs.
    pub fn into_job_with(
        self,
        tools: &'static ToolRegistry,
        password: Option<Secret>,
        flatten: Option<PdfFlattener>,
    ) -> Result<Job, String> {
        if self.needs_password() && password.as_ref().is_none_or(|p| p.reveal().is_empty()) {
            return Err("Enter a password".into());
        }
        if self.needs_flattener() && flatten.is_none() {
            return Err("Flatten runs only inside Omni Pane".into());
        }
        let run = Run {
            tools,
            password,
            flatten,
            bates: OnceLock::new(),
            losses: Mutex::default(),
        };
        let heavy = self
            .items
            .iter()
            .flat_map(|item| item.steps.iter().flatten())
            .any(|step| {
                matches!(
                    step.action,
                    Action::Route { provider, engine, .. }
                        if route_executor::concurrency_class(provider, engine)
                            == ConcurrencyClass::HeavyExclusive
                )
            });
        let class = if heavy {
            ConcurrencyClass::HeavyExclusive
        } else {
            ConcurrencyClass::CpuBounded
        };
        let title = format!("Pipeline: {}", self.name);
        let Some(fan_in) = self.fan_in else {
            let sources = self.items.iter().map(|i| i.source.clone()).collect();
            return Ok(Job::new(
                JobKind::Pipeline,
                class,
                title,
                sources,
                move |ctx, source| self.run_linear(ctx, &run, source),
            ));
        };
        let first = self
            .items
            .iter()
            .find(|item| item.steps.is_ok())
            .map(|item| item.source.clone())
            .ok_or("No file can run this pipeline")?;
        Ok(Job::new(
            JobKind::Pipeline,
            class,
            title,
            vec![first],
            move |ctx, first| self.run_fan_in(ctx, &run, first, fan_in),
        ))
    }

    /// Pages the files before `source` take in the batch's Bates sequence.
    fn bates_offset(&self, run: &Run, source: &Path) -> u32 {
        let numbered = |item: &PlannedItem| {
            item.steps.as_ref().is_ok_and(|steps| {
                steps.iter().any(|step| {
                    matches!(
                        step.action,
                        Action::Pdf(PdfAction::Number { bates: true, .. })
                    )
                })
            })
        };
        let offsets = run.bates.get_or_init(|| {
            let mut next = 0u32;
            self.items
                .iter()
                .map(|item| {
                    let at = next;
                    if numbered(item)
                        && let Ok(bytes) = crate::pdf_compress::load_file(&item.source)
                    {
                        next = next.saturating_add(transforms::page_count(&bytes).unwrap_or(0));
                    }
                    (item.source.clone(), at)
                })
                .collect()
        });
        offsets
            .iter()
            .find(|(path, _)| path == source)
            .map_or(0, |(_, at)| *at)
    }

    fn run_linear(&self, ctx: &JobContext, run: &Run, source: &Path) -> Result<(), String> {
        let item = self
            .items
            .iter()
            .find(|item| item.source == source)
            .ok_or("Not part of this pipeline")?;
        let steps = match &item.steps {
            Ok(steps) => steps,
            Err(reason) => {
                ctx.skip(reason.clone());
                return Ok(());
            }
        };
        let format = steps.last().ok_or("Add at least one step")?.output;
        let wanted = self.item_output(source, format);
        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
        let data = self.run_steps(ctx, run, &stage, item, steps)?;
        self.finish(ctx, run, &stage, source, data, steps, &wanted)?;
        if let Some(note) = run.loss_note() {
            ctx.completion_message(note);
        }
        Ok(())
    }

    /// Publish what a chain produced, returning the single output if there is
    /// one.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        ctx: &JobContext,
        run: &Run,
        stage: &JobStage,
        source: &Path,
        data: Data,
        steps: &[PlannedStep],
        wanted: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let last = steps.last().map(|step| &step.action);
        let bytes = match data {
            Data::File(path) => return ctx.publish(&path, wanted, self.collision).map(Some),
            Data::Bytes(bytes) => bytes,
        };
        let staged = stage.file(&wanted.file_name().unwrap_or_default().to_string_lossy());
        if let Some(Action::Pdf(PdfAction::Split(mode))) = last {
            let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
            let (parts, losses) = transforms::split(&bytes, mode, &stem, &|| ctx.check())?;
            run.lose(losses);
            // Every part is staged first, so a failure publishes none.
            let mut files = Vec::with_capacity(parts.len());
            for (name, part) in parts {
                let file = stage.file(&name);
                std::fs::write(&file, part).map_err(|e| e.to_string())?;
                files.push((file, name));
            }
            ctx.check()?;
            // Not `ctx.publish`: cancelling now would leave only some parts.
            for (file, name) in files {
                let output =
                    publish_no_clobber(&file, &wanted.with_file_name(name), self.collision)
                        .map_err(|e| e.to_string())?;
                ctx.record(JobItemOutcome::Written {
                    source: source.to_path_buf(),
                    bytes: std::fs::metadata(&output).map_or(0, |m| m.len()),
                    output,
                });
            }
            return Ok(None);
        }
        let protected = matches!(last, Some(Action::Pdf(PdfAction::Protect(_))));
        transforms::verify(&bytes, protected)?;
        std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
        ctx.publish(&staged, wanted, self.collision).map(Some)
    }

    /// Run one item's chain. PDF steps pass bytes along in memory; anything
    /// else works on files inside `stage`. A final Split is left to `finish`.
    fn run_steps(
        &self,
        ctx: &JobContext,
        run: &Run,
        stage: &JobStage,
        item: &PlannedItem,
        steps: &[PlannedStep],
    ) -> Result<Data, String> {
        let name = item
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stem = item
            .source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let mut data = Data::File(item.source.clone());
        for (index, step) in steps.iter().enumerate() {
            ctx.check()?;
            ctx.step(format!(
                "Step {}/{}: {} · {name}",
                index + 1,
                self.step_count,
                step.label
            ));
            if let Action::Pdf(action) = &step.action {
                let bytes = match data {
                    Data::File(path) => crate::pdf_compress::load_file(&path)?,
                    Data::Bytes(bytes) => bytes,
                };
                data = Data::Bytes(match action {
                    PdfAction::Split(_) => bytes,
                    action => {
                        let bates_offset = self.bates_offset(run, &item.source);
                        run.apply(ctx, bytes, action, &name, bates_offset)?
                    }
                });
                continue;
            }
            let input = match data {
                Data::File(path) => path,
                Data::Bytes(bytes) => {
                    let path = stage.file(&format!("bytes{index}-{stem}.pdf"));
                    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                    path
                }
            };
            let output = stage.file(&format!(
                "step{}-{stem}.{}",
                index + 1,
                step.output.extension()
            ));
            match &step.action {
                Action::Route {
                    target,
                    provider,
                    engine,
                    values,
                } => {
                    let route = Route {
                        provider: *provider,
                        target: *target,
                        // A step's own size change is not reported.
                        operation: OperationKind::Convert,
                        engine: *engine,
                    };
                    single_output(ctx, run.tools, route, &input, values, &output)?;
                }
                Action::Watermark {
                    text,
                    corner,
                    format,
                } => {
                    let pixels = stage.file(&format!("mark{}-{stem}.png", index + 1));
                    watermark(&input, &pixels, text, *corner)?;
                    encode(&pixels, &output, *format)?;
                }
                Action::Strip => {
                    strip_metadata_image(&input, &output)?;
                }
                Action::Pdf(_) => {}
            }
            data = Data::File(output);
        }
        Ok(data)
    }

    fn run_fan_in(
        &self,
        ctx: &JobContext,
        run: &Run,
        first: &Path,
        fan_in: FanIn,
    ) -> Result<(), String> {
        let wanted = self.fan_in_output(first, fan_in);
        let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
        // (original, artifact, name inside the archive), in selection order.
        let mut collected: Vec<(&Path, PathBuf, String)> = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            ctx.check()?;
            ctx.fraction(index as f32 / (self.items.len() + 1) as f32);
            let source = item.source.clone();
            let steps = match &item.steps {
                Ok(steps) => steps,
                Err(reason) => {
                    ctx.record(JobItemOutcome::Skipped {
                        source,
                        reason: reason.clone(),
                    });
                    continue;
                }
            };
            let done = self
                .run_steps(ctx, run, &stage, item, steps)
                .and_then(|data| {
                    let artifact = match data {
                        Data::File(path) => path,
                        Data::Bytes(bytes) => {
                            let path = stage.file(&format!("item{index}.pdf"));
                            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                            path
                        }
                    };
                    if fan_in == FanIn::MergePdf {
                        // Checked now so one bad file fails alone.
                        pdf::check(&artifact)?;
                    } else {
                        File::open(&artifact).map_err(|e| e.to_string())?;
                    }
                    Ok(artifact)
                });
            match done {
                Ok(artifact) => {
                    let name = match steps.last() {
                        Some(last) => super::output_name(
                            &item.source,
                            last.output,
                            self.naming.suffix.as_deref(),
                        ),
                        None => item
                            .source
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    };
                    collected.push((&item.source, artifact, name));
                }
                // Cancellation is not a failure of this file.
                Err(message) if ctx.is_cancelled() => return Err(message),
                Err(message) => ctx.record(JobItemOutcome::Failed { source, message }),
            }
        }
        if collected.is_empty() {
            return Err("No file could be processed; nothing was written".into());
        }
        ctx.check()?;
        let label = match fan_in {
            FanIn::MergePdf => "Merge into PDF",
            FanIn::Zip { .. } => "Create ZIP",
        };
        ctx.step(format!(
            "Step {}/{}: {label} · {} files",
            self.step_count - self.after.len(),
            self.step_count,
            collected.len()
        ));
        let staged = stage.file(&wanted.file_name().unwrap_or_default().to_string_lossy());
        let data = match fan_in {
            FanIn::MergePdf => {
                let inputs: Vec<&Path> = collected.iter().map(|c| c.1.as_path()).collect();
                if self.after.is_empty() {
                    run.lose(pdf::merge(&inputs, &staged, &|| ctx.check())?);
                    Data::File(staged)
                } else {
                    let (bytes, losses) = pdf::merged(&inputs, &|| ctx.check())?;
                    run.lose(losses);
                    Data::Bytes(self.run_after(ctx, run, bytes, &wanted)?)
                }
            }
            FanIn::Zip { encrypt } => {
                let password = run
                    .password
                    .as_ref()
                    .filter(|_| encrypt)
                    .map(Secret::reveal);
                write_zip(ctx, &collected, &staged, password)?;
                Data::File(staged)
            }
        };
        let used = collected.len();
        let Some(output) = self.finish(ctx, run, &stage, first, data, &self.after, &wanted)? else {
            if let Some(note) = run.loss_note() {
                ctx.completion_message(note);
            }
            return Ok(());
        };
        let mut message = format!(
            "Created {} from {used} of {} files",
            output.file_name().unwrap_or_default().to_string_lossy(),
            self.items.len()
        );
        if let Some(note) = run.loss_note() {
            message = format!("{message} · {note}");
        }
        ctx.completion_message(message);
        Ok(())
    }

    /// The steps that follow a merge.
    fn run_after(
        &self,
        ctx: &JobContext,
        run: &Run,
        mut bytes: Vec<u8>,
        wanted: &Path,
    ) -> Result<Vec<u8>, String> {
        let name = wanted.file_name().unwrap_or_default().to_string_lossy();
        let first = self.step_count - self.after.len();
        for (index, step) in self.after.iter().enumerate() {
            ctx.check()?;
            ctx.step(format!(
                "Step {}/{}: {} · {name}",
                first + index + 1,
                self.step_count,
                step.label
            ));
            match &step.action {
                Action::Pdf(PdfAction::Split(_)) => {}
                Action::Pdf(action) => bytes = run.apply(ctx, bytes, action, &name, 0)?,
                _ => return Err("Only PDF steps can follow a merge".into()),
            }
        }
        Ok(bytes)
    }
}

/// Run `route` from `input` into the not yet existing `output`, inside the
/// pipeline's stage. A step passes on exactly one file.
fn single_output(
    ctx: &JobContext,
    tools: &ToolRegistry,
    route: Route,
    input: &Path,
    values: &OptionValues,
    output: &Path,
) -> Result<(), String> {
    let parent = output.parent().unwrap_or_else(|| Path::new("."));
    let stage = JobStage::new_in(parent).map_err(|e| e.to_string())?;
    let done = route_executor::execute(
        ctx,
        tools,
        route,
        Source::file(input),
        values,
        &stage,
        output,
    )?;
    match done.outputs.as_slice() {
        [only] => std::fs::rename(&only.path, output).map_err(|e| e.to_string()),
        _ if matches!(route.provider, RouteProvider::Slides { .. }) => {
            Err("A multi-slide result cannot feed a pipeline step".into())
        }
        _ => Err("A multi-page result cannot feed a pipeline step".into()),
    }
}

/// What one job run needs beyond its plan.
struct Run {
    tools: &'static ToolRegistry,
    password: Option<Secret>,
    flatten: Option<PdfFlattener>,
    bates: OnceLock<Vec<(PathBuf, u32)>>,
    /// Gathered across a batch, so the last message names them all.
    losses: Mutex<pdf::Losses>,
}

impl Run {
    fn lose(&self, losses: pdf::Losses) {
        self.losses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(losses);
    }

    fn loss_note(&self) -> Option<String> {
        let losses = self.losses.lock().unwrap_or_else(|e| e.into_inner());
        let names: Vec<_> = losses.iter().copied().collect();
        (!names.is_empty()).then(|| format!("not carried over: {}", names.join(", ")))
    }

    fn apply(
        &self,
        ctx: &JobContext,
        bytes: Vec<u8>,
        action: &PdfAction,
        file_name: &str,
        bates_offset: u32,
    ) -> Result<Vec<u8>, String> {
        transforms::apply(
            bytes,
            action,
            &StepContext {
                file_name,
                bates_offset,
                password: self.password.as_ref(),
                flatten: self.flatten.as_ref(),
                check: &|| ctx.check(),
            },
        )
    }
}

/// A chain's work so far.
enum Data {
    File(PathBuf),
    Bytes(Vec<u8>),
}

fn write_zip(
    ctx: &JobContext,
    entries: &[(&Path, PathBuf, String)],
    staged: &Path,
    password: Option<&str>,
) -> Result<(), String> {
    let mut taken = std::collections::HashSet::new();
    let entries = entries
        .iter()
        .map(|(_, artifact, name)| {
            Entry::file(artifact, archive_create::unique_name(name, &mut taken))
        })
        .collect::<Result<Vec<_>, _>>()?;
    archive_create::pack_zip(ctx, &entries, staged, password.map(Secret::from))
}

pub(super) fn corner_anchor(corner: Corner) -> Anchor {
    match corner {
        Corner::TopLeft => Anchor::TopLeft,
        Corner::TopRight => Anchor::TopRight,
        Corner::BottomLeft => Anchor::BottomLeft,
        Corner::BottomRight => Anchor::BottomRight,
    }
}

/// Write `source`'s pixels with `text` in `corner` to the PNG `pixels`.
fn watermark(source: &Path, pixels: &Path, text: &str, corner: Corner) -> Result<(), String> {
    let mut canvas = watermark::load(source)?;
    let anchor = corner_anchor(corner);
    let spec = WatermarkSpec {
        mark: Mark::Text {
            content: text.to_owned(),
            font_size: None,
            color: [255, 255, 255],
        },
        placement: Placement::Anchor(anchor),
        opacity: 0.8,
        rotation_deg: 0.0,
        margin_px: None,
    };
    watermark::apply(&mut canvas, &spec)?;
    canvas.save(pixels).map_err(|e| e.to_string())
}

/// Re-encode the watermarked PNG in the chain's current format.
fn encode(pixels: &Path, output: &Path, format: FormatId) -> Result<(), String> {
    let values: OptionValues = super::same_format_values(format);
    exec::execute_image(pixels, output, format, &values)
}
