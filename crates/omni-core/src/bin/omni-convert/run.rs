//! `convert` and `run-preset`: plan with the app's planners, refuse taken
//! names, then run the job on the app's queue.

use std::collections::BTreeSet;
use std::io::{BufRead as _, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use omni_core::convert::{
    BatchPlan, BatchRequest, BatchSource, EngineAvailability, FormatId, ItemPlan, OperationKind,
    OptionKind, OptionSchema, OptionValue, OptionValues, OutputPolicy, Secret, SourceInfo,
    claim_free, plan_batch, resolve_route, resolve_route_for_options, validate_options_for,
};
use omni_core::jobs::{Job, JobItemOutcome, JobQueue};
use omni_core::pipeline::{PipelineRecipe, check_pipeline, target_named};
use omni_core::presets::{ConvertPreset, PresetLibrary};
use omni_core::tools::{ToolCapabilities, registry};
use serde_json::{Value, json};

use crate::args::Args;
use crate::report::{self, Failure, Report};

const NOT_ACCEPTED: &str = "Not accepted by this preset";

pub fn convert(args: &Args, report: &mut Report) -> Result<(), Failure> {
    let name = args.to.as_deref().unwrap_or_default();
    let target = target_named(name)
        .ok_or_else(|| Failure::usage(format!("Unknown target “{name}”; see list-formats")))?;
    run_batch(args, OperationKind::Convert, Some(target), None, report)
}

pub fn preset(args: &Args, library: &PresetLibrary, report: &mut Report) -> Result<(), Failure> {
    let wanted = args.preset.to_lowercase();
    let preset = library
        .presets
        .iter()
        .find(|p| p.id == args.preset || p.name.to_lowercase() == wanted);
    let recipe = library
        .recipes
        .iter()
        .find(|r| r.id == args.preset || r.name.to_lowercase() == wanted);
    match (preset, recipe) {
        (Some(preset), Some(recipe)) if preset.id != args.preset && recipe.id != args.preset => {
            Err(Failure::usage(format!(
                "Both a preset and a pipeline are named “{}”; use the id “{}” or “{}”",
                args.preset, preset.id, recipe.id
            )))
        }
        (Some(preset), recipe) if recipe.is_none_or(|r| r.id != args.preset) => run_batch(
            args,
            preset.operation.kind(),
            preset.target_format(),
            Some(preset),
            report,
        ),
        (_, Some(recipe)) => run_pipeline(args, recipe, report),
        _ => Err(Failure::usage(format!(
            "No preset is named “{}”; see list-presets",
            args.preset
        ))),
    }
}

/// Absolute paths, so outputs print unambiguously and always have a parent.
fn sources(args: &Args) -> Vec<BatchSource> {
    args.inputs
        .iter()
        .map(|input| {
            let path = std::path::absolute(input).unwrap_or_else(|_| input.clone());
            BatchSource::probe(&path)
        })
        .collect()
}

fn output_dir(args: &Args) -> Result<Option<PathBuf>, Failure> {
    let Some(folder) = &args.output_dir else {
        return Ok(None);
    };
    if !folder.is_dir() {
        return Err(Failure::usage(format!(
            "--output-dir is not a folder: {}",
            folder.display()
        )));
    }
    std::path::absolute(folder)
        .map(Some)
        .map_err(|e| Failure::usage(e.to_string()))
}

fn run_batch(
    args: &Args,
    operation: OperationKind,
    target: Option<FormatId>,
    preset: Option<&ConvertPreset>,
    report: &mut Report,
) -> Result<(), Failure> {
    let folder = output_dir(args)?;
    let caps = registry().rescan();
    let mut sources = sources(args);
    if let Some(preset) = preset {
        for source in &mut sources {
            if source.problem.is_none() && source.info.as_ref().is_some_and(|i| !preset.accepts(i))
            {
                source.problem = Some(NOT_ACCEPTED.into());
            }
        }
    }
    let mut request = BatchRequest {
        operation,
        target,
        values: OptionValues::new(),
        output: folder.map_or(OutputPolicy::Sibling, OutputPolicy::Folder),
    };
    // The options' types come from the routes the inputs resolve to, and the
    // options named decide which engine that is.
    let mut named = request.clone();
    let preset_keys = preset.iter().flat_map(|p| p.options.keys());
    named.values = preset_keys
        .chain(args.opts.iter().map(|(key, _)| key))
        .map(|key| (key.clone(), OptionValue::Bool(false)))
        .collect();
    let probe = plan_batch(&sources, &named, &caps);
    let runnable = probe.runnable() > 0 || !probe.schema.fields.is_empty();
    let schema = probe.schema;
    if let Some(preset) = preset {
        let loaded = preset.values_for(&schema);
        if let Some(problem) = loaded.problems.first() {
            return Err(Failure::usage(format!("“{}”: {problem}", preset.name)));
        }
        if runnable {
            for key in loaded.unknown {
                report
                    .warnings
                    .push(format!("“{}”: unknown option {key}", preset.name));
            }
        }
        request.values = loaded.values;
    }
    if runnable {
        for (key, text) in &args.opts {
            let (key, value) = option(&schema, key, text)?;
            request.values.insert(key, value);
        }
    }
    let mut plan = plan_batch(&sources, &request, &caps);
    if let Some(suffix) = preset.and_then(|p| p.suffix.as_deref()) {
        plan.apply_suffix(suffix);
    }
    validate(&plan, &sources, &caps)?;
    let missing = sources
        .iter()
        .filter_map(|source| missing_engine(source.info.as_ref()?, &request, &caps))
        .next();
    report.notes(&plan.notes, args.dry_run);
    if plan.runnable() == 0
        && let Some(reason) = &missing
    {
        return Err(Failure {
            code: report::MISSING_ENGINE,
            message: reason.clone(),
        });
    }

    let wanted: Vec<(&Path, PathBuf)> = plan
        .items
        .iter()
        .filter_map(|item| match &item.plan {
            ItemPlan::Run { wanted, .. } => Some((item.source.as_path(), wanted.clone())),
            ItemPlan::Skip(_) => None,
        })
        .collect();
    let skipped: Vec<(PathBuf, String)> = plan
        .skipped()
        .map(|(path, why)| (path.to_path_buf(), why.to_owned()))
        .collect();
    if args.number {
        report.planned(&plan.preview_outputs(usize::MAX), args.dry_run);
    } else {
        report.planned(&wanted, args.dry_run);
        refuse_taken(&wanted)?;
    }
    if args.dry_run {
        dry_run(&skipped, report);
    } else {
        if !args.number {
            plan.refuse_collisions();
        }
        run_job(plan.into_job(registry()), report);
    }
    if missing.is_some() && report.code != report::INTERRUPTED {
        report.code = report::MISSING_ENGINE;
        report.error = missing;
    }
    Ok(())
}

/// `text` typed as the option `key` of `schema`.
fn option(schema: &OptionSchema, key: &str, text: &str) -> Result<(String, OptionValue), Failure> {
    let field = schema
        .fields
        .iter()
        .find(|field| field.key == key)
        .ok_or_else(|| {
            let known: Vec<&str> = schema.fields.iter().map(|f| f.key).collect();
            Failure::usage(format!(
                "Unknown option {key}; available: {}",
                known.join(", ")
            ))
        })?;
    let bad = || Failure::usage(format!("Invalid value for {key}: “{text}”"));
    let value = match field.kind {
        OptionKind::IntRange { .. } => OptionValue::Int(text.parse().map_err(|_| bad())?),
        OptionKind::FloatRange { .. } => OptionValue::Float(
            text.parse()
                .ok()
                .filter(|v: &f64| v.is_finite())
                .ok_or_else(bad)?,
        ),
        OptionKind::Bool { .. } => OptionValue::Bool(text.parse().map_err(|_| bad())?),
        OptionKind::EnumChoice { .. } => OptionValue::Choice(text.to_owned()),
        OptionKind::Text { .. } => OptionValue::Text(text.to_owned()),
        OptionKind::ColorHex { .. } => OptionValue::ColorHex(text.to_owned()),
        OptionKind::PageRange { .. } => OptionValue::PageRange(text.to_owned()),
        OptionKind::Dimensions { .. } => {
            let (width, height) = text.split_once('x').ok_or_else(bad)?;
            OptionValue::Dimensions {
                width: width.parse().map_err(|_| bad())?,
                height: height.parse().map_err(|_| bad())?,
                lock_aspect: false,
            }
        }
        OptionKind::TimeRange { .. } => {
            let (start, end) = text.split_once('-').ok_or_else(bad)?;
            OptionValue::TimeRange {
                start_ms: start.parse().map_err(|_| bad())?,
                end_ms: end.parse().map_err(|_| bad())?,
            }
        }
        OptionKind::Secret => {
            return Err(Failure::usage(format!(
                "{key} is a secret and is not accepted on the command line"
            )));
        }
    };
    Ok((field.key.to_owned(), value))
}

/// The same field checks the app's sheet makes.
fn validate(
    plan: &BatchPlan,
    sources: &[BatchSource],
    caps: &ToolCapabilities,
) -> Result<(), Failure> {
    for (item, source) in plan.items.iter().zip(sources) {
        let ItemPlan::Run { target, values, .. } = &item.plan else {
            continue;
        };
        let Some(info) = &source.info else {
            continue;
        };
        let Some(resolved) =
            resolve_route_for_options(info, plan.operation, *target, values.keys(), caps)
        else {
            continue;
        };
        if let Err(errors) = validate_options_for(&resolved.route.schema, info, values)
            && let Some(error) = errors.first()
        {
            return Err(Failure::usage(format!("{}: {}", error.key, error.message)));
        }
    }
    Ok(())
}

fn missing_engine(
    info: &SourceInfo,
    request: &BatchRequest,
    caps: &ToolCapabilities,
) -> Option<String> {
    let target = match request.operation {
        OperationKind::Optimize => info.format,
        _ => request.target?,
    };
    match resolve_route(info, request.operation, target, None, caps)?.availability {
        EngineAvailability::MissingTool { reason, .. } => Some(reason),
        _ => None,
    }
}

/// Fail before writing anything when a wanted name exists or is wanted twice.
fn refuse_taken(wanted: &[(&Path, PathBuf)]) -> Result<(), Failure> {
    let mut claimed = BTreeSet::new();
    let taken: Vec<String> = wanted
        .iter()
        .filter(|(_, output)| {
            // macOS volumes usually ignore case.
            let twice = !claimed.insert(output.to_string_lossy().to_lowercase());
            twice || output.symlink_metadata().is_ok()
        })
        .map(|(_, output)| output.display().to_string())
        .collect();
    if taken.is_empty() {
        return Ok(());
    }
    Err(Failure {
        code: report::EXISTS,
        message: format!(
            "Destination already exists or is wanted twice; nothing was written \
             (--number-collisions numbers around it): {}",
            taken.join(", ")
        ),
    })
}

fn run_pipeline(args: &Args, recipe: &PipelineRecipe, report: &mut Report) -> Result<(), Failure> {
    if !args.opts.is_empty() {
        return Err(Failure::usage(
            "--opt does not apply to a pipeline; edit its steps in presets.toml",
        ));
    }
    let folder = output_dir(args)?;
    let caps = registry().rescan();
    let sources = sources(args);
    let mut plan = check_pipeline(recipe, &sources, &caps).map_err(|error| Failure {
        code: if error.missing_engine {
            report::MISSING_ENGINE
        } else if sources.iter().any(|s| s.problem.is_some()) {
            report::FAILED
        } else {
            report::USAGE
        },
        message: error.message,
    })?;
    if let Some(folder) = folder {
        plan.set_output_dir(folder);
    }
    report.notes(&plan.notes, args.dry_run);
    let wanted = plan.planned_outputs();
    if args.number {
        let mut claimed = BTreeSet::new();
        let numbered: Vec<(&Path, PathBuf)> = wanted
            .iter()
            .map(|(source, path)| (*source, claim_free(path, &mut claimed)))
            .collect();
        report.planned(&numbered, args.dry_run);
    } else {
        report.planned(&wanted, args.dry_run);
        refuse_taken(&wanted)?;
        drop(wanted);
        plan.refuse_collisions();
    }
    if args.dry_run {
        let skipped: Vec<(PathBuf, String)> = plan
            .skipped()
            .map(|(path, why)| (path.to_path_buf(), why.to_owned()))
            .collect();
        dry_run(&skipped, report);
        return Ok(());
    }
    let password = if plan.needs_password() {
        Some(password(args)?)
    } else {
        None
    };
    let job = plan
        .into_job(registry(), password)
        .map_err(Failure::usage)?;
    run_job(job, report);
    Ok(())
}

fn password(args: &Args) -> Result<Secret, Failure> {
    if !args.password_stdin {
        return Err(Failure::usage(
            "This pipeline encrypts its output; pass --password-stdin and write the password \
             to standard input",
        ));
    }
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| Failure::usage(format!("Cannot read the password: {e}")))?;
    Ok(Secret::from(line.trim_end_matches(['\n', '\r'])))
}

