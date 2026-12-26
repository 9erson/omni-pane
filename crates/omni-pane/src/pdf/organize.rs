//! Page-organization panels (#576). Each submits its work as a background job
//! or one undoable edit; the arithmetic lives in `omni-core`.

mod merge;
mod pages;
pub(super) mod resize;
mod split;

#[cfg(test)]
mod tests;

use super::*;
use gpui_component::input::Escape;

pub(super) enum Organize {
    Split(split::SplitPanel),
    Merge(merge::MergePanel),
    Resize(resize::ResizePanel),
    Pages(pages::PagesPanel),
}

impl PdfView {
    /// Why a command that reads the file on disk cannot start.
    fn organize_blocker(&self) -> Option<&'static str> {
        self.page_edit_blocker()
            .or_else(|| self.redaction_export_blocker())
            .or_else(|| {
                self.session
                    .doc()
                    .is_none()
                    .then_some("Wait for the PDF to load")
            })
            .or_else(|| {
                self.is_dirty()
                    .then_some("Save or revert this PDF's edits first")
            })
    }

    /// Show `panel` unless `blocker` refuses, clearing competing overlays.
    fn show_organize(
        &mut self,
        blocker: Option<&'static str>,
        panel: impl FnOnce(&mut Window, &mut Context<Self>) -> Organize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_saving() || self.permission_dialog.is_some() || self.exporting.is_some() {
            return;
        }
        if let Some(reason) = blocker {
            self.export_message = Some(reason.into());
            cx.notify();
            return;
        }
        self.close_search(w, cx);
        self.close_stamp(w, cx);
        self.crop = None;
        self.export_format = None;
        self.export_message = None;
        self.organize = Some(panel(w, cx));
        cx.notify();
    }

    pub(super) fn close_organize(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.organize.take().is_some() {
            w.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn render_organize_panel(
        &self,
        panel: &Organize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match panel {
            Organize::Split(panel) => self.split_body(panel, cx),
            Organize::Merge(panel) => self.merge_body(panel, cx),
            Organize::Resize(panel) => self.resize_body(panel, cx),
            Organize::Pages(panel) => self.pages_body(panel, cx),
        };
        div()
            .id("pdf-organize")
            .max_h(gpui::relative(0.5))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.close_organize(w, cx)))
            .child(body)
            .into_any_element()
    }
}

/// A panel's title.
fn heading(title: &'static str) -> gpui::Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(gpui::text!(title))
}

/// Why the panel cannot go on, said when it changes.
fn failure(reason: String, cx: &App) -> gpui::Div {
    div()
        .text_color(cx.theme().danger)
        .child(LiveRegion::new("pdf-organize-error", reason).assertive())
}

/// A wrapping row of controls.
fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap_2()
}

/// A panel's action row (spec #779): Cancel first, any second action in the
/// middle, the main action last, right-aligned. Docked panels stay flat.
fn actions_row(cancel: Button, middle: Vec<gpui::AnyElement>, main: Button) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap_2()
        .child(cancel)
        .children(middle)
        .child(main)
}

/// One selectable option.
fn chip(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    selected: bool,
    pick: impl Fn(&mut PdfView, &mut Context<PdfView>) + 'static,
    cx: &mut Context<PdfView>,
) -> Button {
    crate::ui::labeled_button(id, gpui_component::Size::Small)
        .label(label)
        .when(selected, |b| b.primary())
        .toggled(selected)
        .on_press(cx.listener(move |this, _, _, cx| {
            pick(this, cx);
            cx.notify();
        }))
}
