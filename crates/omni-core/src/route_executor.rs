//! The route executor (#691): the one place that says how a conversion route
//! runs. The convert sheet, batches and pipelines all call it.
//!
//! [`execute`] writes into a private [`JobStage`] and publishes nothing.
//! [`publish`] gives a list of outputs their final names for the callers that
//! keep them as files.

use std::path::{Path, PathBuf};

use crate::convert::{
    ConversionRoute, EngineTier, FormatId, OperationKind, OptionValues, RouteProvider, exec,
};
use crate::jobs::{Collision, ConcurrencyClass, Job, JobContext, JobKind, JobStage};
use crate::media_transforms::size_delta_summary;
use crate::tools::ToolRegistry;

/// The part of a resolved route that decides how it runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Route {
    pub provider: RouteProvider,
    pub target: FormatId,
    pub operation: OperationKind,
    pub engine: EngineTier,
}

impl From<&ConversionRoute> for Route {
    fn from(route: &ConversionRoute) -> Self {
        Self {
            provider: route.provider,
            target: route.target,
            operation: route.operation,
            engine: route.engine,
        }
    }
}

impl Route {
    /// How the job queue must schedule this route.
    pub fn class(&self) -> ConcurrencyClass {
        concurrency_class(self.provider, self.engine)
    }

    /// What Activity calls a job over this route.
    pub fn kind(&self) -> JobKind {
        if matches!(self.provider, RouteProvider::Audio { .. }) {
            JobKind::AudioExport
        } else {
            JobKind::Convert
        }
    }
}

/// The one scheduling rule: heavy routes run one at a time.
pub fn concurrency_class(provider: RouteProvider, engine: EngineTier) -> ConcurrencyClass {
    use ConcurrencyClass::{CpuBounded, HeavyExclusive};
    match provider {
        RouteProvider::Audio { .. }
        | RouteProvider::Video { .. }
        | RouteProvider::Ffmpeg { .. }
        | RouteProvider::Office { .. }
        | RouteProvider::Slides { .. } => HeavyExclusive,
        // The built-in e-book writers are light; Calibre is not.
        RouteProvider::Book { .. } if matches!(engine, EngineTier::OptionalCli(_)) => {
            HeavyExclusive
        }
        RouteProvider::Book { .. }
        | RouteProvider::Image { .. }
        | RouteProvider::PdfStamp
        | RouteProvider::ImagesToPdf
        | RouteProvider::TextExport { .. }
        | RouteProvider::Table { .. }
        | RouteProvider::PdfCompress
        | RouteProvider::Archive { .. }
        | RouteProvider::Font { .. }
        | RouteProvider::Vector { .. }
        | RouteProvider::WebPdf
        | RouteProvider::Capture
        | RouteProvider::Website
        | RouteProvider::Still { .. }
        | RouteProvider::Viewer { .. }
        | RouteProvider::PdfExport(_)
        | RouteProvider::PlannedOnly => CpuBounded,
    }
}

/// What is converted: a file, or the unsaved text of the editor showing it.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub path: &'a Path,
    /// The sniffed format, when the caller knows better than the extension.
    pub format: Option<FormatId>,
    pub draft: Option<Draft<'a>>,
}

impl<'a> Source<'a> {
    pub fn file(path: &'a Path) -> Self {
        Self {
            path,
            format: None,
            draft: None,
        }
    }
}

/// Unsaved editor text and the extension it would be saved with.
#[derive(Clone, Copy, Debug)]
pub struct Draft<'a> {
    pub extension: &'a str,
    pub text: &'a str,
}

/// One staged file and the name it takes beside the wanted path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub path: PathBuf,
    pub name: String,
}

/// What a route made.
#[derive(Debug)]
pub struct Converted {
    pub outputs: Vec<Output>,
    note: Note,
}