/// Report what would be left out.
fn dry_run(skipped: &[(PathBuf, String)], report: &mut Report) {
    report.set("dry_run", true);
    let rows: Vec<Value> = skipped
        .iter()
        .map(|(source, why)| json!({ "source": source, "status": "skipped", "message": why }))
        .collect();
    report.set("results", rows);
    for (source, why) in skipped {
        report
            .lines
            .push(format!("skipped {}: {why}", source.display()));
    }
    if !skipped.is_empty() {
        report.code = report::FAILED;
    }
}

static INTERRUPT: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPT.store(true, Ordering::SeqCst);
}

/// From here on Ctrl+C cancels the job, so its staging folders are removed.
/// Before this nothing is on disk and the default is fine.
fn catch_interrupts() {
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic.
        unsafe {
            libc::signal(signal, interrupt as *const () as libc::sighandler_t);
        }
    }
}

fn run_job(job: Job, report: &mut Report) {
    omni_core::svg_render::register_converters();
    catch_interrupts();
    let progress = !report.json && std::io::stderr().is_terminal();
    // Job events are not logged anywhere from the command line.
    let mut queue = JobQueue::with_sink(Default::default(), |_| {});
    let id = queue.enqueue(job, 0);
    let mut label = String::new();
    for run in queue.start_ready(0) {
        let worker = std::thread::spawn(move || run.run());
        while !worker.is_finished() {
            if INTERRUPT.load(Ordering::SeqCst) {
                queue.cancel(id, 0);
            }
            if progress
                && queue.poll_progress()
                && let Some(record) = queue.get(id)
                && record.progress().label != label
            {
                label.clone_from(&record.progress().label);
                eprintln!("{label}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // `JobRun::run` catches panics in the work itself.
        if let Ok(done) = worker.join() {
            queue.finish(id, done, 0);
        }
    }
    let Some(record) = queue.get(id) else {
        return;
    };
    let mut rows = Vec::new();
    for outcome in record.outcomes() {
        rows.push(match outcome {
            JobItemOutcome::Written {
                source,
                output,
                bytes,
            } => {
                report.lines.push(output.display().to_string());
                json!({ "source": source, "status": "written", "output": output, "bytes": bytes })
            }
            JobItemOutcome::Skipped { source, reason } => {
                report.code = report::FAILED;
                report
                    .warnings
                    .push(format!("skipped {}: {reason}", source.display()));
                json!({ "source": source, "status": "skipped", "message": reason })
            }
            JobItemOutcome::Failed { source, message } => {
                report.code = report::FAILED;
                report
                    .warnings
                    .push(format!("failed {}: {message}", source.display()));
                json!({ "source": source, "status": "failed", "message": message })
            }
        });
    }
    report.set("dry_run", false);
    report.set("results", rows);
    if let Some(message) = record.message() {
        report.set("message", message);
    }
    if INTERRUPT.load(Ordering::SeqCst) {
        report.code = report::INTERRUPTED;
        report.error = Some("Interrupted; unfinished files were not written".into());
    } else if report.code == report::FAILED {
        report.error = Some("Some files were not written".into());
    }
}
