//! The Edit Page Labels rows (#589).

use super::super::*;
use super::form::style_label;
use omni_core::pdf_stamp::{LabelStyle, PageLabelRange};

pub(in super::super) struct Row {
    pub(super) start: Entity<InputState>,
    pub(super) style: LabelStyle,
    pub(super) prefix: Entity<InputState>,
    pub(super) value: Entity<InputState>,
}

impl Row {
    pub(super) fn new(
        range: &PageLabelRange,
        window: &mut Window,
        cx: &mut Context<PdfView>,
    ) -> Self {
        let mut input = |text: String| {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
            cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
            input
        };
        Self {
            start: input((range.start + 1).to_string()),
            style: range.style,
            prefix: input(range.prefix.clone()),
            value: input(range.value.to_string()),
        }
    }

    pub(super) fn read(&self, cx: &App) -> Result<PageLabelRange, String> {
        let number = |input: &Entity<InputState>, what: &str| {
            input
                .read(cx)
                .value()
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| format!("{what} is a number from 1"))
        };
        Ok(PageLabelRange {
            start: number(&self.start, "Start page")? as usize - 1,
            style: self.style,
            prefix: self.prefix.read(cx).value().to_string(),
            value: number(&self.value, "Start value")?,
        })
    }
}

/// Exchange the numbering of two rows; their start pages stay put.
fn swap(rows: &mut [Row], a: usize, b: usize) {
    if a < rows.len() && b < rows.len() && a != b {
        rows.swap(a, b);
        let start = rows[a].start.clone();
        rows[a].start = rows[b].start.clone();
        rows[b].start = start;
    }
}

impl PdfView {
    fn label_rows(&mut self) -> Option<&mut Vec<Row>> {
        self.stamp_panel.as_mut()?.form.rows.as_mut()
    }

    pub(super) fn add_label_row(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let start = self.current_page as usize;
        let taken = self.label_rows().is_some_and(|rows| {
            rows.iter()
                .any(|r| r.read(cx).is_ok_and(|r| r.start == start))
        });
        let range = PageLabelRange {
            // The viewed page, or the next one when that start is taken.
            start: (start + usize::from(taken)).min(self.page_sizes.len().saturating_sub(1)),
            ..Default::default()
        };
        let row = Row::new(&range, w, cx);
        if let Some(rows) = self.label_rows() {
            rows.push(row);
            cx.notify();
        }
    }

    pub(super) fn move_label_row(&mut self, at: usize, down: bool, cx: &mut Context<Self>) {
        let other = if down {
            Some(at + 1)
        } else {
            at.checked_sub(1)
        };
        if let (Some(rows), Some(other)) = (self.label_rows(), other) {
            swap(rows, at, other);
            cx.notify();
        }
    }

    pub(super) fn remove_label_row(&mut self, at: usize, cx: &mut Context<Self>) {
        if let Some(rows) = self.label_rows()
            && at < rows.len()
        {
            rows.remove(at);
            cx.notify();
        }
    }
}

pub(super) fn render(rows: &[Row], cx: &mut Context<PdfView>) -> AnyElement {
    let field = |index: usize, label: &'static str, input: &Entity<InputState>, width: f32| {
        let name = format!("{label}, range {}", index + 1);
        div().flex().items_center().gap_1().child(label).child(
            div()
                .w(px(width))
                .child(Input::new(input).aria_label(name).small()),
        )
    };
    let mut list = div().flex().flex_col().gap_1().child(gpui::text!(
        "Each range numbers pages from its start page to the next. No ranges removes the labels."
    ));
    for (index, row) in rows.iter().enumerate() {
        list = list.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(field(index, "From page", &row.start, 60.))
                .child(
                    crate::ui::labeled_button(
                        ("pdf-label-style", index),
                        gpui_component::Size::Small,
                    )
                    .label(style_label(row.style))
                    .accessibility_label(format!(
                        "Style of range {}: {}",
                        index + 1,
                        style_label(row.style)
                    ))
                    .on_press(cx.listener(move |this, _, _, cx| {
                        if let Some(row) = this.label_rows().and_then(|rows| rows.get_mut(index)) {
                            let at = LabelStyle::ALL
                                .iter()
                                .position(|s| *s == row.style)
                                .unwrap_or(0);
                            row.style = LabelStyle::ALL[(at + 1) % LabelStyle::ALL.len()];
                            cx.notify();
                        }
                    })),
                )
                .child(field(index, "Prefix", &row.prefix, 90.))
                .child(field(index, "Start at", &row.value, 60.))
                .child(
                    crate::ui::labeled_button(("pdf-label-up", index), gpui_component::Size::Small)
                        .label("↑")
                        .accessibility_label(format!("Move range {} up", index + 1))
                        .on_press_unless(
                            index == 0,
                            cx.listener(move |this, _, _, cx| {
                                this.move_label_row(index, false, cx)
                            }),
                        ),
                )
                .child(
                    crate::ui::labeled_button(
                        ("pdf-label-down", index),
                        gpui_component::Size::Small,
                    )
                    .label("↓")
                    .accessibility_label(format!("Move range {} down", index + 1))
                    .on_press_unless(
                        index + 1 == rows.len(),
                        cx.listener(move |this, _, _, cx| this.move_label_row(index, true, cx)),
                    ),
                )
                .child(
                    crate::ui::labeled_button(
                        ("pdf-label-remove", index),
                        gpui_component::Size::Small,
                    )
                    .label("Remove")
                    .accessibility_label(format!("Remove range {}", index + 1))
                    .on_press(cx.listener(move |this, _, _, cx| this.remove_label_row(index, cx))),
                ),
        );
    }
    list.child(
        div().flex().child(
            crate::ui::labeled_button("pdf-label-add", gpui_component::Size::Small)
                .label("Add Range")
                .on_press(cx.listener(|this, _, w, cx| this.add_label_row(w, cx))),
        ),
    )
    .into_any_element()
}
