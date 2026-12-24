//! Running a [`PipelinePlan`]: every intermediate lives in the job's private
//! stage, and only final outputs are published.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ZipWriter};

use super::{Action, Corner, FanIn, PipelinePlan, PlannedItem, PlannedStep, pdf};
use crate::convert::{FormatId, OptionValues, RouteProvider, Secret, batch, exec};
use crate::image_markup::draw_text;
use crate::jobs::{
    Collision, ConcurrencyClass, Job, JobContext, JobItemOutcome, JobKind, JobStage,
};
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, source_format_for,
    strip_metadata_image,
};
use crate::pdf_markup::MarkupColor;
use crate::tools::ToolRegistry;

impl PipelinePlan {
    /// One managed job. `password` is required exactly when
    /// [`PipelinePlan::needs_password`] says so, and lives only in the job.
    pub fn into_job(
        self,
        tools: &'static ToolRegistry,
        password: Option<Secret>,
    ) -> Result<Job, String> {
        if self.needs_password() && password.as_ref().is_none_or(|p| p.reveal().is_empty()) {
            return Err("Enter a password".into());
        }
        let heavy = self
            .items
            .iter()
            .flat_map(|item| item.steps.iter().flatten())
            .any(|step| {
                matches!(
                    step.action,
                    Action::Route {
                        provider: RouteProvider::Audio { .. }
                            | RouteProvider::Video { .. }
                            | RouteProvider::Ffmpeg { .. },
                        ..
                    }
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
                move |ctx, source| self.run_linear(ctx, tools, source),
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
            move |ctx, first| self.run_fan_in(ctx, tools, first, fan_in, password.as_ref()),
        ))
    }

    fn run_linear(
        &self,
        ctx: &JobContext,
        tools: &ToolRegistry,
        source: &Path,
    ) -> Result<(), String> {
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
        let output = self.run_steps(ctx, tools, &stage, item, steps)?;
        ctx.publish(&output, &wanted, Collision::NumberFrom(1))?;
        Ok(())
    }

    /// Run one item's chain inside `stage`, returning the last file written.
    fn run_steps(
        &self,
        ctx: &JobContext,
        tools: &ToolRegistry,
        stage: &JobStage,
        item: &PlannedItem,
        steps: &[PlannedStep],
    ) -> Result<PathBuf, String> {
        let name = item
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let stem = item
            .source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let mut input = item.source.clone();
        for (index, step) in steps.iter().enumerate() {
            ctx.check()?;
            ctx.step(format!(
                "Step {}/{}: {} · {name}",
                index + 1,
                self.step_count,
                step.label
            ));
            let output = stage.file(&format!(
                "step{}-{stem}.{}",
                index + 1,
                step.output.extension()
            ));
            match &step.action {
                Action::Route {
                    target,
                    provider,
                    values,
                } => batch::produce(ctx, tools, &input, *target, *provider, values, &output)?,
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
            }
            input = output;
        }
        Ok(input)
    }

    fn run_fan_in(
        &self,
        ctx: &JobContext,
        tools: &ToolRegistry,
        first: &Path,
        fan_in: FanIn,
        password: Option<&Secret>,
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
                .run_steps(ctx, tools, &stage, item, steps)
                .and_then(|artifact| {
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
            "Step {0}/{0}: {label} · {1} files",
            self.step_count,
            collected.len()
        ));
        let staged = stage.file(&wanted.file_name().unwrap_or_default().to_string_lossy());
        match fan_in {
            FanIn::MergePdf => {
                let inputs: Vec<&Path> = collected.iter().map(|c| c.1.as_path()).collect();
                pdf::merge(&inputs, &staged, &|| ctx.check())?;
            }
            FanIn::Zip { encrypt } => {
                let password = password.filter(|_| encrypt).map(Secret::reveal);
                write_zip(ctx, &collected, &staged, password)?;
            }
        }
        let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
        ctx.completion_message(format!(
            "Created {} from {} of {} files",
            output.file_name().unwrap_or_default().to_string_lossy(),
            collected.len(),
            self.items.len()
        ));
        Ok(())
    }
}

fn write_zip(
    ctx: &JobContext,
    entries: &[(&Path, PathBuf, String)],
    staged: &Path,
    password: Option<&str>,
) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let file = File::create_new(staged).map_err(|e| text(&e))?;
    let mut zip = ZipWriter::new(file);
    let mut taken = std::collections::HashSet::new();
    for (_, artifact, name) in entries {
        ctx.check()?;
        let path = Path::new(name);
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let ext = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let mut unique = name.clone();
        let mut serial = 1;
        while !taken.insert(unique.to_lowercase()) {
            unique = format!("{stem}-{serial}{ext}");
            serial += 1;
        }
        let mut input = File::open(artifact).map_err(|e| text(&e))?;
        let large = input.metadata().map_err(|e| text(&e))?.len() >= u64::from(u32::MAX);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(large);
        match password {
            Some(password) => zip.start_file(
                unique,
                options.with_aes_encryption(AesMode::Aes256, password),
            ),
            None => zip.start_file(unique, options),
        }
        .map_err(|e| text(&e))?;
        io::copy(&mut input, &mut zip).map_err(|e| text(&e))?;
    }
    zip.finish().map_err(|e| text(&e))?;
    Ok(())
}

