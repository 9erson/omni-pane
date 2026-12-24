//! TIFFs use the image viewer's indexed decode and selection path. Only rows
//! near the visible range keep thumbnail textures or pending decode tasks.
use super::*;
use crate::viewer_commands::ViewerCommand;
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
    pub(crate) fn is_multipage_tiff(&self) -> bool {
        self.probed && self.format == "TIFF" && self.representations.len() > 1
    }

    pub(crate) fn tiff_selection(&self) -> Option<(PathBuf, usize)> {
        self.is_multipage_tiff()
            .then(|| (self.path.clone(), self.selected_rep))
    }

    pub(crate) fn tiff_commands(&self) -> Vec<(&'static str, Command)> {
        crate::command_registry::PALETTE_COMMANDS
            .iter()
            .filter_map(|row| {
                let Command::Viewer(ViewerCommand::Image(cmd)) = row.command else {
                    return None;
                };
                (self.is_multipage_tiff() && cmd.is_tiff_command())
                    .then_some((row.label, row.command))
            })
            .collect()
    }

    pub(crate) fn shows_tiff_rail(&self) -> bool {
        self.is_multipage_tiff() && !self.tiff.collapsed
    }

    pub(super) fn tiff_rail(&self, cx: &Context<Self>) -> AnyElement {
        div()
            .w(px(110.))
            .max_w(gpui::relative(0.45))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                uniform_list(
                    ("tiff-pages", self.shell.watch.generation()),
                    self.representations.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        // GPUI also measures the first row independently of scrolling.
                        if range.start != 0 || range.len() > 1 {
                            this.tiff.thumbnails.retain(|&index, entry| {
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
                .track_scroll(self.tiff.scroll.clone())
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
        if let Some(entry) = self.tiff.thumbnails.get(&index) {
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
                        && let Some(entry) = this.tiff.thumbnails.get_mut(&index)
                    {
                        entry.image = result.ok();
                        entry.task = None;
                        cx.notify();
                    }
                });
            });
            self.tiff.thumbnails.insert(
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
            .on_click(move |_, window, cx| {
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
