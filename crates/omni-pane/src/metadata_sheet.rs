//! `Edit Metadata…` (#650): one sheet edits the descriptive fields of an image,
//! office document, e-book or PDF (#585), or strips them. Only what was changed is written,
//! through a managed job that either swaps the file for a checked private copy
//! (`Save`) or publishes a new sibling (`Save Copy`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Styled, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use omni_core::jobs::{
    Collision, ConcurrencyClass, Job, JobItemOutcome, JobKind, JobStage, JobState,
};
use omni_core::metadata_io::{self, EditField, EditTarget, MetadataPatch, StripScope};

use crate::Workspace;
use crate::commands::Overlay;
use crate::file_watch::Revision;
use crate::jobs::JobManager;

pub(crate) struct MetadataSheet {
    /// Tells late background results from a sheet that replaced this one.
    id: u64,
    pub(crate) path: PathBuf,
    pub(crate) target: EditTarget,
    /// In `target.fields()` order.
    pub(crate) inputs: Vec<Entity<InputState>>,
    /// What each input showed once loaded.
    shown: Vec<String>,
    /// The revision read into the form; `None` until it has loaded.
    revision: Option<Revision>,
    pub(crate) strip: Option<StripScope>,
    pub(crate) status: Option<String>,
    pub(crate) saving: bool,
    /// A signed PDF: any rewrite invalidates the signature (#585).
    pub(crate) signed: bool,
    focus: FocusHandle,
}

impl MetadataSheet {
    pub(crate) fn loaded(&self) -> bool {
        self.revision.is_some()
    }

