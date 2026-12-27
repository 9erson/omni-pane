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
    omni_core::crash::on_caught_panic(clear_panic);
    remove_on_quit(store, run, cx);
}

pub(crate) fn remove_on_quit(store: CrashStore, run: RunId, cx: &App) {
    cx.on_app_quit(move |_| {
        // Removed only once polled, which is after every quit observer has
        // run: a crash while one saves is still a crash.
        let store = store.clone();
        async move { store.remove(run) }
    })
    .detach();
}

/// The process outlived its panic, so that panic was not the crash.
fn clear_panic() {
    if let Some((store, run)) = CURRENT.get() {
        store.clear_panic(*run);
    }
}

/// A fatal panic ends the process long before this.
const SURVIVED_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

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
    // A thread that nothing catches can die while the app carries on.
    let _ = std::thread::Builder::new().spawn(|| {
        std::thread::sleep(SURVIVED_AFTER);
        clear_panic();
    });
}

#[cfg(not(target_os = "macos"))]
fn macos_version() -> String {
    std::env::consts::OS.to_owned()
}

#[cfg(target_os = "macos")]
fn macos_version() -> String {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    format!(
        "{}.{}.{}",
        version.majorVersion, version.minorVersion, version.patchVersion
    )
}

/// Whether the run that wrote a marker is still going.
pub(crate) fn alive(run: RunId) -> bool {
    if run.pid == std::process::id() {
        // An earlier run may have had this process id.
        return CURRENT.get().is_some_and(|(_, current)| *current == run);
    }
    began(run.pid).is_some_and(|began| {
        // A process that began after the run did has only its number. The
        // second of slack is for a clock that stepped.
        began.is_none_or(|began| began <= run.started_ms.saturating_add(1_000))
    })
}

/// `None` when no process has this id, else when it began, if the system will
/// say.
#[cfg(unix)]
fn began(pid: u32) -> Option<Option<u64>> {
    let pid = i32::try_from(pid).ok()?;
    // SAFETY: signal 0 only asks whether the process exists.
    let sent = unsafe { libc::kill(pid, 0) };
    let exists = sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    exists.then(|| process_start_ms(pid))
}

#[cfg(windows)]
fn began(pid: u32) -> Option<Option<u64>> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain calls; the handle is checked and closed, and the
    // out-pointers are to live locals.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut code = 0;
        let running = GetExitCodeProcess(process, &mut code) != 0 && code == STILL_ACTIVE as u32;
        let mut times = [FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        }; 4];
        let [created, ended, kernel, user] = &mut times;
        let known = GetProcessTimes(process, created, ended, kernel, user) != 0;
        CloseHandle(process);
        // 100 ns steps since 1601.
        let ticks = u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime);
        running.then(|| {
            known
                .then(|| (ticks / 10_000).checked_sub(11_644_473_600_000))
                .flatten()
        })
    }
}

#[cfg(target_os = "linux")]
fn process_start_ms(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it may hold anything, so count from its closing bracket.
    let ticks: u64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    let boot: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: asks for a constant of the system.
    let rate = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    Some(boot * 1_000 + ticks * 1_000 / rate.max(1))
}

/// When the process now holding `pid` began, if macOS will say.
#[cfg(target_os = "macos")]
fn process_start_ms(pid: i32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: the buffer is the struct this flavor fills, and its size.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: the whole struct was written.
    let info = unsafe { info.assume_init() };
    Some(info.pbi_start_tvsec * 1_000 + info.pbi_start_tvusec / 1_000)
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
            workspace.update(cx, |this, cx| this.offer_crash_report(report, w, cx));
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

    /// The report found at launch. It never takes the place of a dialog the
    /// user has open; it follows once that one closes.
    pub(crate) fn offer_crash_report(
        &mut self,
        report: CrashReport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() {
            self.pending_crash = Some(report);
            return;
        }
        self.show_crash_report(report, w, cx);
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
            crate::ui::scroll_text(
                "crash-preview",
                "Crash report",
                preview,
                px(260.),
                (&dialog.preview, &dialog.scroll),
                cx,
            )
            .text_size(px(11.))
            .font_family(cx.theme().mono_font_family.clone()),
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
