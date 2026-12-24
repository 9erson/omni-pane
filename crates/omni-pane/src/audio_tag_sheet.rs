//! `Edit Audio Metadata…` (#632): one sheet edits the tags and cover art of one
//! file or an Explorer selection. Only what was changed is written, through a
//! managed job that either swaps each file for a checked private copy (`Save`)
//! or publishes a new sibling (`Save Copy`).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, Styled, Window, div, img, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use omni_core::audio_tags::{self, AudioTags, Cover, Field, TagEdit, TagPatch};
use omni_core::jobs::{
    Collision, ConcurrencyClass, Job, JobItemOutcome, JobKind, JobStage, JobState,
};

use crate::Workspace;
use crate::commands::Overlay;
use crate::file_watch::Revision;
use crate::jobs::JobManager;

/// One selected file as it was read into the form.
#[derive(Clone)]
struct Source {
    revision: Revision,
    tags: AudioTags,
}

pub(crate) struct AudioTagSheet {
    /// Tells late background results from a sheet that replaced this one.
    id: u64,
    pub(crate) paths: Vec<PathBuf>,
    /// In [`Field::ALL`] order.
    pub(crate) inputs: Vec<Entity<InputState>>,
    /// What each input showed once loaded; `None` where the files differ.
    shown: Vec<Option<String>>,
    /// Empty until every file has been read.
    sources: Vec<Source>,
    /// Fields to remove from files that disagree, where an empty input means
    /// "keep".
    pub(crate) cleared: BTreeSet<Field>,
    pub(crate) cover: TagEdit<Cover>,
    preview: Option<Arc<gpui::Image>>,
    pub(crate) status: Option<String>,
    pub(crate) saving: bool,
    focus: FocusHandle,
}

impl AudioTagSheet {
    fn subject(&self) -> String {
        match self.paths.as_slice() {
            [one] => crate::name(one),
            many => format!("{} files", many.len()),
        }
    }

    pub(crate) fn loaded(&self) -> bool {
        !self.sources.is_empty()
    }

    fn mixed(&self, index: usize) -> bool {
        self.loaded() && self.shown[index].is_none()
    }

    /// The artwork every file shares; `None` where they differ.
    fn common_cover(&self) -> Option<Option<&Cover>> {
        let first = self.sources.first()?.tags.cover.as_ref();
        self.sources
            .iter()
            .all(|s| s.tags.cover.as_ref() == first)
            .then_some(first)
    }

    fn refresh_preview(&mut self) {
        let cover = match &self.cover {
            TagEdit::KeepExisting => self.common_cover().flatten(),
            TagEdit::Set(cover) => Some(cover),
            TagEdit::Clear => None,
        };
        self.preview = cover.and_then(|cover| {
            let format = gpui::ImageFormat::from_mime_type(cover.mime()?)?;
            Some(Arc::new(gpui::Image::from_bytes(
                format,
                cover.data().to_vec(),
            )))
        });
    }

    /// Only what the user changed; everything else keeps each file's value.
    pub(crate) fn patch(&self, cx: &App) -> TagPatch {
        let mut patch = TagPatch {
            cover: self.cover.clone(),
            ..Default::default()
        };
        for (index, field) in Field::ALL.into_iter().enumerate() {
            let text = self.inputs[index].read(cx).value().to_string();
            let trimmed = text.trim();
            if self.cleared.contains(&field) {
                patch.clear(field);
            } else {
                match &self.shown[index] {
                    Some(shown) if *shown == text => {}
                    Some(_) if trimmed.is_empty() => patch.clear(field),
                    None if trimmed.is_empty() => {}
                    _ => patch.set(field, trimmed),
                }
            }
        }
        patch
    }
}

