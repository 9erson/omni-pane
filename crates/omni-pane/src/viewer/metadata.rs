//! The image tab's structured metadata verbs (#463): Show Location in Maps,
//! GPS-only Remove Location Info, keyword saves and the selection readout.
//! Every write rewrites metadata only and goes to a new sibling or through
//! the conflict-checked save flow.

use super::ImageView;
use super::selection::SelectionDrag;
use crate::commands::Command;
use crate::media_inspector::{InspectorMedia, KeywordHost, KeywordState, publish_sibling};
use crate::save_flow::{SaveFailure, SavePlan};
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{Context, Entity, PromptLevel, Task, Window};
use omni_core::image_keywords::write_keywords;
use omni_core::image_location::remove_location;
use omni_core::media_transforms::CropRect;
use std::path::{Path, PathBuf};

impl KeywordHost for ImageView {
    fn keyword_state(&mut self) -> &mut KeywordState {
        &mut self.keywords
    }
}

pub(super) fn inspector_media(
    view: &Entity<ImageView>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<InspectorMedia> {
    let image = view.read(cx);
    if !image.probed || image.error.is_some() {
        return None;
    }
    let command = |c| Command::Viewer(ViewerCommand::Image(c));
    let mut actions = Vec::new();
    if image.exif.insight.position.is_some() {
        actions.push((
            "Show Location in Maps",
            command(ImageViewCommand::ShowLocationInMaps),
        ));
    }
    if image.exif.insight.has_location {
        actions.push((
            "Remove Location Info…",
            command(ImageViewCommand::RemoveLocationInfo),
        ));
    }
    let editable = image.keywords_editable();
    if image.keywords.draft.is_dirty() {
        actions.push(("Save", command(ImageViewCommand::SaveEdits)));
        actions.push(("Save Copy", command(ImageViewCommand::SaveCopy)));
    }
    let keywords = editable.then(|| crate::media_inspector::keyword_list(view, window, cx));
    Some(InspectorMedia {
        keywords,
        parts: Vec::new(),
        actions,
    })
}

/// The bytes of a pixel save with the listed keywords put back, since the
/// encoder writes no metadata. A format that can't hold them only fails the
/// save when the keywords themselves are what changed.
pub(super) fn with_keywords(
    bytes: Vec<u8>,
    words: &[String],
    changed: bool,
) -> Result<Vec<u8>, SaveFailure> {
    if words.is_empty() {
        return Ok(bytes);
    }
    match write_keywords(&bytes, words) {
        Ok(written) => Ok(written),
        Err(reason) if changed => Err(SaveFailure::failed(reason)),
        Err(_) => Ok(bytes),
    }
}

impl ImageView {
    fn keywords_editable(&self) -> bool {
        matches!(self.format.as_str(), "JPEG" | "PNG" | "TIFF" | "WebP")
    }

    /// Keywords of a format that can't be rewritten, shown as a plain row.
    pub(super) fn read_only_keywords(&self) -> Option<(String, String)> {
        let words = &self.exif.insight.keywords;
        (!self.keywords_editable() && !words.is_empty())
            .then(|| ("Keywords".into(), words.join(", ")))
    }

    /// Re-read what the file now holds after a metadata or pixel save.
    pub(super) fn adopt_saved_metadata(&mut self, bytes: &[u8]) {
        self.exif.insight = omni_core::metadata_groups::inspect(bytes);
        self.keywords.draft.load(self.exif.insight.keywords.clone());
    }

    /// The crop rectangle, the drag in flight, or the committed selection.
    fn live_selection_rect(&self) -> Option<CropRect> {
        if self.crop.is_some() {
            return self.crop_selection();
        }
        let dims = self.display_dimensions()?;
        let bounds = |points: &[(f64, f64)]| {
            let x = |v: f64| v.round().clamp(0.0, f64::from(dims.0)) as u32;
            let y = |v: f64| v.round().clamp(0.0, f64::from(dims.1)) as u32;
            let (mut low, mut high) = ((u32::MAX, u32::MAX), (0, 0));
            for &(px, py) in points {
                low = (low.0.min(x(px)), low.1.min(y(py)));
                high = (high.0.max(x(px)), high.1.max(y(py)));
            }
            (high.0 > low.0 && high.1 > low.1).then(|| CropRect {
                x: low.0,
                y: low.1,
                width: high.0 - low.0,
                height: high.1 - low.1,
            })
        };
        match &self.selection.drag {
            Some(SelectionDrag::Box { anchor, to }) => bounds(&[*anchor, *to]),
            Some(SelectionDrag::Freehand { points }) => bounds(points),
            // An Instant Alpha drag shows its own preview.
            Some(SelectionDrag::Alpha(_)) | None => self
                .selection
                .committed
                .as_ref()
                .map(|selection| selection.bounds(dims)),
        }
    }

    /// The live selection or crop rectangle, in image pixels.
    pub(super) fn selection_readout(&self) -> Option<String> {
        let rect = self.live_selection_rect()?;
        Some(format!(
            "{} × {} px at {}, {}",
            rect.width, rect.height, rect.x, rect.y
        ))
    }

    /// Open Maps at the photo's coordinates. Only ever called by a click or
    /// command; nothing else touches the network.
    pub(super) fn show_location(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.exif.insight.position {
            cx.open_url(&position.maps_url());
        }
    }

    /// Offer a cleaned copy or an explicit in-place rewrite.
    pub(super) fn remove_location_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty() {
            self.edit_notice = Some("Save or revert your edits before removing location".into());
            cx.notify();
            return;
        }
        let response = window.prompt(
            PromptLevel::Info,
            "Remove Location Info",
            Some(
                "Removes GPS coordinates and place names. Camera details and pixels are unchanged.",
            ),
            &["Save Copy", "Change Original", "Cancel"],
            cx,
        );
        let path = self.path.clone();
        cx.spawn(async move |weak, cx| {
            let choice = response.await;
            let _ = weak.update(cx, |this, cx| {
                if this.path != path {
                    return;
                }
                match choice {
                    Ok(0) => this.copy_without_location(cx),
                    Ok(1) => this.strip_location_in_place(cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn copy_without_location(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.write_copy(cx, "no-location", move || {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            remove_location(&bytes)
        })
        .detach();
    }

    fn strip_location_in_place(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.rewrite_in_place(cx, "Location removed", move || {
            let bytes = std::fs::read(&path).map_err(SaveFailure::io)?;
            remove_location(&bytes).map_err(SaveFailure::failed)
        })
        .detach();
    }

    /// ⌘S with only the keyword list changed.
    pub(super) fn save_keywords(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let path = self.path.clone();
        let words = self.keywords.draft.list().to_vec();
        self.rewrite_in_place(cx, "Keywords saved", move || {
            let bytes = std::fs::read(&path).map_err(SaveFailure::io)?;
            write_keywords(&bytes, &words).map_err(SaveFailure::failed)
        })
    }

    pub(super) fn save_keywords_copy(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let path = self.path.clone();
        let words = self.keywords.draft.list().to_vec();
        self.write_copy(cx, "keywords", move || {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            write_keywords(&bytes, &words)
        })
    }

    /// Publish a metadata rewrite over the original through the shared save
    /// flow: conflict-checked, staged and atomically renamed.
    fn rewrite_in_place(
        &mut self,
        cx: &mut Context<Self>,
        done: &'static str,
        serialize: impl FnOnce() -> Result<Vec<u8>, SaveFailure> + Send + 'static,
    ) -> Task<Result<(), String>> {
        if read_only(&self.path) {
            let reason = "Read-only file · save a copy instead".to_owned();
            self.edit_notice = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        }
        let expected = self.shell.watch.observed();
        let plan = SavePlan::new(
            "Saving metadata…".into(),
            "The image tab moved while saving".into(),
            "The image tab closed while saving".into(),
        );
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            expected,
            plan,
            serialize,
            move |this, _, result| match result {
                Ok(outcome) => {
                    this.file_size = outcome.stamp.len;
                    this.adopt_saved_metadata(&outcome.bytes);
                    this.edit_notice = Some(done.into());
                    Ok(())
                }
                Err(failure) => {
                    let message = failure.message();
                    this.edit_notice = Some(message.clone());
                    Err(message)
                }
            },
        )
    }

    fn write_copy(
        &mut self,
        cx: &mut Context<Self>,
        suffix: &'static str,
        produce: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) -> Task<Result<(), String>> {
        let path = self.path.clone();
        self.edit_notice = Some("Saving copy…".into());
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let bytes = produce()?;
            publish_sibling(&path, suffix, &bytes)
        });
        cx.spawn(async move |weak, cx| {
            let result: Result<PathBuf, String> =
                crate::import_copy::place_copy(work.await, cx).await;
            let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
            let _ = weak.update(cx, |this, cx| {
                this.edit_notice = Some(match &result {
                    Ok(copy) => format!("Saved copy · {}", super::name(copy)),
                    Err(reason) => format!("Copy failed · {reason}"),
                });
                cx.notify();
            });
            outcome
        })
    }
}

fn read_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly())
}
