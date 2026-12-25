//! `Create Archive…` (#641): a small options card over the selected files and
//! folders. The engine is [`omni_core::archive_create`]; this only collects
//! its options and submits one managed job. The password lives in the masked
//! input and then in that job.

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::OnTick as _;
use std::path::PathBuf;

use gpui::{AnyElement, App, Context, Entity, FocusHandle, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Selectable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
};
use omni_core::archive_create::{self, ArchiveFormat, CreateOptions, Level, ZipMethod};
use omni_core::convert::Secret;
use omni_core::jobs::Collision;

use crate::Workspace;
use crate::commands::Overlay;
use crate::jobs::JobManager;

pub(crate) struct ArchiveSheet {
    pub(crate) inputs: Vec<PathBuf>,
    pub(crate) options: CreateOptions,
    pub(crate) password: Entity<InputState>,
    focus: FocusHandle,
    /// An open tab under the selection has edits the archive will not hold.
    unsaved: bool,
}

impl ArchiveSheet {
    /// The name the archive gets unless it is taken.
    pub(crate) fn output_name(&self) -> String {
        crate::name(&archive_create::default_archive_path(
            &self.inputs,
            self.options.format,
        ))
    }
}

impl Workspace {
    /// What `Create Archive…` packs: the menu's own targets, else the
    /// multi-selection, else what Copy Path would name.
    fn archive_targets(&self, w: &Window, cx: &App) -> Vec<PathBuf> {
        let selected = self.multi_selection(cx);
        if selected.is_empty() {
            self.resolve_copy_targets(w, cx)
        } else {
            selected
        }
    }

    pub(crate) fn open_archive_sheet(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inputs = explicit.unwrap_or_else(|| self.archive_targets(window, cx));
        if inputs.is_empty() {
            self.report_toast("Select files or folders to archive", cx);
            return;
        }
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Optional password (never saved)")
        });
        cx.subscribe_in(&password, window, |this, _, event: &InputEvent, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.archive_sheet_run(w, cx);
            }
        })
        .detach();
        let unsaved = self.views.iter().any(|(id, view)| {
            view.is_dirty(cx)
                && self
                    .copyable_active_path(*id)
                    .is_some_and(|path| inputs.iter().any(|input| path.starts_with(input)))
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.set_overlay(Overlay::Archive(ArchiveSheet {
            inputs,
            options: CreateOptions::new(ArchiveFormat::Zip(ZipMethod::Deflate)),
            password,
            focus,
            unsaved,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
    }

    fn archive_sheet_mut(&mut self) -> Option<&mut ArchiveSheet> {
        match self.overlay_mut() {
            Some(Overlay::Archive(sheet)) => Some(sheet),
            _ => None,
        }
    }

    pub(crate) fn archive_sheet_set(
        &mut self,
        change: impl FnOnce(&mut CreateOptions),
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = self.archive_sheet_mut() {
            change(&mut sheet.options);
            cx.notify();
        }
    }

    pub(crate) fn archive_sheet_cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_after_overlay(window, cx);
        cx.notify();
    }

    pub(crate) fn archive_sheet_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.archive_sheet_mut() else {
            return;
        };
        let mut options = sheet.options.clone();
        let inputs = sheet.inputs.clone();
        let password = sheet.password.read(cx).value();
        if options.format.takes_password() && !password.is_empty() {
            options.password = Some(Secret::from(password.as_ref()));
        }
        let wanted = archive_create::default_archive_path(&inputs, options.format);
        let job = archive_create::job(inputs, wanted, options, Collision::NumberFrom(1));
        self.archive_sheet_cancel(window, cx);
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(job, cx);
        });
    }
}

