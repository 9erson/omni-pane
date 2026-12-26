//! `Combine Selected Images to PDF…` (#591): one sheet orders the images and
//! picks the layout from the registry's `pdf.images.combine` schema, then a
//! managed job writes new files beside the sources. Sources are only read.

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::PressUnless as _;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, AppContext as _, Context, FocusHandle, InteractiveElement, IntoElement,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme, button::ButtonVariants};
use omni_core::convert::{OptionKind, OptionSchema, OptionValue, OptionValues};
use omni_core::images_to_pdf::{self, Layout};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};

use crate::Workspace;
use crate::commands::Overlay;
use crate::jobs::JobManager;

const ROUTE: &str = "pdf.images.combine";

pub(crate) struct ImagesPdfSheet {
    /// Page order.
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) schema: OptionSchema,
    pub(crate) values: OptionValues,
    focus: FocusHandle,
}

impl ImagesPdfSheet {
    pub(crate) fn move_to(&mut self, from: usize, to: usize) {
        if from < self.paths.len() && to < self.paths.len() {
            let path = self.paths.remove(from);
            self.paths.insert(to, path);
        }
    }

    pub(crate) fn set(&mut self, key: &str, value: &str) {
        self.values
            .insert(key.into(), OptionValue::Choice(value.into()));
    }

    fn separate(&self) -> bool {
        matches!(self.values.get("output"), Some(OptionValue::Choice(v)) if v == "each")
    }

    fn job(&self) -> Job {
        job(
            self.paths.clone(),
            Layout::from_values(&self.values),
            self.separate(),
        )
    }
}

/// Publish `sources` as one PDF at `<first stem>.pdf`, or one beside each.
fn publish(
    ctx: &omni_core::jobs::JobContext,
    sources: &[PathBuf],
    layout: Layout,
) -> Result<(), String> {
    let wanted = sources
        .first()
        .ok_or("No images to combine")?
        .with_extension("pdf");
    let bytes = images_to_pdf::write(sources, &layout, &|| ctx.is_cancelled())?;
    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
    let staged = stage.file("images.pdf");
    std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    ctx.check()?;
    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
    Ok(())
}

pub(crate) fn job(paths: Vec<PathBuf>, layout: Layout, separate: bool) -> Job {
    let title = if separate {
        format!("Export {} images to PDF", paths.len())
    } else {
        format!("Combine {} images to PDF", paths.len())
    };
    let items = if separate {
        paths.clone()
    } else {
        paths.first().cloned().into_iter().collect()
    };
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        title,
        items,
        move |ctx, source: &Path| {
            if separate {
                publish(ctx, &[source.to_path_buf()], layout)
            } else {
                publish(ctx, &paths, layout)
            }
        },
    )
    .guard_sources()
}

impl Workspace {
    pub(crate) fn open_images_pdf_sheet(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !images_to_pdf::combinable(&paths) {
            self.report_toast("Select two or more images to combine", cx);
            return;
        }
        let Some(route) = omni_core::convert::registry_routes()
            .into_iter()
            .find(|route| route.id == ROUTE)
        else {
            return;
        };
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.set_overlay(Overlay::ImagesPdf(ImagesPdfSheet {
            paths,
            schema: route.schema.clone(),
            values: OptionValues::new(),
            focus,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
    }

    pub(crate) fn images_pdf_sheet(&mut self) -> Option<&mut ImagesPdfSheet> {
        match &mut self.overlay {
            Some(Overlay::ImagesPdf(sheet)) => Some(sheet),
            _ => None,
        }
    }

    fn edit_images_pdf(&mut self, edit: impl FnOnce(&mut ImagesPdfSheet), cx: &mut Context<Self>) {
        if let Some(sheet) = self.images_pdf_sheet() {
            edit(sheet);
            cx.notify();
        }
    }

    pub(crate) fn close_images_pdf_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_after_overlay(window, cx);
        cx.notify();
    }

    pub(crate) fn run_images_pdf_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.images_pdf_sheet() else {
            return;
        };
        if sheet.paths.is_empty() {
            return;
        }
        let job = sheet.job();
        self.close_images_pdf_sheet(window, cx);
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(job, cx);
        });
    }
}

/// The row being dragged, shown under the pointer.
#[derive(Clone)]
struct DraggedPage {
    index: usize,
    label: String,
}

