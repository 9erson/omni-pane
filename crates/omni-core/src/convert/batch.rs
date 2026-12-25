//! Batch planning and execution (#624): one plan for a homogeneous or mixed
//! multi-file selection, with per-item skip reasons, and the [`Job`] that runs
//! it. Callers probe the selection once with [`BatchSource::probe`], call
//! [`plan_batch`] as options change, then submit [`BatchPlan::into_job`].

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::{
    EngineTier, FidelityNote, FormatCategory, FormatId, OperationKind, OptionSchema, OptionValues,
    RouteProvider, SourceInfo, TargetOption, ValidationError, available_targets_for_source,
    base_output_name, engine_choices, exec, fidelity_notes, registry_routes, resolve_route,
    resolve_route_for_options, schema, target_option,
};
use crate::archive_create::Entry;
use crate::jobs::{
    Collision, ConcurrencyClass, Job, JobContext, JobItemOutcome, JobKind, JobStage,
};
use crate::media_transforms::{short_size, size_delta_summary};
use crate::route_executor::{self, Route, Source};
use crate::tools::ToolCapabilities;

/// One selected path, inspected once. `problem` is set when it can never be
/// converted, whatever the operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchSource {
    pub path: PathBuf,
    pub info: Option<SourceInfo>,
    pub problem: Option<String>,
}

impl BatchSource {
    pub fn probe(path: &Path) -> Self {
        let checked = match std::fs::metadata(path) {
            Err(_) => Err("File not found".to_owned()),
            Ok(meta) if meta.is_dir() => Err("Folders are not converted".to_owned()),
            Ok(meta) if !meta.is_file() => Err("Not a regular file".to_owned()),
            Ok(_) => std::fs::File::open(path)
                .map_err(|e| format!("Cannot be read: {e}"))
                .and_then(|_| {
                    SourceInfo::from_path(path).ok_or_else(|| "Unsupported format".to_owned())
                }),
        };
        let (info, problem) = match checked {
            Ok(info) => (Some(info), None),
            Err(problem) => (None, Some(problem)),
        };
        Self {
            path: path.to_path_buf(),
            info,
            problem,
        }
    }
}

/// Whether any of `paths` has a runnable route for `operation`. Extension-only,
/// so menus and palette gating can call it freely.
pub fn batch_applicable(paths: &[PathBuf], operation: OperationKind) -> bool {
    let routes = registry_routes();
    paths.iter().any(|path| {
        !path.is_dir()
            && SourceInfo::from_path_hint(path).is_some_and(|info| {
                // `Watermark Image…` is for images; video has its own command.
                if operation == OperationKind::Watermark
                    && info.format.category() == FormatCategory::Video
                {
                    return false;
                }
                routes.iter().any(|route| {
                    route.operation == operation
                        && route.provider.is_batchable()
                        && route.supports_source(&info)
                        && (operation != OperationKind::Convert || converts(&info, route.target))
                })
            })
    })
}

/// Converting to the source's own format only makes sense for plist rewrites.
fn converts(info: &SourceInfo, target: FormatId) -> bool {
    target != info.format
        || matches!(info.format, FormatId::Csv | FormatId::Tsv | FormatId::Plist)
        || info.format.category() == FormatCategory::Video
}

/// Targets at least one source can be converted to, most widely applicable
/// first. Empty for `Optimize`, where every file keeps its own format.
pub fn batch_targets(
    sources: &[BatchSource],
    operation: OperationKind,
    caps: &ToolCapabilities,
) -> Vec<TargetOption> {
    if matches!(
        operation,
        OperationKind::Optimize | OperationKind::Watermark
    ) {
        return Vec::new();
    }
    let mut targets: Vec<(TargetOption, usize)> = Vec::new();
    for info in sources.iter().filter_map(|s| s.info.as_ref()) {
        for option in available_targets_for_source(info, operation, caps) {
            let Some(option) = unattended(info, option, caps) else {
                continue;
            };
            match targets.iter_mut().find(|(t, _)| t.target == option.target) {
                Some((existing, count)) => {
                    *count += 1;
                    if !existing.is_available() && option.is_available() {
                        *existing = option;
                    }
                }
                None => targets.push((option, 1)),
            }
        }
    }
    targets.sort_by_key(|(t, count)| (!t.is_available(), std::cmp::Reverse(*count)));
    targets.into_iter().map(|(t, _)| t).collect()
}

