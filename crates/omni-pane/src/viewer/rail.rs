//! The image viewer's thumbnail rail: TIFF pages and animation frames.
//! TIFFs use the indexed decode and selection path, and only rows near the
//! visible range keep thumbnail textures or pending decode tasks. Frame rows
//! paint straight from the decoded animation, so they hold nothing extra.
use super::*;
use crate::surface_a11y::OnPress as _;
use crate::viewer_commands::ViewerCommand;
use gpui::Role;
use gpui::StatefulInteractiveElement as _;
use gpui::{AnyElement, ScrollStrategy, UniformListScrollHandle, uniform_list};
use std::ops::Range;

#[derive(Default)]
pub(super) struct Rail {
    pub collapsed: bool,
    scroll: UniformListScrollHandle,
    thumbnails: HashMap<usize, Thumbnail>,
}

#[derive(Default)]
struct Thumbnail {
    image: Option<Arc<RenderImage>>,
    task: Option<Task<()>>,
}

impl Rail {
    pub fn clear(&mut self, cx: &mut App) {
        for thumbnail in self.thumbnails.drain().filter_map(|(_, entry)| entry.image) {
            cx.drop_image(thumbnail, None);
        }
    }

    pub fn reveal(&self, index: usize) {
        self.scroll.scroll_to_item(index, ScrollStrategy::Center);
    }
}

impl ImageView {
    pub(crate) fn is_comic(&self) -> bool {
        self.probed && is_comic_format(&self.format)
    }

    /// Whether `cmd` would edit or flatten a comic, which is read-only.
    pub(crate) fn comic_refuses(&self, cmd: ImageViewCommand) -> bool {
        self.is_comic() && !cmd.reads_comic()
    }

    /// Whether the page rail applies: a multi-page TIFF, or a comic (#635).
    pub(crate) fn is_multipage_tiff(&self) -> bool {
        self.is_comic() || self.probed && self.format == "TIFF" && self.representations.len() > 1
    }

    pub(crate) fn tiff_selection(&self) -> Option<(PathBuf, usize)> {
        self.is_multipage_tiff()
            .then(|| (self.path.clone(), self.selected_rep))
    }

    /// The rail verbs this image offers the Inspector.
    pub(crate) fn rail_commands(&self) -> Vec<(&'static str, Command)> {
        crate::command_registry::PALETTE_COMMANDS
            .iter()
            .filter_map(|row| {
                let Command::Viewer(ViewerCommand::Image(cmd)) = row.command else {
                    return None;
                };
                ((self.is_multipage_tiff() && cmd.is_tiff_command())
                    || (self.is_animated()
                        && cmd.is_animation_command()
                        && (cmd != ImageViewCommand::ConvertAnimation
                            || matches!(self.format.as_str(), "GIF" | "WebP"))))
                .then_some((row.label, row.command))
            })
            .collect()
    }

    pub(crate) fn shows_tiff_rail(&self) -> bool {
        self.is_multipage_tiff() && !self.rail.collapsed
    }

    pub(crate) fn shows_frame_strip(&self) -> bool {
        self.is_animated() && !self.rail.collapsed
    }

    /// The transport's frame, for exporting it.
    pub(crate) fn frame_selection(&self) -> Option<(PathBuf, usize)> {
        self.is_animated()
            .then(|| (self.path.clone(), self.transport.frame))
    }

    fn rail_column(cx: &Context<Self>) -> gpui::Div {
        div()
            .w(px(110.))
            .max_w(gpui::relative(0.45))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
    }

