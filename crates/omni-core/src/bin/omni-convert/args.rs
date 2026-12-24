//! Command-line parsing. Every problem is a usage error.

use std::path::PathBuf;

pub const HELP: &str = "\
omni-convert: Omni Pane's local converters, without the app. Nothing leaves this Mac.

Usage:
  omni-convert list-formats | list-engines | list-presets
  omni-convert convert <inputs...> --to <format> [--opt key=value]...
  omni-convert run-preset <name> <inputs...> [--opt key=value]...

Options:
  --to <format>         Target format, as listed by list-formats
  --opt key=value       Conversion option; sizes are WxH, time ranges start-end in ms
  --output-dir <dir>    Write into this folder instead of beside each input
  --dry-run             Print planned outputs and fidelity notes; write nothing
  --number-collisions   Number around existing files (name-1.ext) instead of refusing
  --password-stdin      Read an encrypted pipeline's password from standard input
  --presets <file>      presets.toml to use instead of the app's
  --json                Machine-readable output
  --                    Treat everything after this as inputs
  --help, --version

Existing files are never overwritten.

Exit codes:
  0    success
  1    some or all files failed or were skipped
  2    invalid arguments, options, preset or pipeline
  3    a required local engine is not installed
  4    a destination already exists; nothing was written
  130  interrupted
";

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Verb {
    #[default]
    Help,
    Version,
    ListFormats,
    ListEngines,
    ListPresets,
    Convert,
    RunPreset,
}

#[derive(Debug, Default)]
pub struct Args {
    pub verb: Verb,
    pub preset: String,
    pub inputs: Vec<PathBuf>,
    pub to: Option<String>,
    pub opts: Vec<(String, String)>,
    pub output_dir: Option<PathBuf>,
    pub presets: Option<PathBuf>,
    pub dry_run: bool,
    pub number: bool,
    pub password_stdin: bool,
    pub json: bool,
}

pub fn parse(raw: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    let mut raw = raw.into_iter();
    let mut words = Vec::new();
    let mut used: Vec<&'static str> = Vec::new();
    while let Some(arg) = raw.next() {
        if arg == "--" {
            words.extend(raw.by_ref());
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            words.push(arg);
            continue;
        }
        let (flag, mut inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        let mut value = || {
            inline
                .take()
                .or_else(|| raw.next())
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(args),
            "--version" | "-V" => {
                args.verb = Verb::Version;
                return Ok(args);
            }
            "--json" => args.json = true,
            "--dry-run" => {
                args.dry_run = true;
                used.push("--dry-run");
            }
            "--number-collisions" => {
                args.number = true;
                used.push("--number-collisions");
            }
            "--password-stdin" => {
                args.password_stdin = true;
                used.push("--password-stdin");
            }
            "--to" => {
                args.to = Some(value()?);
                used.push("--to");
            }
            "--opt" => {
                let pair = value()?;
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| format!("--opt takes key=value, not “{pair}”"))?;
                args.opts.push((key.to_owned(), value.to_owned()));
                used.push("--opt");
            }
            "--output-dir" => {
                args.output_dir = Some(value()?.into());
                used.push("--output-dir");
            }
            "--presets" => args.presets = Some(value()?.into()),
            _ => return Err(format!("Unknown option {flag}")),
        }
        if inline.is_some() {
            return Err(format!("{flag} takes no value"));
        }
    }
    let mut words = words.into_iter();
    let Some(verb) = words.next() else {
        return Ok(args);
    };
    args.verb = match verb.as_str() {
        "help" => Verb::Help,
        "list-formats" => Verb::ListFormats,
        "list-engines" => Verb::ListEngines,
        "list-presets" => Verb::ListPresets,
        "convert" => Verb::Convert,
        "run-preset" => Verb::RunPreset,
        other => return Err(format!("Unknown command “{other}”; see --help")),
    };
    if args.verb == Verb::RunPreset {
        args.preset = words.next().ok_or("run-preset needs a preset name")?;
        if used.contains(&"--to") {
            return Err("--to does not apply to run-preset".into());
        }
    }
    args.inputs = words.map(PathBuf::from).collect();
    match args.verb {
        Verb::Convert | Verb::RunPreset if args.inputs.is_empty() => {
            return Err("Name at least one input file".into());
        }
        Verb::Convert if args.to.is_none() => return Err("convert needs --to <format>".into()),
        Verb::Convert if args.password_stdin => {
            return Err("--password-stdin applies to encrypted pipelines".into());
        }
        Verb::Convert | Verb::RunPreset => {}
        _ if !args.inputs.is_empty() => return Err(format!("{verb} takes no arguments")),
        _ => {
            if let Some(flag) = used.first() {
                return Err(format!("{flag} does not apply to {verb}"));
            }
        }
    }
    Ok(args)
}
