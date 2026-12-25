//! `omni-convert` (#647): the app's conversion registry, engine discovery,
//! presets, pipelines and job queue behind a command line. No GPUI.

mod args;
mod report;
mod run;

use std::path::PathBuf;
use std::process::ExitCode;

use omni_core::convert::{
    self, FormatId, OperationKind, RouteProvider, SourceInfo, available_targets_for_source,
};
use omni_core::pipeline::target_key;
use omni_core::presets::PresetLibrary;
use omni_core::tools::{Detection, ToolCapabilities, ToolId, registry};
use serde_json::{Value, json};

use args::{Args, Verb};
use report::{Failure, Report};

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let mut report = Report {
        json: raw.iter().take_while(|a| *a != "--").any(|a| a == "--json"),
        ..Report::default()
    };
    let result = args::parse(raw)
        .map_err(Failure::usage)
        .and_then(|args| execute(&args, &mut report));
    if let Err(failure) = result {
        report.code = failure.code;
        report.error = Some(failure.message);
    }
    ExitCode::from(report.print())
}

fn execute(args: &Args, report: &mut Report) -> Result<(), Failure> {
    match args.verb {
        Verb::Help => report.lines.push(args::HELP.trim_end().to_owned()),
        Verb::Version => report
            .lines
            .push(format!("omni-convert {}", env!("CARGO_PKG_VERSION"))),
        Verb::ListFormats => list_formats(&registry().rescan(), report),
        Verb::ListEngines => list_engines(&registry().rescan(), report),
        Verb::ListPresets => list_presets(&library(args, report), report),
        Verb::Convert => run::convert(args, report)?,
        Verb::RunPreset => {
            let library = library(args, report);
            run::preset(args, &library, report)?;
        }
    }
    Ok(())
}

/// The app's `presets.toml`, or `--presets`. A broken file is reported and
/// left alone; the built-ins still work.
fn library(args: &Args, report: &mut Report) -> PresetLibrary {
    let path = args.presets.clone().unwrap_or_else(|| {
        std::env::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join("Library/Application Support/Omni Pane/presets.toml")
    });
    let library = PresetLibrary::load(&path);
    if let Some(error) = &library.error {
        report.warnings.push(format!(
            "presets.toml was ignored; built-in presets still work. {error}"
        ));
    }
    library
}

fn list_formats(caps: &ToolCapabilities, report: &mut Report) {
    let rows: Vec<Value> = FormatId::ALL
        .iter()
        .map(|&format| {
            let info = SourceInfo::new(format);
            let targets: Vec<String> =
                available_targets_for_source(&info, OperationKind::Convert, caps)
                    .into_iter()
                    .filter(|t| {
                        t.is_available()
                            && !matches!(
                                t.provider,
                                RouteProvider::PlannedOnly | RouteProvider::Viewer { .. }
                            )
                    })
                    .map(|t| target_key(t.target))
                    .collect();
            let key = target_key(format);
            let category = convert::FormatCategory::label(format.category());
            report.lines.push(format!(
                "{key:<10} {:<14} -> {}",
                format.label(),
                if targets.is_empty() {
                    "(no conversions)".to_owned()
                } else {
                    targets.join(" ")
                }
            ));
            json!({
                "key": key,
                "label": format.label(),
                "category": category,
                "extensions": format.extensions(),
                "targets": targets,
            })
        })
        .collect();
    report.set("formats", rows);
}

fn list_engines(caps: &ToolCapabilities, report: &mut Report) {
    let rows: Vec<Value> = ToolId::ALL
        .iter()
        .map(|&id| {
            let (status, version, path) = match caps.detection(id) {
                Detection::Missing => ("missing", None, None),
                Detection::Broken(path) => ("broken", None, Some(path.clone())),
                Detection::Ready(tool) => ("ready", tool.version.clone(), Some(tool.path.clone())),
            };
            report.lines.push(format!(
                "{:<12} {status:<8} {}",
                id.name(),
                version.as_deref().unwrap_or(id.unlocks())
            ));
            json!({
                "name": id.name(),
                "binary": id.binary(),
                "status": status,
                "version": version,
                "path": path,
                "unlocks": id.unlocks(),
            })
        })
        .collect();
    report.set("engines", rows);
}

fn list_presets(library: &PresetLibrary, report: &mut Report) {
    let mut rows = Vec::new();
    for preset in &library.presets {
        report
            .lines
            .push(format!("{:<8} {}", "preset", preset.name));
        rows.push(json!({
            "id": preset.id,
            "name": preset.name,
            "kind": "preset",
            "description": preset.description,
            "builtin": preset.builtin,
        }));
    }
    for recipe in &library.recipes {
        report
            .lines
            .push(format!("{:<8} {}", "pipeline", recipe.name));
        rows.push(json!({
            "id": recipe.id,
            "name": recipe.name,
            "kind": "pipeline",
            "description": recipe.description,
            "builtin": recipe.builtin,
            "steps": recipe.steps.iter().map(|s| s.label()).collect::<Vec<_>>(),
        }));
    }
    report.set("presets", rows);
}
