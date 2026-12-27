//! Crash reporting: the running marker and panic record of this process, the
//! check for a crashed run at launch, and the dialog that offers its report.
//! What the report holds is decided in [`omni_core::crash`].

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, AsyncApp, ClipboardItem, Context, FocusHandle, ScrollHandle, Window,
    prelude::*, px,
};
use gpui_component::{ActiveTheme, button::ButtonVariants as _, checkbox::Checkbox};
use omni_core::crash::{CrashReport, CrashStore, Marker, PanicRecord, RunId};

use crate::Workspace;
use crate::commands::Overlay;
use crate::surface_a11y::{OnPress as _, OnTick as _};

/// What the panic hook writes to. Set once, by [`start`].
static CURRENT: OnceLock<(CrashStore, RunId)> = OnceLock::new();

pub(crate) fn store() -> CrashStore {
    CrashStore::new(crate::support().join("Crashes"))
}

/// Mark this run as running, and unmark it on every clean quit: the menu, ⌘Q,
/// the palette, Dock → Quit and logout all end in GPUI's quit observers.
/// Engine workers never get here.
pub(crate) fn start(commit: Option<&str>, cx: &App) {
    let marker = Marker {
        pid: std::process::id(),
        started_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        commit: commit.map(str::to_owned),
        macos: macos_version(),
        arch: std::env::consts::ARCH.to_owned(),
    };
    let store = store();
    if let Err(error) = store.write_marker(&marker) {
        omni_core::observability::warn(
            "omni_pane::crash_report",
            "marker_write_error",
            format!("Cannot write the running marker: {error}"),
            None,
        );
        return;
    }
    let run = marker.run();
    let _ = CURRENT.set((store.clone(), run));
    cx.on_app_quit(move |_| {
        store.remove(run);
        async {}
    })
    .detach();
}

/// Called by the panic hook, whatever the log settings. Must not panic.
pub(crate) fn record_panic(message: &str, location: &str) {
    let Some((store, run)) = CURRENT.get() else {
        return;
    };
    // A panic that cannot unwind follows the one that says what went wrong.
    if message.starts_with("panic in a ") {
        return;
    }
    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
    let _ = store.write_panic(*run, &PanicRecord::new(message, location, &backtrace));
}

fn macos_version() -> String {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    format!(
        "{}.{}.{}",
        version.majorVersion, version.minorVersion, version.patchVersion
    )
}

/// Whether the run that wrote a marker is still going.
fn alive(run: RunId) -> bool {
    if run.pid == std::process::id() {
        // An earlier run may have had this process id.
        return CURRENT.get().is_some_and(|(_, current)| *current == run);
    }
    let Ok(pid) = i32::try_from(run.pid) else {
        return false;
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let sent = unsafe { libc::kill(pid, 0) };
    sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The rotated backup, then the active log.
fn log_paths(support: PathBuf) -> Vec<PathBuf> {
    let logs = support.join("logs");
    vec![logs.join("omni-pane.jsonl.1"), logs.join("omni-pane.jsonl")]
}

/// After the windows are restored: find a crashed run and offer its report.
pub(crate) async fn offer(cx: &mut AsyncApp) {
    let (store, log) = cx.update(|_| (store(), log_paths(crate::support())));
    let reports = crate::home().join("Library/Logs/DiagnosticReports");
    let (found, has_last) = cx
        .background_executor()
        .spawn(async move {
            let found = store.take_crash(alive, &log, &reports);
            (found, store.last().is_some())
        })
        .await;
    cx.update(|cx| {
        if crate::menu_refresh::refresh_crash(has_last) {
            crate::commands::refresh_native_menus(cx);
        }
        if let Some(report) = found {
            show_in_front(report, cx);
        }
    });
}

fn show_in_front(report: CrashReport, cx: &mut App) {
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        return;
    };
    let _ = window.update(cx, |_, w, cx| {
        let root = gpui_component::Root::read(w, cx).view().clone();
        if let Ok(workspace) = root.downcast::<Workspace>() {
            workspace.update(cx, |this, cx| this.show_crash_report(report, w, cx));
        }
    });
}

pub(crate) struct CrashDialog {
    pub(crate) report: CrashReport,
    pub(crate) include_excerpt: bool,
    preview: FocusHandle,
    scroll: ScrollHandle,
}

/// What the dialog shows, and so what Copy Report copies.
fn preview_text(dialog: &CrashDialog) -> String {
    let draft = dialog.report.draft(dialog.include_excerpt);
    format!("Title: {}\n\n{}", draft.title, draft.body)
}

impl Workspace {
    /// Report Last Crash…: the dialog again, while its record exists.
    pub(crate) fn report_last_crash(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(report) = store().last() {
            self.show_crash_report(report, w, cx);
        }
    }

    pub(crate) fn show_crash_report(
        &mut self,
        report: CrashReport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_none() {
            self.focus_before_overlay = w.focused(cx).map(|focus| (focus, self.state.current()));
        }
        self.set_overlay(Overlay::Crash(CrashDialog {
            report,
            include_excerpt: true,
            preview: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
        }));
        w.focus(&self.overlay_focus, cx);
        self.ensure_visible(w, cx);
        cx.notify();
    }

    fn crash_dialog(&mut self) -> Option<&mut CrashDialog> {
        match &mut self.overlay {
            Some(Overlay::Crash(dialog)) => Some(dialog),
            _ => None,
        }
    }

    pub(crate) fn crash_include_excerpt(&mut self, include: bool, cx: &mut Context<Self>) {
        if let Some(dialog) = self.crash_dialog() {
            dialog.include_excerpt = include;
            cx.notify();
        }
    }

    pub(crate) fn crash_copy(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.crash_dialog() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(preview_text(dialog)));
        self.report_toast("Copied the crash report", cx);
    }

    /// The one press that sends anything anywhere.
    pub(crate) fn crash_open_draft(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.crash_dialog() else {
            return;
        };
        let url = dialog.report.draft(dialog.include_excerpt).url;
        crate::external::open(&url, cx);
    }
}