    pub(super) fn frame_strip(&self, cx: &Context<Self>) -> AnyElement {
        let count = self.frames.as_ref().map_or(0, |f| f.frame_count());
        Self::rail_column(cx)
            .child(
                uniform_list(
                    ("animation-frames", self.shell.watch.generation()),
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .filter_map(|index| this.frame_row(index, cx))
                            .collect()
                    }),
                )
                .track_scroll(&self.rail.scroll)
                .size_full(),
            )
            .into_any_element()
    }

    fn frame_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let frames = self.frames.clone()?;
        let frames_total = frames.frame_count();
        let delay = frames.delay(index).numer_denom_ms().0;
        let size = frames.size(index);
        let (width, height) = (size.width.0 as f32, size.height.0 as f32);
        let scale = (88. / width).min(96. / height);
        let thumbnail = gpui::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let fitted = gpui::size(px(width * scale), px(height * scale));
                let origin = gpui::point(
                    bounds.origin.x + (bounds.size.width - fitted.width) / 2.,
                    bounds.origin.y + (bounds.size.height - fitted.height) / 2.,
                );
                let target = Bounds::new(origin, fitted);
                if let Err(error) = window.paint_image(
                    target,
                    target,
                    Default::default(),
                    frames.clone(),
                    index,
                    false,
                ) {
                    omni_core::observability::error(
                        "omni_pane::viewer",
                        "frame_thumbnail_paint_failed",
                        format!("Could not paint a frame thumbnail: {error}"),
                        None,
                    );
                }
            },
        )
        .w(px(88.))
        .h(px(96.));
        let run = self.shell.workspace_run.clone();
        Some(
            div()
                .id(("animation-frame", index))
                .role(Role::ListBoxOption)
                .aria_label(format!("Frame {}, {delay} ms", index + 1))
                .aria_selected(index == self.transport.frame)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(frames_total)
                .w_full()
                .h(px(124.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .cursor_pointer()
                .when(index == self.transport.frame, |d| d.bg(cx.theme().muted))
                .hover(|s| s.bg(cx.theme().muted))
                .child(thumbnail)
                .child(format!("{} · {delay} ms", index + 1))
                .on_press(move |_, window, cx| {
                    if let Some(run) = &run {
                        run(
                            Command::Viewer(ViewerCommand::Image(ImageViewCommand::SelectFrame(
                                index,
                            ))),
                            window,
                            cx,
                        );
                    }
                })
                .into_any_element(),
        )
    }

    pub(super) fn tiff_rail(&self, cx: &Context<Self>) -> AnyElement {
        Self::rail_column(cx)
            .child(
                uniform_list(
                    ("tiff-pages", self.shell.watch.generation()),
                    self.representations.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        // GPUI also measures the first row independently of scrolling.
                        if range.start != 0 || range.len() > 1 {
                            this.rail.thumbnails.retain(|&index, entry| {
                                if index == 0
                                    || (range.start.saturating_sub(8)..range.end + 8)
                                        .contains(&index)
                                {
                                    return true;
                                }
                                if let Some(old) = entry.image.take() {
                                    cx.drop_image(old, Some(window));
                                }
                                false
                            });
                        }
                        range
                            .map(|index| this.tiff_row(index, window, cx))
                            .collect()
                    }),
                )
                .track_scroll(&self.rail.scroll)
                .size_full(),
            )
            .into_any_element()
    }

    fn tiff_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut slot = div().w(px(88.)).h(px(108.));
        if let Some(entry) = self.rail.thumbnails.get(&index) {
            if let Some(image) = entry.image.clone() {
                slot = slot.child(
                    img(image)
                        .id(("tiff-thumb", index))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                );
            }
        } else {
            let path = self.path.clone();
            let page = self.representations[index].slot;
            let generation = self.shell.watch.generation();
            let task = cx.spawn_in(window, async move |weak, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        decode_representation(&path, page, Some(216))
                            .map(|img| rgba_to_render_image(img.into_rgba8()))
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    if this.shell.watch.fresh(generation)
                        && let Some(entry) = this.rail.thumbnails.get_mut(&index)
                    {
                        entry.image = result.ok();
                        entry.task = None;
                        cx.notify();
                    }
                });
            });
            self.rail.thumbnails.insert(
                index,
                Thumbnail {
                    image: None,
                    task: Some(task),
                },
            );
        }
        let run = self.shell.workspace_run.clone();
        div()
            .id(("tiff-page", index))
            .role(Role::ListBoxOption)
            .aria_label(format!("Page {}", index + 1))
            .aria_selected(index == self.selected_rep)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(self.representations.len())
            .h(px(138.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .cursor_pointer()
            .when(index == self.selected_rep, |d| d.bg(cx.theme().muted))
            .hover(|s| s.bg(cx.theme().muted))
            .child(slot)
            .child((index + 1).to_string())
            .on_press(move |_, window, cx| {
                if let Some(run) = &run {
                    run(
                        Command::Viewer(ViewerCommand::Image(
                            ImageViewCommand::SelectRepresentation(index),
                        )),
                        window,
                        cx,
                    );
                }
            })
            .into_any_element()
    }
}
