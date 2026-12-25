//! `Edit Metadata…` (#650): one sheet edits the descriptive fields of an image,
//! audio file, video, office document, e-book or PDF (#585), or strips them —
//! for one file or a whole selection (#651). Only what was changed is written,
//! through a managed job that either swaps each file for a checked private copy
//! (`Save`) or publishes a new sibling (`Save Copy`).

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::PressUnless as _;
use crate::text_input::SetText as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Styled, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    button::ButtonVariants,
    input::{Input, InputState},
};
use omni_core::jobs::{
    Collision, ConcurrencyClass, Job, JobItemOutcome, JobKind, JobStage, JobState,
};
use omni_core::metadata_io::{
    self, BatchField, EditField, EditTarget, Engine, Engines, MetadataPatch, Shared, StripScope,
};
use omni_core::tools::{ToolCapabilities, ToolId};

use crate::Workspace;
use crate::commands::Overlay;
use crate::file_watch::Revision;
use crate::jobs::JobManager;

pub(crate) struct MetadataSheet {
    /// Tells late background results from a sheet that replaced this one.
    id: u64,
    /// The files read into the form, each at the revision that was read.
    files: Vec<(PathBuf, EditTarget, Revision)>,
    /// The first file asked for, which names a single-file sheet.
    pub(crate) path: PathBuf,
    pub(crate) target: EditTarget,
    /// The rows shown; for one file, `target.fields()`.
    pub(crate) fields: Vec<BatchField>,
    /// In `fields` order.
    pub(crate) inputs: Vec<Entity<InputState>>,
    /// What each input showed once loaded.
    shown: Vec<String>,
    /// Differing values the user asked to empty everywhere.
    pub(crate) cleared: BTreeSet<EditField>,
    pub(crate) strip: Option<StripScope>,
    pub(crate) status: Option<String>,
    pub(crate) saving: bool,
    /// Signed PDFs: any rewrite invalidates the signature (#585).
    pub(crate) signed: bool,
    /// Who writes, when it is not only the built-in writers.
    pub(crate) engines: String,
    /// Selected files that were left out, and why.
    pub(crate) left_out: Vec<String>,
    /// Names of those files.
    left_out_names: Vec<String>,
    /// JPEGs whose appended pictures Strip All deletes.
    extra_images: Vec<String>,
    focus: FocusHandle,
}

impl MetadataSheet {
    pub(crate) fn loaded(&self) -> bool {
        !self.files.is_empty()
    }

    fn batch(&self) -> bool {
        self.files.len() > 1
    }

    /// Files the chosen strip will leave as they are.
    fn unstripped(&self) -> Vec<String> {
        let patch = MetadataPatch {
            strip: self.strip,
            ..Default::default()
        };
        if patch.strip.is_none() {
            return Vec::new();
        }
        self.files
            .iter()
            .filter(|f| metadata_io::strip_skipped(f.1, &patch))
            .map(|f| crate::name(&f.0))
            .chain(self.left_out_names.iter().cloned())
            .collect()
    }

    /// What to know before saving with the chosen strip.
    pub(crate) fn strip_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let unstripped = self.unstripped();
        if !unstripped.is_empty() {
            warnings.push(format!("Will not be stripped: {}", unstripped.join(", ")));
        }
        if self.strip != Some(StripScope::AllPersonal) {
            return warnings;
        }
        if !self.extra_images.is_empty() {
            warnings.push(format!(
                "Strip All deletes the HDR gain map or other extra pictures in {} · Save Copy keeps the original",
                self.extra_images.join(", ")
            ));
        }
        if self
            .files
            .iter()
            .any(|f| matches!(f.1, EditTarget::Video(_)))
        {
            warnings.push(
                "Videos keep only picture and sound: subtitles, data tracks, attachments and chapters are removed".into(),
            );
        }
        warnings
    }

    fn label(&self, field: EditField) -> &'static str {
        let same = self.files.windows(2).all(|pair| pair[0].1 == pair[1].1);
        match same {
            true => self.target.label(field),
            false => EditTarget::Pdf.label(field),
        }
    }

    /// Only what the user changed; everything else keeps each file's value.
    pub(crate) fn patch(&self, cx: &App) -> MetadataPatch {
        let mut patch = MetadataPatch {
            strip: self.strip,
            ..Default::default()
        };
        for ((row, input), shown) in self.fields.iter().zip(&self.inputs).zip(&self.shown) {
            let text = input.read(cx).value();
            if text.as_ref() != shown {
                patch.set(row.field, &text);
            } else if self.cleared.contains(&row.field) {
                patch.set(row.field, "");
            }
        }
        patch
    }

    /// Why `patch` cannot be saved across the files.
    fn refusal(&self, patch: &MetadataPatch, copy: bool) -> Option<String> {
        if patch.is_empty() {
            return Some("Nothing has been changed".into());
        }
        let mut applies = false;
        for (path, target, _) in &self.files {
            let own = metadata_io::patch_for(*target, patch);
            applies |= !own.is_empty();
            if let Err(reason) = target.validate(&own) {
                return Some(match self.batch() {
                    true => format!("{}: {reason}", crate::name(path)),
                    false => reason,
                });
            }
            if !copy && *target == EditTarget::Pdf && crate::pdf::read_only_source(path) {
                return Some("This PDF is read only · use Save Copy".into());
            }
        }
        (!applies).then(|| "None of these files can store that change".into())
    }
}