impl gpui::Render for DraggedPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_1()
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .text_size(px(13.))
            .child(self.label.clone())
    }
}

fn rows(sheet: &ImagesPdfSheet, cx: &mut Context<Workspace>) -> AnyElement {
    let count = sheet.paths.len();
    div()
        .id("images-pdf-pages")
        .flex()
        .flex_col()
        .gap_1()
        .max_h(px(260.))
        .overflow_y_scroll()
        .children(sheet.paths.iter().enumerate().map(|(i, path)| {
            let label = format!("{}. {}", i + 1, crate::name(path));
            let step = |id: &'static str, text: &'static str, to: Option<usize>| {
                crate::ui::labeled_button((id, i), gpui_component::Size::XSmall)
                    .label(text)
                    .accessibility_label(format!(
                        "Move {label} {}",
                        if text == "↑" { "up" } else { "down" }
                    ))
                    .on_press_unless(
                        to.is_none(),
                        cx.listener(move |this, _, _, cx| {
                            if let Some(to) = to {
                                this.edit_images_pdf(|s| s.move_to(i, to), cx);
                            }
                        }),
                    )
            };
            let up = step("images-pdf-up", "↑", i.checked_sub(1));
            let down = step("images-pdf-down", "↓", (i + 1 < count).then_some(i + 1));
            div()
                .id(("images-pdf-row", i))
                .flex()
                .items_center()
                .gap_1()
                .on_drag(
                    DraggedPage {
                        index: i,
                        label: label.clone(),
                    },
                    |page, _, _, cx| cx.new(|_| page.clone()),
                )
                .on_drop(cx.listener(move |this, page: &DraggedPage, _, cx| {
                    let from = page.index;
                    this.edit_images_pdf(|s| s.move_to(from, i), cx);
                }))
                .child(div().flex_1().truncate().child(label.clone()))
                .child(up)
                .child(down)
                .child(
                    crate::ui::labeled_button(
                        ("images-pdf-remove", i),
                        gpui_component::Size::XSmall,
                    )
                    .label("Remove")
                    .accessibility_label(format!("Remove {label}"))
                    .on_press(cx.listener(move |this, _, _, cx| {
                        this.edit_images_pdf(
                            |s| {
                                if i < s.paths.len() {
                                    s.paths.remove(i);
                                }
                            },
                            cx,
                        );
                    })),
                )
        }))
        .into_any_element()
}

pub(crate) fn render_overlay_images_pdf(
    overlay: &Overlay,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::ImagesPdf(sheet) = overlay else {
        return div().into_any_element();
    };
    let options: Vec<AnyElement> = sheet
        .schema
        .fields
        .iter()
        .filter_map(|field| {
            let OptionKind::EnumChoice { choices, default } = field.kind else {
                return None;
            };
            let selected = match sheet.values.get(field.key) {
                Some(OptionValue::Choice(v)) => v.as_str(),
                _ => default,
            };
            let key = field.key;
            Some(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(90.)).child(field.label))
                    .children(choices.iter().map(|&(value, label)| {
                        crate::ui::labeled_button(value, gpui_component::Size::XSmall)
                            .accessibility_label(format!("{}: {label}", field.label))
                            .aria_selected(value == selected)
                            .label(label)
                            .when(value == selected, |b| b.primary())
                            .on_press(cx.listener(move |this, _, _, cx| {
                                this.edit_images_pdf(|s| s.set(key, value), cx);
                            }))
                    }))
                    .into_any_element(),
            )
        })
        .collect();
    let empty = sheet.paths.is_empty();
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
            match event.keystroke.key.as_str() {
                "escape" => this.close_images_pdf_sheet(w, cx),
                "enter" => this.run_images_pdf_sheet(w, cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .child(rows(sheet, cx))
        .children(options)
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child("New PDFs are written beside the images; nothing is replaced."),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    crate::ui::labeled_button("images-pdf-cancel", gpui_component::Size::Small)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| this.close_images_pdf_sheet(w, cx))),
                )
                .child(
                    crate::ui::labeled_button("images-pdf-run", gpui_component::Size::Small)
                        .primary()
                        .label("Create PDF")
                        .on_press_unless(
                            empty,
                            cx.listener(|this, _, w, cx| this.run_images_pdf_sheet(w, cx)),
                        ),
                ),
        )
        .into_any_element()
}