fn choice(
    id: (&'static str, usize),
    label: &'static str,
    selected: bool,
    change: impl Fn(&mut CreateOptions) + 'static,
    cx: &mut Context<Workspace>,
) -> Button {
    crate::ui::labeled_button(id, gpui_component::Size::XSmall)
        .label(label)
        .aria_selected(selected)
        .selected(selected)
        .when(selected, |b| b.primary())
        .debug_selector(move || format!("archive-{}-{label}", id.0))
        .on_press(cx.listener(move |this, _, _, cx| this.archive_sheet_set(&change, cx)))
}

fn toggle(
    id: &'static str,
    label: &'static str,
    checked: bool,
    change: fn(&mut CreateOptions, bool),
    cx: &mut Context<Workspace>,
) -> AnyElement {
    Checkbox::new(id)
        .label(label)
        .checked(checked)
        .on_tick(cx.listener(move |this, next: &bool, _, cx| {
            let next = *next;
            this.archive_sheet_set(|options| change(options, next), cx);
        }))
        .into_any_element()
}

pub(crate) fn render_overlay_archive(overlay: &Overlay, cx: &mut Context<Workspace>) -> AnyElement {
    let Overlay::Archive(sheet) = overlay else {
        return div().into_any_element();
    };
    let options = &sheet.options;
    let format = options.format;
    let row = || div().flex().flex_wrap().items_center().gap_1();
    let formats = ArchiveFormat::CONTAINERS
        .into_iter()
        .enumerate()
        .map(|(i, container)| {
            let selected = format.extension() == container.extension();
            choice(
                ("format", i),
                container.label(),
                selected,
                move |options| options.format = container,
                cx,
            )
        })
        .collect::<Vec<_>>();
    let methods = matches!(format, ArchiveFormat::Zip(_)).then(|| {
        [
            (ZipMethod::Deflate, "Deflate"),
            (ZipMethod::Zstd, "Zstd"),
            (ZipMethod::Store, "Store"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (method, label))| {
            choice(
                ("method", i),
                label,
                format == ArchiveFormat::Zip(method),
                move |options| options.format = ArchiveFormat::Zip(method),
                cx,
            )
        })
        .collect::<Vec<_>>()
    });
    let levels = format.takes_level().then(|| {
        [
            (Level::Fast, "Fast"),
            (Level::Balanced, "Balanced"),
            (Level::Maximum, "Maximum"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (level, label))| {
            choice(
                ("level", i),
                label,
                options.level == level,
                move |options| options.level = level,
                cx,
            )
        })
        .collect::<Vec<_>>()
    });
    let subject = match sheet.inputs.as_slice() {
        [only] => crate::name(only),
        many => format!("{} items selected", many.len()),
    };
    div()
        .debug_selector(|| "archive-sheet".into())
        .w(px(440.))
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
                "escape" => this.archive_sheet_cancel(w, cx),
                "enter" => this.archive_sheet_run(w, cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(gpui::Text::new("archive-subject".into(), subject.into())),
        )
        .child(row().children(formats))
        .when_some(methods, |el, methods| el.child(row().children(methods)))
        .when_some(levels, |el, levels| el.child(row().children(levels)))
        .when(format.takes_password(), |el| {
            el.child(Input::new(&sheet.password).mask_toggle())
        })
        .child(toggle(
            "archive-exclude-metadata",
            "Exclude .DS_Store and ._* files",
            options.exclude_macos_metadata,
            |options, on| options.exclude_macos_metadata = on,
            cx,
        ))
        .child(toggle(
            "archive-exclude-hidden",
            "Exclude hidden files",
            options.exclude_hidden,
            |options, on| options.exclude_hidden = on,
            cx,
        ))
        .child(toggle(
            "archive-follow-links",
            "Follow symbolic links",
            options.follow_symlinks,
            |options, on| options.follow_symlinks = on,
            cx,
        ))
        .child(div().text_color(cx.theme().muted_foreground).child(format!(
            "Saves {} beside the selection. Existing files are kept.",
            sheet.output_name()
        )))
        .when(sheet.unsaved, |el| {
            el.child("Unsaved changes are not included; save first to archive them.")
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    crate::ui::labeled_button("archive-cancel", gpui_component::Size::Small)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| this.archive_sheet_cancel(w, cx))),
                )
                .child(
                    crate::ui::labeled_button("archive-create", gpui_component::Size::Small)
                        .primary()
                        .label("Create")
                        .on_press(cx.listener(|this, _, w, cx| this.archive_sheet_run(w, cx))),
                ),
        )
        .into_any_element()
}