    /// Only what the user changed; everything else keeps the file's value.
    pub(crate) fn patch(&self, cx: &App) -> MetadataPatch {
        let mut patch = MetadataPatch {
            strip: self.strip,
            ..Default::default()
        };
        for ((field, input), shown) in self
            .target
            .fields()
            .iter()
            .zip(&self.inputs)
            .zip(&self.shown)
        {
            let text = input.read(cx).value();
            if text.as_ref() != shown {
                patch.set(*field, &text);
            }
        }
        patch
    }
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

fn save_job(source: PathBuf, revision: Revision, patch: MetadataPatch, copy: bool) -> Job {
    Job::new(
        JobKind::MetadataWrite,
        ConcurrencyClass::CpuBounded,
        format!("Edit metadata of {}", crate::name(&source)),
        vec![source],
        move |ctx, source| {
            ctx.check()?;
            let stage_edited = |stage: &JobStage| {
                let images = metadata_io::native_image_writer();
                metadata_io::stage_edited(source, &patch, images, stage)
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
    /// The file `Edit Metadata…` acts on: the menu's target, else the active
    /// tab's.
    fn metadata_target(&self, explicit: Option<Vec<PathBuf>>) -> Option<(PathBuf, EditTarget)> {
        let path = match explicit {
            Some(targets) => targets.into_iter().next(),
            None => self.path(self.state.current()).cloned(),
        }?;
        let target = EditTarget::of(&path)?;
        path.is_file().then_some((path, target))
    }

    pub(crate) fn open_metadata_sheet(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if explicit.is_none() && self.is_import(self.state.current()) {
            self.report_toast("Save this tab first, then edit its metadata", cx);
            return;
        }
        let Some((path, target)) = self.metadata_target(explicit) else {
            self.report_toast("Select a saved image, document, e-book or PDF first", cx);
            return;
        };
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let focus = cx.focus_handle();
        focus.focus(window);
        let inputs: Vec<_> = target
            .fields()
            .iter()
            .map(|field| {
                let hint = match field {
                    EditField::DateTaken => "YYYY-MM-DD HH:MM:SS",
                    _ => target.label(*field),
                };
                cx.new(|cx| InputState::new(window, cx).placeholder(hint))
            })
            .collect();
        self.set_overlay(Overlay::Metadata(MetadataSheet {
            id,
            path: path.clone(),
            target,
            shown: vec![String::new(); inputs.len()],
            inputs,
            revision: None,
            strip: None,
            status: Some("Reading metadata…".into()),
            saving: false,
            signed: false,
            focus,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
        let read = cx.background_executor().spawn(async move {
            // Taken before the read, so a change during it is refused on save.
            let revision = Revision::read(&path);
            let values: Result<BTreeMap<_, _>, String> = match target.fields() {
                [] => Ok(Default::default()),
                _ => metadata_io::read_editable(&path, metadata_io::native_image_writer()),
            };
            let signed = target == EditTarget::Pdf
                && omni_core::pdf_metadata::load_file(&path)
                    .is_ok_and(|bytes| omni_core::pdf_keywords::is_signed(&bytes));
            values.map(|values| (revision, values, signed))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = read.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let Some(sheet) = this.metadata_sheet().filter(|s| s.id == id) else {
                    return;
                };
                match outcome {
                    Ok((revision, mut values, signed)) => {
                        sheet.signed = signed;
                        for (index, field) in sheet.target.fields().iter().enumerate() {
                            let value = values.remove(field).unwrap_or_default();
                            let input = sheet.inputs[index].clone();
                            input.update(cx, |input, cx| input.set_value(value, window, cx));
                            sheet.shown[index] = input.read(cx).value().to_string();
                        }
                        sheet.revision = Some(revision);
                        sheet.status = None;
                        if let Some(first) = sheet.inputs.first() {
                            first.update(cx, |input, cx| input.focus(window, cx));
                        }
                    }
                    Err(reason) => sheet.status = Some(reason),
                }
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
        self.focus_current(window, cx);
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
        let Some(revision) = sheet.revision else {
            return;
        };
        if sheet.saving {
            return;
        }
        let patch = sheet.patch(cx);
        let path = sheet.path.clone();
        let id = sheet.id;
        let unsaved = self.views.iter().any(|(tab, view)| {
            view.is_dirty(cx) && self.path(*tab).is_some_and(|open| *open == path)
        });
        let refusal = if patch.is_empty() {
            Some("Nothing has been changed".to_owned())
        } else if let Err(reason) = sheet.target.validate(&patch) {
            Some(reason)
        } else if !copy && sheet.target == EditTarget::Pdf && crate::pdf::read_only_source(&path) {
            Some("This PDF is read only · use Save Copy".to_owned())
        } else if unsaved && !copy {
            Some(format!(
                "{} has unsaved edits. Save or discard them first, or use Save Copy.",
                crate::name(&path)
            ))
        } else {
            None
        };
        let Some(sheet) = self.metadata_sheet() else {
            return;
        };
        cx.notify();
        if let Some(reason) = refusal {
            sheet.status = Some(reason);
            return;
        }
        sheet.saving = true;
        sheet.status = Some("Saving…".into());
        let job = save_job(path, revision, patch, copy);
        let (_, done) = JobManager::global(cx).update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(result) = done.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                let open = this.metadata_sheet().is_some_and(|s| s.id == id);
                if result.state == JobState::Succeeded {
                    if open {
                        this.close_metadata_sheet(window, cx);
                    }
                    let done = match copy {
                        true => "Created a copy with the new metadata",
                        false => "Saved metadata",
                    };
                    this.report_toast(done, cx);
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
        .target
        .fields()
        .iter()
        .zip(&sheet.inputs)
        .map(|(field, input)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(120.)).child(sheet.target.label(*field)))
                .child(div().flex_1().child(Input::new(input)))
                .into_any_element()
        })
        .collect();
    let strips: Vec<AnyElement> = sheet
        .target
        .strips()
        .iter()
        .enumerate()
        .map(|(index, scope)| {
            let scope = *scope;
            let chosen = sheet.strip == Some(scope);
            Button::new(("metadata-strip", index))
                .xsmall()
                .label(strip_label(scope))
                .when(chosen, |button| button.primary())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(sheet) = this.metadata_sheet() {
                        sheet.strip = (sheet.strip != Some(scope)).then_some(scope);
                        cx.notify();
                    }
                }))
                .into_any_element()
        })
        .collect();
    let blocked = !sheet.loaded() || sheet.saving;
    let note = match (sheet.strip, sheet.target.fields().is_empty()) {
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
                .child(crate::name(&sheet.path)),
        )
        .children(rows)
        .child(div().flex().gap_2().children(strips))
        .when_some(note, |el, note| el.child(note))
        .child(div().text_color(cx.theme().muted_foreground).child(format!(
            "{}. Save replaces the file; Save Copy keeps it.",
            sheet.target.fidelity()
        )))
        .when(sheet.signed, |el| {
            el.child(
                div()
                    .text_color(cx.theme().warning)
                    .child("This PDF is digitally signed. Saving invalidates the signature."),
            )
        })
        .when_some(sheet.status.clone(), |el, status| el.child(status))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("metadata-cancel")
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, w, cx| this.close_metadata_sheet(w, cx))),
                )
                .child(
                    Button::new("metadata-copy")
                        .small()
                        .label("Save Copy")
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, w, cx| this.save_metadata(true, w, cx))),
                )
                .child(
                    Button::new("metadata-save")
                        .small()
                        .primary()
                        .label("Save")
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, w, cx| this.save_metadata(false, w, cx))),
                ),
        )
        .into_any_element()
}