/// One file as read into the form. Blocking.
struct Loaded {
    path: PathBuf,
    target: EditTarget,
    engine: Engine,
    revision: Revision,
    values: BTreeMap<EditField, String>,
    signed: bool,
    /// Strip All would delete pictures appended to this JPEG.
    extra_images: bool,
}

fn load(path: PathBuf) -> Result<Loaded, String> {
    let target = EditTarget::of(&path).ok_or("Unsupported format")?;
    let needed: &[ToolId] = match target {
        EditTarget::Video(_) => &[ToolId::Ffmpeg, ToolId::Ffprobe],
        EditTarget::External { .. } => &[ToolId::ExifTool],
        _ => &[],
    };
    let tools = omni_core::tools::registry();
    let capabilities =
        ToolCapabilities::with(needed.iter().filter_map(|id| Some((*id, tools.tool(*id)?))));
    let engine = target.route(&capabilities)?;
    // Taken before the read, so a change during it is refused on save.
    let revision = Revision::read(&path);
    let values = match target.fields() {
        [] => Default::default(),
        _ => metadata_io::read_editable(&path, metadata_io::native_image_writer())?,
    };
    let signed = target == EditTarget::Pdf
        && omni_core::pdf_metadata::load_file(&path)
            .is_ok_and(|bytes| omni_core::pdf_keywords::is_signed(&bytes));
    let extra_images = metadata_io::strip_drops_images(&path);
    Ok(Loaded {
        extra_images,
        path,
        target,
        engine,
        revision,
        values,
        signed,
    })
}

/// Name the engines when a write is not all built in.
fn attribution(files: &[Loaded]) -> String {
    let mut names: Vec<&str> = files.iter().map(|f| f.engine.attribution()).collect();
    names.sort_unstable();
    names.dedup();
    names.join(" · ")
}

fn strip_label(scope: StripScope) -> &'static str {
    match scope {
        StripScope::GpsOnly => "Strip GPS Location Only",
        StripScope::AllPersonal => "Strip All Personal Metadata",
    }
}

/// Replace `source` with the copy `stage` writes and checks, refusing if it
/// moved on from `revision`. Returns the new size.
pub(crate) fn replace_checked(
    source: &Path,
    revision: Revision,
    check: &dyn Fn() -> Result<(), String>,
    stage: impl FnOnce(&JobStage) -> Result<PathBuf, String>,
) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err("Links and read-only files are not saved in place; use Save Copy".into());
    }
    revision.check(source)?;
    let private = JobStage::beside(source).map_err(|e| e.to_string())?;
    let staged = stage(&private)?;
    let bytes = std::fs::metadata(&staged).map_err(|e| e.to_string())?.len();
    check()?;
    revision.check(source)?;
    std::fs::rename(&staged, source).map_err(|e| format!("Save failed: {e}"))?;
    Ok(bytes)
}