#[derive(Debug)]
enum Note {
    None,
    /// Optimizing or compressing: the size of what was read.
    Sized {
        before: u64,
        /// Compression could not make the file smaller.
        already_optimized: bool,
    },
    /// What the engine has to say about its result.
    Text(String),
    /// Archive members left out of a repack, with why.
    Skipped(Vec<String>),
}

impl Converted {
    /// Compression found nothing left to take out.
    pub fn already_optimized(&self) -> bool {
        matches!(
            self.note,
            Note::Sized {
                already_optimized: true,
                ..
            }
        )
    }

    /// The completion note, once the first output is published as `output`.
    pub fn message(&self, output: &Path) -> Option<String> {
        match &self.note {
            Note::None => None,
            Note::Text(text) => Some(text.clone()),
            Note::Sized {
                before,
                already_optimized,
            } => {
                let mut message = format!(
                    "Wrote {} ({})",
                    name_of(output),
                    size_delta_summary(*before, len(output))
                );
                if *already_optimized {
                    message.push_str(" · already optimized, no further reduction");
                }
                Some(message)
            }
            Note::Skipped(skipped) => skipped.first().map(|first| {
                format!(
                    "Created {} · {} skipped ({first})",
                    name_of(output),
                    skipped.len()
                )
            }),
        }
    }
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The source as a file: unsaved text is staged when it differs from disk.
fn staged_input(source: &Source, stage: &JobStage) -> Result<PathBuf, String> {
    let Some(draft) = source.draft else {
        return Ok(source.path.to_path_buf());
    };
    if std::fs::read(source.path).is_ok_and(|bytes| bytes == draft.text.as_bytes()) {
        return Ok(source.path.to_path_buf());
    }
    let staged = stage.file(&format!("draft.{}", draft.extension));
    std::fs::write(&staged, draft.text).map_err(|e| e.to_string())?;
    Ok(staged)
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

/// Run `route` over `source` inside `stage`. A single output takes the name of
/// `wanted`; several keep the names their format gives them.
pub fn execute(
    ctx: &JobContext,
    tools: &ToolRegistry,
    route: Route,
    source: Source,
    values: &OptionValues,
    stage: &JobStage,
    wanted: &Path,
) -> Result<Converted, String> {
    let mut _t = crate::workflow::span("convert_execute");
    if let Some(span) = _t.as_mut() {
        span.set_field("target", format!("{:?}", route.target));
        span.set_field("operation", format!("{:?}", route.operation));
    }
    let name = wanted
        .file_name()
        .ok_or("Missing file name")?
        .to_string_lossy()
        .into_owned();
    let target = route.target;
    let mut note = Note::None;
    let done = |outputs: Vec<Output>, note| Ok(Converted { outputs, note });
    let single = |path| Output {
        path,
        name: name.clone(),
    };
    let staged = match route.provider {
        RouteProvider::Image { target } => {
            let input = staged_input(&source, stage)?;
            let staged = stage.file(&name);
            exec::execute_image(&input, &staged, target, values)?;
            if route.operation == OperationKind::Optimize {
                note = Note::Sized {
                    before: len(&input),
                    already_optimized: false,
                };
            }
            staged
        }
        RouteProvider::PdfStamp => {
            let input = staged_input(&source, stage)?;
            let staged = stage.file(&name);
            exec::execute_pdf_stamp(&input, &staged, values)?;
            staged
        }
        RouteProvider::ImagesToPdf => {
            let input = staged_input(&source, stage)?;
            let layout = crate::images_to_pdf::Layout::from_values(values);
            let bytes = crate::images_to_pdf::write(&[&input], &layout, &|| ctx.is_cancelled())?;
            let staged = stage.file(&name);
            write(&staged, bytes)?;
            staged
        }
        RouteProvider::TextExport { export } => {
            let (extension, text) = match source.draft {
                Some(draft) => (draft.extension.to_owned(), draft.text.to_owned()),
                None => (
                    source
                        .path
                        .extension()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    std::fs::read_to_string(source.path).map_err(|e| e.to_string())?,
                ),
            };
            let bytes = exec::execute_text(export, &extension, &text, values)?;
            let staged = stage.file(&name);
            write(&staged, bytes)?;
            staged
        }
        RouteProvider::Table { target } => {
            let input = staged_input(&source, stage)?;
            let bytes = std::fs::read(input).map_err(|e| e.to_string())?;
            let format = source
                .format
                .or_else(|| FormatId::from_path(source.path))
                .ok_or("Unsupported source format")?;
            let sheet = source
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let out = crate::sheet_convert::convert(&bytes, format, target, &sheet, values)
                .map_err(|e| format!("{e:#}"))?;
            let staged = stage.file(&name);
            write(&staged, out)?;
            staged
        }
        RouteProvider::PdfCompress => {
            let settings = crate::pdf_compress::Settings::from_values(values);
            let input = crate::pdf_compress::load_file(source.path)?;
            let done = crate::pdf_compress::compress(&input, &settings, &mut |fraction| {
                ctx.check()?;
                ctx.fraction(fraction);
                Ok(())
            })?;
            let staged = stage.file(&name);
            write(&staged, &done.bytes)?;
            note = Note::Sized {
                before: len(source.path),
                already_optimized: !done.reduced,
            };
            staged
        }
        RouteProvider::Archive { target } => {
            let staged = stage.file(&name);
            note = Note::Skipped(crate::archive_convert::repack(
                ctx,
                source.path,
                target,
                values,
                &staged,
            )?);
            staged
        }
        RouteProvider::Font { target } => {
            let staged = stage.file(&name);
            crate::fonts::convert_file(tools, source.path, &staged, target, values, &|| {
                ctx.is_cancelled()
            })?;
            staged
        }
        RouteProvider::Office { engine, target } => {
            let input = staged_input(&source, stage)?;
            let staged = stage.file(&name);
            crate::office_convert::execute(tools, engine, &input, target, &staged, &|| {
                ctx.is_cancelled()
            })?;
            staged
        }
        RouteProvider::Audio { target } => {
            let (_audio_stage, made) =
                exec::execute_audio(tools, source.path, stage.path(), target, values, &|| {
                    ctx.is_cancelled()
                })?;
            // Move it out before the audio stage removes itself.
            let staged = stage.file(&name);
            std::fs::rename(made, &staged).map_err(|e| e.to_string())?;
            staged
        }
        RouteProvider::Video { target } => {
            let staged = stage.file(&name);
            crate::video_convert::execute(
                source.path,
                &staged,
                target,
                values,
                &|| ctx.is_cancelled(),
                &|fraction| ctx.fraction(fraction),
            )?;
            staged
        }
        RouteProvider::Ffmpeg { target } => {
            let staged = stage.file(&name);
            crate::video_convert::ffmpeg::execute(
                tools,
                source.path,
                &staged,
                target,
                values,
                &|| ctx.is_cancelled(),
                &|fraction| ctx.fraction(fraction),
            )?;
            staged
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
            return Err(format!("{} output is not available yet", target.label()));
        }
        RouteProvider::Vector { op, target } => {
            let input = staged_input(&source, stage)?;
            let made =
                crate::vector_convert::execute(op, target, &input, stage, values, tools, &|| {
                    ctx.is_cancelled()
                })?;
            if route.operation == OperationKind::Optimize {
                note = Note::Sized {
                    before: len(&input),
                    already_optimized: false,
                };
            } else if let Some(text) = made.note {
                note = Note::Text(text);
            }
            // The first page is the file asked for; later ones sit beside it.
            let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
            let outputs: Vec<Output> = made
                .files
                .into_iter()
                .enumerate()
                .map(|(index, path)| {
                    if index == 0 {
                        return single(path);
                    }
                    let extension = path.extension().unwrap_or_default().to_string_lossy();
                    let name = format!("{stem}-page{}.{extension}", index + 1);
                    Output { path, name }
                })
                .collect();
            if outputs.is_empty() {
                return Err("The engine wrote no output".into());
            }
            return done(outputs, note);
        }
        RouteProvider::Slides { target } => {
            let files = crate::slides::convert(tools, source.path, target, values, stage, &|| {
                ctx.is_cancelled()
            })?;
            return match files.as_slice() {
                [] => Err("The presentation has no slides to export".into()),
                [only] => done(vec![single(only.clone())], note),
                _ => {
                    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
                    let outputs = files
                        .into_iter()
                        .map(|path| slide_output(path, &stem))
                        .collect();
                    done(outputs, note)
                }
            };
        }
        RouteProvider::Book { target } => {
            // The book writers take unsaved text directly.
            let mut made = crate::book_convert::execute(
                ctx,
                tools,
                source.path,
                source.draft.map(|draft| draft.text),
                target,
                values,
                stage,
                wanted,
            )?;
            return match made.len() {
                0 => Err("Nothing was written".into()),
                1 => done(vec![single(made.remove(0).0)], note),
                _ => {
                    let outputs = made
                        .into_iter()
                        .map(|(path, name)| Output { path, name })
                        .collect();
                    done(outputs, note)
                }
            };
        }
    };
    done(vec![single(staged)], note)
}

/// A slide picture, numbered after the wanted name.
fn slide_output(path: PathBuf, stem: &str) -> Output {
    let number = path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once("-slide"))
        .map(|(_, number)| number.to_owned())
        .unwrap_or_default();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    let name = format!("{stem}-slide{number}.{extension}");
    Output { path, name }
}

/// Publish every output beside `wanted`, never over an existing file,
/// returning the name the first one got. A failure publishes none.
pub fn publish(
    ctx: &JobContext,
    outputs: &[Output],
    wanted: &Path,
    collision: Collision,
) -> Result<PathBuf, String> {
    let files = outputs
        .iter()
        .map(|output| (output.path.as_path(), wanted.with_file_name(&output.name)));
    ctx.publish_all(files, collision)?
        .into_iter()
        .next()
        .ok_or_else(|| "Nothing was written".into())
}

/// [`execute`] in a stage beside `wanted`, then [`publish`].
#[allow(clippy::too_many_arguments)]
pub fn convert_beside(
    ctx: &JobContext,
    tools: &ToolRegistry,
    route: Route,
    source: Source,
    values: &OptionValues,
    wanted: &Path,
    collision: Collision,
) -> Result<(PathBuf, Converted), String> {
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    let done = execute(ctx, tools, route, source, values, &stage, wanted)?;
    let output = publish(ctx, &done.outputs, wanted, collision)?;
    Ok((output, done))
}

/// One file converted and published beside `wanted`, as the convert sheet asks.
#[derive(Clone, Debug)]
pub struct FileJob {
    pub title: String,
    pub route: Route,
    pub source: PathBuf,
    pub format: Option<FormatId>,
    /// Unsaved editor text, as `(extension, text)`.
    pub draft: Option<(String, String)>,
    pub wanted: PathBuf,
    pub values: OptionValues,
}

pub fn job(tools: &'static ToolRegistry, file: FileJob) -> Job {
    let FileJob {
        title,
        route,
        source,
        format,
        draft,
        wanted,
        values,
    } = file;
    Job::new(
        route.kind(),
        route.class(),
        title,
        vec![source],
        move |ctx, path| {
            if route.provider == RouteProvider::PdfCompress {
                ctx.step("Compressing");
            }
            let source = Source {
                path,
                format,
                draft: draft
                    .as_ref()
                    .map(|(extension, text)| Draft { extension, text }),
            };
            let (output, done) = convert_beside(
                ctx,
                tools,
                route,
                source,
                &values,
                &wanted,
                Collision::NumberFrom(1),
            )?;
            if let Some(message) = done.message(&output) {
                ctx.completion_message(message);
            }
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests;