/// Write `source`'s pixels with `text` in `corner` to the PNG `pixels`.
fn watermark(source: &Path, pixels: &Path, text: &str, corner: Corner) -> Result<(), String> {
    let mut canvas =
        if source_format_for(source).is_some_and(SourceImageFormat::is_native_decode_only) {
            decode_native_image(source, None)?.into_rgba8()
        } else {
            let (w, h) = image::image_dimensions(source).unwrap_or_default();
            if exceeds_pixel_cap(u64::from(w), u64::from(h)) {
                return Err(crate::image_encode::TOO_LARGE.into());
            }
            decode_upright(source)?
        };
    let mark = stamp(text, canvas.width(), canvas.height())?;
    let margin = (canvas.width().min(canvas.height()) / 50).max(2);
    let right = i64::from(canvas.width()) - i64::from(mark.width()) - i64::from(margin);
    let bottom = i64::from(canvas.height()) - i64::from(mark.height()) - i64::from(margin);
    let (x, y) = match corner {
        Corner::TopLeft => (i64::from(margin), i64::from(margin)),
        Corner::TopRight => (right, i64::from(margin)),
        Corner::BottomLeft => (i64::from(margin), bottom),
        Corner::BottomRight => (right, bottom),
    };
    image::imageops::overlay(&mut canvas, &mark, x.max(0), y.max(0));
    canvas.save(pixels).map_err(|e| e.to_string())
}

/// `text` as a tight, translucent white-on-shadow stamp fitted to the image.
fn stamp(text: &str, width: u32, height: u32) -> Result<image::RgbaImage, String> {
    let line = (height / 20).clamp(8, 400);
    let room = (text.chars().count() as u32 + 2)
        .saturating_mul(line)
        .min(16_000);
    let shadow = (line / 16).max(1);
    let mut layer = image::RgbaImage::new(room, line + shadow);
    let black = MarkupColor { r: 0, g: 0, b: 0 };
    let white = MarkupColor {
        r: 255,
        g: 255,
        b: 255,
    };
    for (offset, color) in [(shadow, black), (0, white)] {
        let rect = (
            f64::from(offset),
            f64::from(offset),
            f64::from(room - offset),
            f64::from(line),
        );
        if !draw_text(&mut layer, text, rect, color, false) {
            return Err("No system font can draw this watermark".into());
        }
    }
    let used = (0..room)
        .rev()
        .find(|&x| (0..layer.height()).any(|y| layer.get_pixel(x, y)[3] > 0))
        .map_or(1, |x| x + 1);
    let mut mark = image::imageops::crop_imm(&layer, 0, 0, used, layer.height()).to_image();
    for pixel in mark.pixels_mut() {
        pixel[3] = (u16::from(pixel[3]) * 4 / 5) as u8;
    }
    let widest = width.saturating_sub(width / 20).max(1);
    if mark.width() > widest {
        let scaled = (mark.height() * widest / mark.width()).max(1);
        mark = image::imageops::resize(&mark, widest, scaled, image::imageops::Triangle);
    }
    Ok(mark)
}

/// Re-encode the watermarked PNG in the chain's current format.
fn encode(pixels: &Path, output: &Path, format: FormatId) -> Result<(), String> {
    let values: OptionValues = super::same_format_values(format);
    exec::execute_image(pixels, output, format, &values)
}