fn save_job(files: Vec<(PathBuf, EditTarget, Revision)>, patch: MetadataPatch, copy: bool) -> Job {
    let paths: Vec<PathBuf> = files.iter().map(|f| f.0.clone()).collect();
    let title = match paths.as_slice() {
        [one] => format!("Edit metadata of {}", crate::name(one)),
        many => format!("Edit metadata of {} files", many.len()),
    };
    let files: HashMap<PathBuf, (EditTarget, Revision)> = files
        .into_iter()
        .map(|(path, target, revision)| (path, (target, revision)))
        .collect();
    Job::new(
        JobKind::MetadataWrite,
        ConcurrencyClass::CpuBounded,
        title,
        paths,
        move |ctx, source| {
            ctx.check()?;
            let (target, revision) = *files.get(source).ok_or("Unexpected file")?;
            let own = metadata_io::patch_for(target, &patch);
            if own.is_empty() {
                ctx.skip("This format can't store the changed fields");
                return Ok(());
            }
            let stage_edited = |stage: &JobStage| {
                let images = metadata_io::native_image_writer();
                let cancelled = || ctx.is_cancelled();
                let engines = Engines::system(images, &cancelled);
                metadata_io::stage_edited_with(source, &own, &engines, stage)
            };
            if copy {
                revision.check(source)?;
                let wanted = omni_core::audio_tags::copy_path(source);
                let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                let staged = stage_edited(&stage)?;
                revision.check(source)?;
                ctx.publish(&staged, &wanted, Collision::NumberFrom(2))?;
            } else {
                let bytes = replace_checked(source, revision, &|| ctx.check(), stage_edited)?;
                ctx.record(JobItemOutcome::Written {
                    source: source.to_path_buf(),
                    output: source.to_path_buf(),
                    bytes,
                });
            }
            Ok(())
        },
    )
}