fn read_sources(paths: &[PathBuf]) -> Result<Vec<Source>, String> {
    paths
        .iter()
        .map(|path| {
            let named = |e: String| format!("{}: {e}", crate::name(path));
            // Taken before the read, so a change during it is refused on save.
            let revision = Revision::read(path);
            let tags = audio_tags::read(path).map_err(named)?;
            Ok(Source { revision, tags })
        })
        .collect()
}

/// Replace `source` with a tagged copy, refusing if it moved on from `revision`.
fn save_in_place(
    source: &Path,
    patch: &TagPatch,
    revision: Revision,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err("Links and read-only files are not saved in place; use Save Copy".into());
    }
    revision.check(source)?;
    let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
    let staged = audio_tags::stage_tagged(source, patch, &stage)?;
    let bytes = std::fs::metadata(&staged).map_err(|e| e.to_string())?.len();
    check()?;
    revision.check(source)?;
    std::fs::rename(&staged, source).map_err(|e| format!("Save failed: {e}"))?;
    Ok(bytes)
}

fn save_job(
    sources: HashMap<PathBuf, Revision>,
    order: Vec<PathBuf>,
    patch: TagPatch,
    copy: bool,
) -> Job {
    let title = match order.as_slice() {
        [one] => format!("Tag {}", crate::name(one)),
        many => format!("Tag {} audio files", many.len()),
    };
    Job::new(
        JobKind::MetadataWrite,
        ConcurrencyClass::CpuBounded,
        title,
        order,
        move |ctx, source| {
            ctx.check()?;
            let revision = *sources.get(source).ok_or("Unexpected file")?;
            if copy {
                revision.check(source)?;
                let wanted = audio_tags::copy_path(source);
                let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
                let staged = audio_tags::stage_tagged(source, &patch, &stage)?;
                revision.check(source)?;
                ctx.publish(&staged, &wanted, Collision::NumberFrom(2))?;
            } else {
                let bytes = save_in_place(source, &patch, revision, &|| ctx.check())?;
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
    /// The files `Edit Audio Metadata…` acts on: the given ones, else the
    /// Explorer multi-selection, else the active audio tab.
    fn tag_targets(&self, explicit: Option<Vec<PathBuf>>, cx: &App) -> Vec<PathBuf> {
        let mut paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
        paths.retain(|p| audio_tags::is_taggable(p));
        if paths.is_empty()
            && let Some(view) = self.active_view().and_then(|v| v.as_audio())
        {
            let path = view.read(cx).path().to_path_buf();
            if audio_tags::is_taggable(&path) {
                paths.push(path);
            }
        }
        paths
    }

    pub(crate) fn audio_tags_offered(&self, cx: &App) -> bool {
        !self.tag_targets(None, cx).is_empty()
    }

    pub(crate) fn open_audio_tag_sheet(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let paths = self.tag_targets(explicit, cx);
        if paths.is_empty() {
            self.report_toast("Select audio files to edit their metadata", cx);
            return;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let focus = cx.focus_handle();
        focus.focus(window);
        let inputs = Field::ALL
            .map(|field| cx.new(|cx| InputState::new(window, cx).placeholder(field.label())))
            .to_vec();
        self.set_overlay(Overlay::AudioTags(AudioTagSheet {
            id,
            paths: paths.clone(),
            inputs,
            shown: vec![None; Field::ALL.len()],
            sources: vec![],
            cleared: BTreeSet::new(),
            cover: TagEdit::KeepExisting,
            preview: None,
            status: Some("Reading tags…".into()),
            saving: false,
            focus,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
        let read = cx
            .background_executor()
            .spawn(async move { read_sources(&paths) });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = read.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                let Some(sheet) = this.audio_tag_sheet().filter(|s| s.id == id) else {
                    return;
                };
                match outcome {
                    Ok(sources) => {
                        for (index, field) in Field::ALL.into_iter().enumerate() {
                            let value =
                                |s: &Source| s.tags.fields.get(&field).cloned().unwrap_or_default();
                            let first = value(&sources[0]);
                            let common = sources.iter().all(|s| value(s) == first);
                            let input = sheet.inputs[index].clone();
                            input.update(cx, |input, cx| {
                                if common {
                                    input.set_value(first, window, cx);
                                } else {
                                    input.set_placeholder(
                                        "Multiple values · kept unless edited",
                                        window,
                                        cx,
                                    );
                                }
                            });
                            sheet.shown[index] = common.then(|| input.read(cx).value().to_string());
                        }
                        sheet.sources = sources;
                        sheet.status = None;
                        sheet.refresh_preview();
                        sheet.inputs[0].update(cx, |input, cx| input.focus(window, cx));
                    }
                    Err(reason) => sheet.status = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn audio_tag_sheet(&mut self) -> Option<&mut AudioTagSheet> {
        match &mut self.overlay {
            Some(Overlay::AudioTags(sheet)) => Some(sheet),
            _ => None,
        }
    }

    pub(crate) fn close_audio_tag_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_current(window, cx);
        cx.notify();
    }

    /// Whether an open tab holds unsaved audio edits of any of `paths`.
    fn audio_edits_pending(&self, paths: &[PathBuf], cx: &App) -> Option<PathBuf> {
        self.views
            .values()
            .filter_map(|view| view.as_audio())
            .map(|view| view.read(cx))
            .find(|view| view.is_dirty() && paths.iter().any(|p| p == view.path()))
            .map(|view| view.path().to_path_buf())
    }

    pub(crate) fn save_audio_tags(
        &mut self,
        copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::AudioTags(sheet)) = &self.overlay else {
            return;
        };
        if !sheet.loaded() || sheet.saving {
            return;
        }
        let patch = sheet.patch(cx);
        let refusal = if patch.is_empty() {
            Some("Nothing has been changed".to_owned())
        } else if let Err(reason) = patch.validate() {
            Some(reason)
        } else if let Some(path) = self.audio_edits_pending(&sheet.paths, cx).filter(|_| !copy) {
            Some(format!(
                "{} has unsaved audio edits. Save or discard them first, or use Save Copy.",
                crate::name(&path)
            ))
        } else {
            None
        };
        let id = sheet.id;
        let paths = sheet.paths.clone();
        let revisions: HashMap<_, _> = paths
            .iter()
            .cloned()
            .zip(sheet.sources.iter().map(|s| s.revision))
            .collect();
        let Some(sheet) = self.audio_tag_sheet() else {
            return;
        };
        cx.notify();
        if let Some(reason) = refusal {
            sheet.status = Some(reason);
            return;
        }
        sheet.saving = true;
        sheet.status = Some("Saving…".into());
        let count = paths.len();
        let job = save_job(revisions, paths, patch, copy);
        let (_, done) = JobManager::global(cx).update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(result) = done.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                let open = this.audio_tag_sheet().is_some_and(|s| s.id == id);
                if result.state == JobState::Succeeded {
                    if open {
                        this.close_audio_tag_sheet(window, cx);
                    }
                    let done = match (copy, count) {
                        (true, 1) => "Created a tagged copy".to_owned(),
                        (true, n) => format!("Created {n} tagged copies"),
                        (false, 1) => "Saved audio metadata".to_owned(),
                        (false, n) => format!("Saved metadata in {n} files"),
                    };
                    this.report_toast(done, cx);
                    return;
                }
                if let Some(sheet) = this.audio_tag_sheet().filter(|_| open) {
                    // Files already saved have a new revision; a retry must
                    // not report them as changed elsewhere.
                    if !copy {
                        for (path, source) in sheet.paths.iter().zip(&mut sheet.sources) {
                            if result.outputs.contains(path) {
                                source.revision = Revision::read(path);
                            }
                        }
                    }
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

    fn choose_audio_cover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.audio_tag_sheet().map(|s| s.id) else {
            return;
        };
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as Cover".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = weak.update(cx, |this, cx| this.use_audio_cover(id, &path, cx));
        })
        .detach();
    }

    fn use_audio_cover(&mut self, id: u64, path: &Path, cx: &mut Context<Self>) {
        let cover = Cover::read(path);
        if let Some(sheet) = self.audio_tag_sheet().filter(|s| s.id == id) {
            match cover {
                Ok(cover) => {
                    sheet.cover = TagEdit::Set(cover);
                    sheet.status = None;
                    sheet.refresh_preview();
                }
                Err(reason) => sheet.status = Some(reason),
            }
            cx.notify();
        }
    }

    fn set_audio_cover(&mut self, edit: TagEdit<Cover>, cx: &mut Context<Self>) {
        if let Some(sheet) = self.audio_tag_sheet() {
            sheet.cover = edit;
            sheet.refresh_preview();
            cx.notify();
        }
    }
}

fn cover_row(sheet: &AudioTagSheet, cx: &mut Context<Workspace>) -> AnyElement {
    let note = match (&sheet.cover, sheet.common_cover()) {
        (TagEdit::Set(_), _) => "New cover",
        (TagEdit::Clear, _) => "Cover will be removed",
        (_, None) if sheet.loaded() => "Covers differ · kept unless changed",
        (_, Some(None)) => "No cover",
        _ => "",
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(110.)).child("Cover"))
        .when_some(sheet.preview.clone(), |el, image| {
            el.child(img(image).w(px(72.)).h(px(72.)))
        })
        .child(note)
        .child(
            Button::new("audio-tags-cover")
                .xsmall()
                .label("Choose Image…")
                .disabled(!sheet.loaded())
                .on_click(cx.listener(|this, _, w, cx| this.choose_audio_cover(w, cx))),
        )
        .child(
            Button::new("audio-tags-cover-remove")
                .xsmall()
                .label("Remove")
                .disabled(!sheet.loaded())
                .on_click(cx.listener(|this, _, _, cx| this.set_audio_cover(TagEdit::Clear, cx))),
        )
        .when(sheet.cover != TagEdit::KeepExisting, |el| {
            el.child(
                Button::new("audio-tags-cover-keep")
                    .xsmall()
                    .label("Undo")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_audio_cover(TagEdit::KeepExisting, cx)
                    })),
            )
        })
        .into_any_element()
}

pub(crate) fn render_overlay_audio_tags(
    overlay: &Overlay,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::AudioTags(sheet) = overlay else {
        return div().into_any_element();
    };
    let rows: Vec<AnyElement> = Field::ALL
        .into_iter()
        .enumerate()
        .map(|(index, field)| {
            let cleared = sheet.cleared.contains(&field);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(110.)).child(field.label()))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&sheet.inputs[index]).disabled(cleared)),
                )
                .when(sheet.mixed(index), |el| {
                    el.child(
                        Button::new(("audio-tags-clear", index))
                            .xsmall()
                            .label(if cleared { "Keep" } else { "Clear all" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(sheet) = this.audio_tag_sheet() {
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
    let blocked = !sheet.loaded() || sheet.saving;
    div()
        .w(px(560.))
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(13.))
        .track_focus(&sheet.focus)
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.close_audio_tag_sheet(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(sheet.subject()),
        )
        .children(rows)
        .child(cover_row(sheet, cx))
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child("Audio is not re-encoded. Save replaces the file; Save Copy keeps it."),
        )
        .when_some(sheet.status.clone(), |el, status| el.child(status))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("audio-tags-cancel")
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, w, cx| this.close_audio_tag_sheet(w, cx))),
                )
                .child(
                    Button::new("audio-tags-copy")
                        .small()
                        .label("Save Copy")
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, w, cx| this.save_audio_tags(true, w, cx))),
                )
                .child(
                    Button::new("audio-tags-save")
                        .small()
                        .primary()
                        .label("Save")
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, w, cx| this.save_audio_tags(false, w, cx))),
                ),
        )
        .into_any_element()
}