/// `option` as a batch can run it: itself, or else the first other engine
/// that needs no open tab.
fn unattended(
    info: &SourceInfo,
    option: TargetOption,
    caps: &ToolCapabilities,
) -> Option<TargetOption> {
    if option.provider.is_batchable() {
        return Some(option);
    }
    engine_choices(info, option.operation, option.target, caps)
        .into_iter()
        .filter_map(|engine| {
            target_option(info, option.operation, option.target, Some(engine), caps)
        })
        .find(|other| other.provider.is_batchable())
}

/// Where a batch writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OutputPolicy {
    /// Beside each original.
    #[default]
    Sibling,
    Folder(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BatchRequest {
    pub operation: OperationKind,
    /// Required for `Convert`; ignored for `Optimize`.
    pub target: Option<FormatId>,
    pub values: OptionValues,
    pub output: OutputPolicy,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemPlan {
    Run {
        target: FormatId,
        provider: RouteProvider,
        /// Wanted path before collision numbering.
        wanted: PathBuf,
        /// The route's defaults overlaid with the requested values.
        values: OptionValues,
    },
    Skip(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BatchItem {
    pub source: PathBuf,
    pub plan: ItemPlan,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BatchPlan {
    pub operation: OperationKind,
    pub items: Vec<BatchItem>,
    /// The union of the planned routes' option fields.
    pub schema: OptionSchema,
    /// Distinct disclosures across the planned items.
    pub notes: Vec<FidelityNote>,
    values: OptionValues,
    /// What publication does when a wanted name is taken.
    collision: Collision,
}

/// Plan `request` over `sources`. Every source appears in the plan, in order,
/// either to run or with the reason it is skipped.
pub fn plan_batch(
    sources: &[BatchSource],
    request: &BatchRequest,
    caps: &ToolCapabilities,
) -> BatchPlan {
    plan_batch_with_engine(sources, request, None, caps)
}

/// [`plan_batch`] with the engine the user picked. A source that engine cannot
/// convert is skipped and says so.
pub fn plan_batch_with_engine(
    sources: &[BatchSource],
    request: &BatchRequest,
    engine: Option<EngineTier>,
    caps: &ToolCapabilities,
) -> BatchPlan {
    let operation = request.operation;
    let mut fields = Vec::new();
    let mut keys = BTreeSet::new();
    let mut notes: Vec<FidelityNote> = Vec::new();
    let items = sources
        .iter()
        .map(|source| {
            let plan = match plan_item(source, request, engine, caps) {
                Ok((route, info)) => {
                    for field in &route.schema.fields {
                        if keys.insert(field.key) {
                            fields.push(*field);
                        }
                    }
                    let mut values = route.schema.defaults(&info);
                    values.extend(request.values.clone());
                    let invalid = match route.provider {
                        RouteProvider::Video { target } => {
                            crate::video_convert::plan(target, &values, info.duration_ms).err()
                        }
                        _ => None,
                    };
                    if let Some(reason) = invalid {
                        return BatchItem {
                            source: source.path.clone(),
                            plan: ItemPlan::Skip(reason),
                        };
                    }
                    for note in fidelity_notes(&route, &info, &values) {
                        if !notes.contains(&note) {
                            notes.push(note);
                        }
                    }
                    let wanted = match &request.output {
                        OutputPolicy::Sibling => {
                            super::wanted_output_path(&source.path, operation, route.target)
                        }
                        OutputPolicy::Folder(folder) => {
                            folder.join(base_output_name(&source.path, operation, route.target))
                        }
                    };
                    ItemPlan::Run {
                        target: route.target,
                        provider: route.provider,
                        wanted,
                        values,
                    }
                }
                Err(reason) => ItemPlan::Skip(reason),
            };
            BatchItem {
                source: source.path.clone(),
                plan,
            }
        })
        .collect();
    BatchPlan {
        operation,
        items,
        schema: OptionSchema::new(fields),
        notes,
        values: request.values.clone(),
        collision: Collision::NumberFrom(1),
    }
}

fn plan_item(
    source: &BatchSource,
    request: &BatchRequest,
    engine: Option<EngineTier>,
    caps: &ToolCapabilities,
) -> Result<(super::ConversionRoute, SourceInfo), String> {
    if let Some(problem) = &source.problem {
        return Err(problem.clone());
    }
    let info = source.info.as_ref().ok_or("Unsupported format")?;
    let format = info.format.label();
    let target = match request.operation {
        OperationKind::Optimize | OperationKind::Watermark => info.format,
        _ => {
            let target = request.target.ok_or("No target format selected")?;
            if !converts(info, target) {
                return Err(format!("Already {format}"));
            }
            target
        }
    };
    let resolved = match engine {
        Some(engine)
            if !engine_choices(info, request.operation, target, caps).contains(&engine) =>
        {
            return Err(format!(
                "{} cannot make this conversion",
                engine.badge_label()
            ));
        }
        Some(engine) => resolve_route(info, request.operation, target, Some(engine), caps),
        None => {
            resolve_route_for_options(info, request.operation, target, request.values.keys(), caps)
        }
    };
    // The default may need an open tab while another engine does not.
    let resolved = match resolved {
        Some(found) if engine.is_none() && !found.route.provider.is_batchable() => {
            engine_choices(info, request.operation, target, caps)
                .into_iter()
                .filter_map(|other| {
                    resolve_route(info, request.operation, target, Some(other), caps)
                })
                .find(|other| other.route.provider.is_batchable())
        }
        found => found,
    };
    let resolved = resolved
        .filter(|r| r.route.provider.is_batchable())
        .ok_or_else(|| match request.operation {
            OperationKind::Optimize => format!("{format} cannot be optimized"),
            OperationKind::Watermark => format!("{format} cannot be watermarked"),
            _ => format!("{format} cannot be converted to {}", target.label()),
        })?;
    if let Some(reason) = resolved.availability.reason() {
        return Err(reason.to_owned());
    }
    Ok((resolved.route, info.clone()))
}

/// `wanted`, or its first numbered name neither on disk nor in `taken`, which
/// then claims it.
pub fn claim_free(wanted: &Path, taken: &mut BTreeSet<PathBuf>) -> PathBuf {
    let free = |p: &PathBuf| !taken.contains(p) && p.symlink_metadata().is_err();
    let mut output = wanted.to_path_buf();
    if !free(&output) {
        let (stem, ext) = crate::archive_convert::split_name(wanted);
        let ext = ext.unwrap_or_default();
        if let Some(numbered) = (1..10_000u32)
            .map(|n| wanted.with_file_name(format!("{stem}-{n}.{ext}")))
            .find(|p| free(p))
        {
            output = numbered;
        }
    }
    taken.insert(output.clone());
    output
}

impl BatchPlan {
    pub fn runnable(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.plan, ItemPlan::Run { .. }))
            .count()
    }

    /// `(source, reason)` for every member that will not run.
    pub fn skipped(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.items.iter().filter_map(|item| match &item.plan {
            ItemPlan::Skip(reason) => Some((item.source.as_path(), reason.as_str())),
            ItemPlan::Run { .. } => None,
        })
    }

    /// Append a naming suffix to every planned output (#626).
    pub fn apply_suffix(&mut self, suffix: &str) {
        for item in &mut self.items {
            if let ItemPlan::Run { wanted, .. } = &mut item.plan {
                *wanted = super::suffixed_path(wanted, suffix);
            }
        }
    }

    /// Fail an item whose name is taken instead of numbering around it.
    pub fn refuse_collisions(&mut self) {
        self.collision = Collision::Refuse;
    }

    /// Field errors for the values the plan was built with.
    pub fn validate(&self) -> Result<(), Vec<ValidationError>> {
        schema::validate_options(&self.schema, &self.defaulted_values())
    }

    fn defaulted_values(&self) -> OptionValues {
        let info = SourceInfo::new(FormatId::PlainText);
        let mut values = self.schema.defaults(&info);
        values.extend(self.values.clone());
        values
    }

    /// The output paths the first `limit` runnable items would get right now:
    /// existing files and earlier items of this batch are numbered around.
    pub fn preview_outputs(&self, limit: usize) -> Vec<(&Path, PathBuf)> {
        let mut taken = BTreeSet::new();
        self.items
            .iter()
            .filter_map(|item| match &item.plan {
                ItemPlan::Run { wanted, .. } => Some((item.source.as_path(), wanted)),
                ItemPlan::Skip(_) => None,
            })
            .take(limit)
            .map(|(source, wanted)| (source, claim_free(wanted, &mut taken)))
            .collect()
    }

    /// Where [`Self::into_packed_job`] writes: in the chosen folder, or
    /// beside the first file that can run.
    pub fn packed_output(&self) -> Option<PathBuf> {
        self.items.iter().find_map(|item| match &item.plan {
            ItemPlan::Run { wanted, .. } => Some(wanted.with_file_name("Converted.zip")),
            ItemPlan::Skip(_) => None,
        })
    }

    /// Like [`Self::into_job`], but every output lands in one ZIP and nothing
    /// else is written.
    pub fn into_packed_job(self) -> Result<Job, String> {
        let wanted = self.packed_output().ok_or("No file can be converted")?;
        let collision = self.collision;
        let class = self.concurrency_class();
        let first = self.items.first().map(|i| i.source.clone());
        Ok(Job::new(
            JobKind::BatchConvert,
            class,
            "Batch into ZIP",
            first.into_iter().collect(),
            move |ctx, _| run_packed(ctx, &self.items, &wanted, collision),
        ))
    }

    fn concurrency_class(&self) -> ConcurrencyClass {
        let heavy = self.items.iter().any(|item| {
            matches!(
                item.plan,
                ItemPlan::Run {
                    provider: RouteProvider::Audio { .. }
                        | RouteProvider::Video { .. }
                        | RouteProvider::Ffmpeg { .. }
                        | RouteProvider::Office { .. }
                        | RouteProvider::Slides { .. },
                    ..
                }
            )
        });
        if heavy {
            ConcurrencyClass::HeavyExclusive
        } else {
            ConcurrencyClass::CpuBounded
        }
    }

    /// One managed job over every member: runnable items convert, the rest are
    /// recorded as skipped, and failures stay isolated and retryable.
    pub fn into_job(self) -> Job {
        let operation = self.operation;
        let collision = self.collision;
        let class = self.concurrency_class();
        let mut targets = BTreeSet::new();
        for item in &self.items {
            if let ItemPlan::Run { target, .. } = &item.plan {
                targets.insert(*target);
            }
        }
        let compressing = self.items.iter().all(|item| {
            matches!(
                item.plan,
                ItemPlan::Run {
                    provider: RouteProvider::PdfCompress,
                    ..
                } | ItemPlan::Skip(_)
            )
        });
        let title = match (operation, targets.first()) {
            (OperationKind::Convert, Some(target)) => {
                format!("Batch Convert to {}", target.label())
            }
            (OperationKind::Watermark, _) => "Batch Watermark".to_owned(),
            _ if compressing => "Compress PDFs".to_owned(),
            _ => "Batch Optimize".to_owned(),
        };
        let count = self.items.len();
        let sources: Vec<PathBuf> = self.items.iter().map(|i| i.source.clone()).collect();
        let plans: HashMap<PathBuf, ItemPlan> =
            self.items.into_iter().map(|i| (i.source, i.plan)).collect();
        // Running (files, bytes before, bytes after, already optimized) of an
        // Optimize batch.
        let totals = std::sync::Mutex::new((0u64, 0u64, 0u64, 0u64));
        Job::new(
            JobKind::BatchConvert,
            class,
            title,
            sources,
            move |ctx, source| match plans.get(source) {
                Some(ItemPlan::Run {
                    target,
                    provider,
                    wanted,
                    values,
                }) => {
                    let ran = run_item(ctx, source, *target, *provider, wanted, values, collision)?;
                    if operation == OperationKind::Optimize {
                        let len = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
                        let mut totals = totals.lock().unwrap_or_else(|e| e.into_inner());
                        totals.0 += 1;
                        totals.1 += len(source);
                        totals.2 += len(&ran.output);
                        totals.3 += u64::from(ran.already_optimized);
                        let mut message = format!(
                            "Optimized {} of {count} files ({})",
                            totals.0,
                            size_delta_summary(totals.1, totals.2)
                        );
                        if totals.1 > totals.2 {
                            let saved = short_size(totals.1 - totals.2);
                            message.push_str(&format!(" · saved {saved}"));
                        }
                        message.push_str(&already_optimized_note(totals.3));
                        ctx.completion_message(message);
                    }
                    Ok(())
                }
                Some(ItemPlan::Skip(reason)) => {
                    ctx.skip(reason.clone());
                    Ok(())
                }
                None => Err("Not part of this batch".into()),
            },
        )
    }
}

/// Convert every runnable item inside one private stage, then publish the ZIP.
/// A failing file is reported and left out.
fn run_packed(
    ctx: &JobContext,
    items: &[BatchItem],
    wanted: &Path,
    collision: Collision,
) -> Result<(), String> {
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    let mut taken = std::collections::HashSet::new();
    let mut entries = Vec::new();
    let mut converted = 0;
    let mut already_optimized = 0;
    // Each file's stage lives until the ZIP is packed.
    let mut stages = Vec::new();
    for (index, item) in items.iter().enumerate() {
        ctx.check()?;
        ctx.fraction(index as f32 / (items.len() + 1) as f32);
        let source = item.source.clone();
        let ItemPlan::Run {
            target,
            provider,
            wanted,
            values,
        } = &item.plan
        else {
            if let ItemPlan::Skip(reason) = &item.plan {
                ctx.record(JobItemOutcome::Skipped {
                    source,
                    reason: reason.clone(),
                });
            }
            continue;
        };
        ctx.step(format!("Converting {}/{}", index + 1, items.len()));
        match stage_outputs(
            ctx,
            &stage,
            index,
            item,
            (*target, *provider),
            wanted,
            values,
            &mut stages,
            &mut already_optimized,
        ) {
            Ok(files) => {
                converted += 1;
                for (file, name) in files {
                    let name = crate::archive_create::unique_name(&name, &mut taken);
                    entries.push(Entry::file(&file, name)?);
                }
            }
            // Cancellation is not a failure of this file.
            Err(message) if ctx.is_cancelled() => return Err(message),
            Err(message) => ctx.record(JobItemOutcome::Failed { source, message }),
        }
    }
    if entries.is_empty() {
        return Err("No file could be converted; nothing was written".into());
    }
    ctx.check()?;
    ctx.step("Creating ZIP");
    let name = wanted.file_name().ok_or("Missing file name")?;
    let staged = stage.file(&name.to_string_lossy());
    crate::archive_create::pack_zip(ctx, &entries, &staged, None)?;
    let output = ctx.publish(&staged, wanted, collision)?;
    ctx.completion_message(format!(
        "Created {} from {converted} of {} files{}",
        output.file_name().unwrap_or_default().to_string_lossy(),
        items.len(),
        already_optimized_note(already_optimized)
    ));
    Ok(())
}

/// One item's outputs inside `stage`, each with the name it takes in the ZIP.
fn stage_outputs(
    ctx: &JobContext,
    stage: &JobStage,
    index: usize,
    item: &BatchItem,
    (target, provider): (FormatId, RouteProvider),
    wanted: &Path,
    values: &OptionValues,
    stages: &mut Vec<JobStage>,
    already_optimized: &mut u64,
) -> Result<Vec<(PathBuf, String)>, String> {
    let name_of = |path: &Path| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| "Missing file name".to_owned())
    };
    // Equal names from different folders must not collide on disk.
    let folder = stage.path().join(format!("item{index}"));
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    let tools = crate::tools::registry();
    if let RouteProvider::Vector { op, target } = provider {
        // A vector source may yield several pages.
        let pages = JobStage::new_in(&folder).map_err(|e| e.to_string())?;
        let made = crate::vector_convert::execute(
            op,
            target,
            &item.source,
            &pages,
            values,
            tools,
            &|| ctx.is_cancelled(),
        )?;
        return made
            .files
            .iter()
            .map(|file| {
                // Out of the page stage before it removes itself.
                let kept = folder.join(name_of(file)?);
                std::fs::rename(file, &kept).map_err(|e| e.to_string())?;
                let name = if made.files.len() == 1 {
                    name_of(wanted)?
                } else {
                    name_of(&kept)?
                };
                Ok((kept, name))
            })
            .collect();
    }
    if let RouteProvider::Book { target } = provider {
        let pages = JobStage::new_in(&folder).map_err(|e| e.to_string())?;
        let made = crate::book_convert::execute(
            ctx,
            tools,
            &item.source,
            None,
            target,
            values,
            &pages,
            wanted,
        )?;
        return made
            .into_iter()
            .map(|(file, name)| {
                let kept = folder.join(&name);
                std::fs::rename(file, &kept).map_err(|e| e.to_string())?;
                Ok((kept, name))
            })
            .collect();
    }
    if let RouteProvider::Slides { target } = provider {
        let pages = JobStage::new_in(&folder).map_err(|e| e.to_string())?;
        let files = crate::slides::convert(tools, &item.source, target, values, &pages, &|| {
            ctx.is_cancelled()
        })?;
        return files
            .iter()
            .map(|file| {
                let kept = folder.join(name_of(file)?);
                std::fs::rename(file, &kept).map_err(|e| e.to_string())?;
                let name = if files.len() == 1 {
                    name_of(wanted)?
                } else {
                    name_of(&kept)?
                };
                Ok((kept, name))
            })
            .collect();
    }
    let own = JobStage::new_in(&folder).map_err(|e| e.to_string())?;
    let route = Route {
        provider,
        target,
        operation: OperationKind::Convert,
    };
    let done = route_executor::execute(
        ctx,
        tools,
        route,
        Source::file(&item.source),
        values,
        &own,
        wanted,
    )?;
    stages.push(own);
    *already_optimized += u64::from(done.already_optimized());
    Ok(done
        .outputs
        .into_iter()
        .map(|output| (output.path, output.name))
        .collect())
}

/// What one batch item wrote.
struct Ran {
    output: PathBuf,
    already_optimized: bool,
}

/// The suffix counting files compression could not shrink.
fn already_optimized_note(count: u64) -> String {
    match count {
        0 => String::new(),
        _ => format!(" · {count} already optimized"),
    }
}

fn run_item(
    ctx: &JobContext,
    source: &Path,
    target: FormatId,
    provider: RouteProvider,
    wanted: &Path,
    values: &OptionValues,
    collision: Collision,
) -> Result<Ran, String> {
    let wrote = |output| Ran {
        output,
        already_optimized: false,
    };
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    if let RouteProvider::Vector { op, target } = provider {
        let staged = crate::vector_convert::execute(
            op,
            target,
            source,
            &stage,
            values,
            crate::tools::registry(),
            &|| ctx.is_cancelled(),
        )?;
        if let Some(note) = &staged.note {
            ctx.completion_message(note.clone());
        }
        return crate::vector_convert::publish(ctx, &staged, wanted, collision).map(wrote);
    }
    if let RouteProvider::Book { target } = provider {
        let made = crate::book_convert::execute(
            ctx,
            crate::tools::registry(),
            source,
            None,
            target,
            values,
            &stage,
            wanted,
        )?;
        let mut output = None;
        for (staged, name) in made {
            output = Some(ctx.publish(&staged, &wanted.with_file_name(name), collision)?);
        }
        return output
            .map(wrote)
            .ok_or_else(|| "Nothing was written".into());
    }
    if let RouteProvider::Slides { target } = provider {
        let tools = crate::tools::registry();
        let files = crate::slides::convert(tools, source, target, values, &stage, &|| {
            ctx.is_cancelled()
        })?;
        return crate::slides::publish(ctx, &files, wanted, collision).map(wrote);
    }
    let route = Route {
        provider,
        target,
        // The batch reports its own running total for Optimize.
        operation: OperationKind::Convert,
    };
    let tools = crate::tools::registry();
    let done = route_executor::execute(
        ctx,
        tools,
        route,
        Source::file(source),
        values,
        &stage,
        wanted,
    )?;
    let output = route_executor::publish(ctx, &done.outputs, wanted, collision)?;
    if let Some(note) = done.message(&output) {
        ctx.completion_message(note);
    }
    Ok(Ran {
        output,
        already_optimized: done.already_optimized(),
    })
}

/// Run one resolved route from `source` into the not yet existing `staged`
/// file, which must sit in a private [`JobStage`].
pub(crate) fn produce(
    ctx: &JobContext,
    tools: &crate::tools::ToolRegistry,
    source: &Path,
    target: FormatId,
    provider: RouteProvider,
    values: &OptionValues,
    staged: &Path,
) -> Result<(), String> {
    match provider {
        RouteProvider::Image { .. }
        | RouteProvider::PdfStamp
        | RouteProvider::ImagesToPdf
        | RouteProvider::TextExport { .. }
        | RouteProvider::Table { .. }
        | RouteProvider::PdfCompress
        | RouteProvider::Archive { .. }
        | RouteProvider::Font { .. } => {
            let parent = staged.parent().unwrap_or_else(|| Path::new("."));
            let stage = JobStage::new_in(parent).map_err(|e| e.to_string())?;
            let route = Route {
                provider,
                target,
                // Callers that stage one file report their own totals.
                operation: OperationKind::Convert,
            };
            let done = route_executor::execute(
                ctx,
                tools,
                route,
                Source::file(source),
                values,
                &stage,
                staged,
            )?;
            match done.outputs.as_slice() {
                [only] => std::fs::rename(&only.path, staged).map_err(|e| e.to_string()),
                _ => Err("A multi-file result cannot feed a pipeline step".into()),
            }
        }
        RouteProvider::Office { engine, target } => {
            crate::office_convert::execute(tools, engine, source, target, staged, &|| {
                ctx.is_cancelled()
            })
        }
        RouteProvider::Audio { target } => {
            let parent = staged.parent().unwrap_or_else(|| Path::new("."));
            let (_stage, made) =
                exec::execute_audio(source, parent, target, values, &|| ctx.is_cancelled())?;
            // Move it out before the audio stage removes itself.
            std::fs::rename(made, staged).map_err(|e| e.to_string())
        }
        RouteProvider::Video { target } => crate::video_convert::execute(
            source,
            staged,
            target,
            values,
            &|| ctx.is_cancelled(),
            &|fraction| ctx.fraction(fraction),
        ),
        RouteProvider::Ffmpeg { target } => crate::video_convert::ffmpeg::execute(
            tools,
            source,
            staged,
            target,
            values,
            &|| ctx.is_cancelled(),
            &|fraction| ctx.fraction(fraction),
        ),
        RouteProvider::Vector { op, target } => {
            // Single-output callers only: [`run_item`] publishes every page.
            let parent = staged.parent().unwrap_or_else(|| Path::new("."));
            let stage = JobStage::new_in(parent).map_err(|e| e.to_string())?;
            let made =
                crate::vector_convert::execute(op, target, source, &stage, values, tools, &|| {
                    ctx.is_cancelled()
                })?;
            match made.files.as_slice() {
                [only] => std::fs::rename(only, staged).map_err(|e| e.to_string()),
                _ => Err("A multi-page result cannot feed a pipeline step".into()),
            }
        }
        RouteProvider::Slides { target } => {
            // Single-output callers only: [`run_item`] publishes every slide.
            let parent = staged.parent().unwrap_or_else(|| Path::new("."));
            let stage = JobStage::new_in(parent).map_err(|e| e.to_string())?;
            let files = crate::slides::convert(tools, source, target, values, &stage, &|| {
                ctx.is_cancelled()
            })?;
            match files.as_slice() {
                [only] => std::fs::rename(only, staged).map_err(|e| e.to_string()),
                _ => Err("A multi-slide result cannot feed a pipeline step".into()),
            }
        }
        RouteProvider::Book { target } => {
            let parent = staged.parent().unwrap_or_else(|| Path::new("."));
            let stage = JobStage::new_in(parent).map_err(|e| e.to_string())?;
            let made = crate::book_convert::execute(
                ctx, tools, source, None, target, values, &stage, staged,
            )?;
            match made.as_slice() {
                [(only, _)] => std::fs::rename(only, staged).map_err(|e| e.to_string()),
                _ => Err("A multi-page result cannot feed a pipeline step".into()),
            }
        }
        RouteProvider::WebPdf => return Err("Export to PDF one file at a time".into()),
        RouteProvider::Capture | RouteProvider::Website => {
            return Err("Capture one page at a time".into());
        }
        RouteProvider::Still { .. } => return Err("Not a conversion step".into()),
        RouteProvider::Viewer { .. } | RouteProvider::PdfExport(_) => {
            return Err("Export one file at a time".into());
        }
        RouteProvider::PlannedOnly => {
            Err(format!("{} output is not available yet", target.label()))
        }
    }
}

#[cfg(test)]
mod tests;