impl Workspace {
    /// The files `Edit Metadata…` acts on: the menu's targets, else the
    /// Explorer multi-selection, else the active tab's file.
    fn metadata_targets(&self, explicit: Option<Vec<PathBuf>>, cx: &App) -> Vec<PathBuf> {
        // Unsupported files stay while any other can be edited, so the sheet
        // can name them.
        let supported = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
            let files: Vec<_> = paths.into_iter().filter(|p| p.is_file()).collect();
            match files.iter().any(|p| EditTarget::of(p).is_some()) {
                true => files,
                false => Vec::new(),
            }
        };
        if let Some(paths) = explicit {
            return supported(paths);
        }
        let selected = supported(self.multi_selection(cx));
        if !selected.is_empty() {
            return selected;
        }
        supported(
            self.path(self.state.current())
                .cloned()
                .into_iter()
                .collect(),
        )
    }

    /// Whether the Explorer selection is a batch `Edit Metadata…` can take.
    pub(crate) fn batch_metadata_offered(&self, cx: &App) -> bool {
        let selected = self.multi_selection(cx);
        selected.len() >= 2 && selected.iter().all(|p| EditTarget::of(p).is_some())
    }

    pub(crate) fn open_metadata_sheet(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if explicit.is_none()
            && self.multi_selection(cx).is_empty()
            && self.is_import(self.state.current())
        {
            self.report_toast("Save this tab first, then edit its metadata", cx);
            return;
        }
        let paths = self.metadata_targets(explicit, cx);
        let Some((path, target)) = paths
            .iter()
            .find_map(|p| Some((p.clone(), EditTarget::of(p)?)))
        else {
            self.report_toast(
                "Select a saved image, audio, video, document, e-book or PDF first",
                cx,
            );
            return;
        };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.set_overlay(Overlay::Metadata(MetadataSheet {
            id,
            files: Vec::new(),
            path,
            target,
            fields: Vec::new(),
            inputs: Vec::new(),
            shown: Vec::new(),
            cleared: BTreeSet::new(),
            strip: None,
            status: Some("Reading metadata…".into()),
            saving: false,
            signed: false,
            engines: String::new(),
            left_out: Vec::new(),
            left_out_names: Vec::new(),
            extra_images: Vec::new(),
            focus,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
        let read = cx.background_executor().spawn(async move {
            let mut files = Vec::new();
            let mut left_out = Vec::new();
            for path in paths {
                let name = crate::name(&path);
                match load(path) {
                    Ok(file) => files.push(file),
                    Err(reason) => left_out.push((name, reason)),
                }
            }
            (files, left_out)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (files, left_out) = read.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.metadata_sheet().is_none_or(|s| s.id != id) {
                    return;
                }
                let readable: Vec<_> = files.iter().map(|f| (f.target, f.values.clone())).collect();
                let fields = metadata_io::merge(&readable);
                let inputs: Vec<Entity<InputState>> = fields
                    .iter()
                    .map(|row| {
                        let hint = match (&row.value, row.field) {
                            (Shared::Mixed, _) => "(Mixed)",
                            (_, EditField::DateTaken) => "YYYY-MM-DD HH:MM:SS",
                            (_, field) => files[0].target.label(field),
                        };
                        let value = match &row.value {
                            Shared::Same(value) => value.clone(),
                            Shared::Mixed => String::new(),
                        };
                        cx.new(|cx| {
                            let mut input = InputState::new(window, cx).placeholder(hint);
                            input.set_text(value, window, cx);
                            input
                        })
                    })
                    .collect();
                let shown = inputs
                    .iter()
                    .map(|input| input.read(cx).value().to_string())
                    .collect();
                if let Some(first) = inputs.first() {
                    first.update(cx, |input, cx| input.focus(window, cx));
                }
                let Some(sheet) = this.metadata_sheet() else {
                    return;
                };
                sheet.status = match files.first() {
                    Some(first) => {
                        sheet.target = first.target;
                        sheet.left_out = left_out
                            .iter()
                            .map(|(name, reason)| format!("Left out {name}: {reason}"))
                            .collect();
                        sheet.left_out_names =
                            left_out.iter().map(|(name, _)| name.clone()).collect();
                        None
                    }
                    None => left_out.first().map(|(_, reason)| reason.clone()),
                };
                sheet.signed = files.iter().any(|f| f.signed);
                sheet.engines = attribution(&files);
                sheet.extra_images = files
                    .iter()
                    .filter(|f| f.extra_images)
                    .map(|f| crate::name(&f.path))
                    .collect();
                sheet.fields = fields;
                sheet.inputs = inputs;
                sheet.shown = shown;
                sheet.files = files
                    .into_iter()
                    .map(|f| (f.path, f.target, f.revision))
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn metadata_sheet(&mut self) -> Option<&mut MetadataSheet> {
        match &mut self.overlay {
            Some(Overlay::Metadata(sheet)) => Some(sheet),
            _ => None,
        }
    }

    pub(crate) fn close_metadata_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_after_overlay(window, cx);
        cx.notify();
    }

    pub(crate) fn save_metadata(
        &mut self,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::Metadata(sheet)) = &self.overlay else {
            return;
        };
        if !sheet.loaded() || sheet.saving {
            return;
        }
        let patch = sheet.patch(cx);
        let files = sheet.files.clone();
        let id = sheet.id;
        let unsaved = files.iter().find(|(path, _, _)| {
            self.views.iter().any(|(tab, view)| {
                view.is_dirty(cx) && self.path(*tab).is_some_and(|open| open == path)
            })
        });
        let refusal = sheet.refusal(&patch, copy).or_else(|| {
            unsaved.filter(|_| !copy).map(|(path, _, _)| {
                format!(
                    "{} has unsaved edits. Save or discard them first, or use Save Copy.",
                    crate::name(path)
                )
            })
        });
        let Some(sheet) = self.metadata_sheet() else {
            return;
        };
        cx.notify();
        if let Some(reason) = refusal {
            sheet.status = Some(reason);
            return;
        }
        let unstripped = sheet.unstripped();
        sheet.saving = true;
        sheet.status = Some("Saving…".into());
        let batch = files.len() > 1;
        let job = save_job(files, patch, copy);
        let (_, done) = JobManager::global(cx).update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(result) = done.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                let open = this.metadata_sheet().is_some_and(|s| s.id == id);
                // A batch that wrote some files has moved them on, so the
                // form cannot be saved again: close and say what happened.
                let done = result.state == JobState::Succeeded
                    || (batch && result.state == JobState::CompletedWithErrors);
                if done {
                    if open {
                        this.close_metadata_sheet(window, cx);
                    }
                    let mut message = match (batch, copy) {
                        (false, true) => "Created a copy with the new metadata".to_owned(),
                        (false, false) => "Saved metadata".to_owned(),
                        (true, _) => [result.message, result.first_error]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" · "),
                    };
                    if !unstripped.is_empty() {
                        message = format!("{message} · Not stripped: {}", unstripped.join(", "));
                    }
                    this.report_toast(message, cx);
                    return;
                }
                if let Some(sheet) = this.metadata_sheet().filter(|_| open) {
                    sheet.saving = false;
                    sheet.status = Some(
                        result
                            .first_error
                            .unwrap_or_else(|| "The save was cancelled".into()),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(crate) fn render_overlay_metadata(
    overlay: &Overlay,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::Metadata(sheet) = overlay else {
        return div().into_any_element();
    };
    let rows: Vec<AnyElement> = sheet
        .fields
        .iter()
        .zip(&sheet.inputs)
        .enumerate()
        .map(|(index, (row, input))| {
            let field = row.field;
            let label = match row.files < sheet.files.len() {
                true => format!(
                    "{} ({} of {})",
                    sheet.label(field),
                    row.files,
                    sheet.files.len()
                ),
                false => sheet.label(field).to_owned(),
            };
            let cleared = sheet.cleared.contains(&field);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(150.)).child(label.clone()))
                .child(div().flex_1().child(Input::new(input).aria_label(label)))
                .when(row.value == Shared::Mixed, |el| {
                    el.child(
                        crate::ui::labeled_button(
                            ("metadata-clear", index),
                            gpui_component::Size::XSmall,
                        )
                        .label("Clear all")
                        .when(cleared, |button| button.primary())
                        .on_press(cx.listener(move |this, _, _, cx| {
                            if let Some(sheet) = this.metadata_sheet() {
                                if !sheet.cleared.remove(&field) {
                                    sheet.cleared.insert(field);
                                }
                                cx.notify();
                            }
                        })),
                    )
                })
                .into_any_element()
        })
        .collect();
    let mut scopes: Vec<StripScope> = Vec::new();
    for scope in sheet.files.iter().flat_map(|f| f.1.strips()) {
        if !scopes.contains(scope) {
            scopes.push(*scope);
        }
    }
    let strips: Vec<AnyElement> = scopes
        .into_iter()
        .enumerate()
        .map(|(index, scope)| {
            let chosen = sheet.strip == Some(scope);
            crate::ui::labeled_button(("metadata-strip", index), gpui_component::Size::XSmall)
                .label(strip_label(scope))
                .when(chosen, |button| button.primary())
                .on_press(cx.listener(move |this, _, _, cx| {
                    if let Some(sheet) = this.metadata_sheet() {
                        sheet.strip = (sheet.strip != Some(scope)).then_some(scope);
                        cx.notify();
                    }
                }))
                .into_any_element()
        })
        .collect();
    let blocked = !sheet.loaded() || sheet.saving;
    let fidelity = match sheet.batch() {
        true => "Lossless · content, pixels and streams are not re-encoded",
        false => sheet.target.fidelity(),
    };
    let title = match sheet.files.len() {
        0 | 1 => crate::name(&sheet.path),
        count => format!("{count} files"),
    };
    let note = match (sheet.strip, sheet.loaded() && sheet.fields.is_empty()) {
        (Some(StripScope::AllPersonal), false) => {
            Some("Fields you change above are written after the strip.")
        }
        (_, true) => Some("This format can be stripped but its fields can't be edited."),
        _ => None,
    };
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(13.))
        .id("sheet")
        .role(gpui::Role::Group)
        .aria_label(overlay.title())
        .track_focus(&sheet.focus)
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.close_metadata_sheet(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(gpui::Text::new("metadata-title".into(), title.into())),
        )
        .children(rows)
        .child(div().flex().gap_2().children(strips))
        .when_some(note, |el, note| el.child(note))
        .children(
            sheet
                .strip_warnings()
                .into_iter()
                .map(|warning| div().text_color(cx.theme().warning).child(warning)),
        )
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(gpui::Text::new(
                    "metadata-fidelity".into(),
                    format!("{fidelity}. Save replaces the file; Save Copy keeps it.").into(),
                )),
        )
        .when(!sheet.engines.is_empty(), |el| {
            el.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(sheet.engines.clone()),
            )
        })
        .children(sheet.left_out.iter().take(3).cloned())
        .when(sheet.signed, |el| {
            el.child(
                div()
                    .text_color(cx.theme().warning)
                    .child("A PDF here is digitally signed. Saving invalidates the signature."),
            )
        })
        .when_some(sheet.status.clone(), |el, status| {
            el.child(status.clone())
                .child(crate::ui::said("metadata-status", status, true))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    crate::ui::labeled_button("metadata-cancel", gpui_component::Size::Small)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| this.close_metadata_sheet(w, cx))),
                )
                .child(
                    crate::ui::labeled_button("metadata-copy", gpui_component::Size::Small)
                        .label("Save Copy")
                        .on_press_unless(
                            blocked,
                            cx.listener(|this, _, w, cx| this.save_metadata(true, w, cx)),
                        ),
                )
                .child(
                    crate::ui::labeled_button("metadata-save", gpui_component::Size::Small)
                        .primary()
                        .label("Save")
                        .on_press_unless(
                            blocked,
                            cx.listener(|this, _, w, cx| this.save_metadata(false, w, cx)),
                        ),
                ),
        )
        .into_any_element()
}