pub(crate) fn render_overlay_crash(overlay: &Overlay, cx: &mut Context<Workspace>) -> AnyElement {
    let Overlay::Crash(dialog) = overlay else {
        return gpui::div().into_any_element();
    };
    let preview = preview_text(dialog);
    let scroll = dialog.scroll.clone();
    let button = |id: &'static str| crate::ui::labeled_button(id, gpui_component::Size::Small);
    gpui::div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_2()
        .child(gpui::Text::new(
            "crash-message".into(),
            "This is the whole report. Nothing has been sent. Opening the draft \
             sends this text to GitHub as soon as the page opens, and the issue \
             is only filed once you submit it there."
                .into(),
        ))
        .child(
            gpui::div()
                .id("crash-preview")
                .role(gpui::Role::Document)
                .aria_label("Crash report")
                .aria_value(preview.clone())
                .track_focus(&dialog.preview)
                .h(px(260.))
                .overflow_y_scroll()
                .track_scroll(&dialog.scroll)
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .focus(|style| style.border_color(cx.theme().ring))
                .bg(cx.theme().muted)
                .text_size(px(11.))
                .font_family(cx.theme().mono_font_family.clone())
                .on_key_down(move |event: &gpui::KeyDownEvent, w, cx| {
                    let step = match event.keystroke.key.as_str() {
                        "up" => px(40.),
                        "down" => px(-40.),
                        "pageup" => px(240.),
                        "pagedown" => px(-240.),
                        _ => return,
                    };
                    let mut offset = scroll.offset();
                    offset.y = (offset.y + step).clamp(-scroll.max_offset().y, px(0.));
                    scroll.set_offset(offset);
                    cx.stop_propagation();
                    w.refresh();
                })
                .child(preview),
        )
        .child(
            Checkbox::new("crash-include-excerpt")
                .label("Include log excerpt")
                .checked(dialog.include_excerpt)
                .on_tick(
                    cx.listener(|this, next: &bool, _, cx| this.crash_include_excerpt(*next, cx)),
                ),
        )
        .child(crate::ui::action_row(vec![
            button("crash-dismiss")
                .label("Dismiss")
                .on_press(cx.listener(|this, _, w, cx| {
                    this.dismiss_overlay();
                    this.focus_after_overlay(w, cx);
                    cx.notify();
                }))
                .into_any_element(),
            button("crash-copy")
                .label("Copy Report")
                .on_press(cx.listener(|this, _, _, cx| this.crash_copy(cx)))
                .into_any_element(),
            button("crash-open")
                .label("Open GitHub Draft")
                .primary()
                .on_press(cx.listener(|this, _, _, cx| this.crash_open_draft(cx)))
                .into_any_element(),
        ]))
        .into_any_element()
}
