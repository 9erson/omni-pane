//! Update checks: the one request, the dialog and the Settings section. What
//! a response means is decided in [`omni_core::update`]. The app never
//! downloads, replaces or restarts anything itself.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{AnyElement, App, Context, FocusHandle, Global, ScrollHandle, Window, prelude::*, px};
use gpui_component::{ActiveTheme, button::ButtonVariants as _};
use omni_core::update::{CheckResult, Release, UpdateState};

use crate::Workspace;
use crate::commands::Overlay;
use crate::surface_a11y::OnPress as _;

pub(crate) const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Fetches the release response; `None` when it could not. It blocks, so it
/// runs off the main thread. Windowed tests install their own.
#[derive(Clone)]
pub(crate) struct Fetcher(pub(crate) Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>);
impl Global for Fetcher {}

fn fetcher(cx: &App) -> Fetcher {
    cx.try_global::<Fetcher>().cloned().unwrap_or_else(|| {
        #[cfg(not(test))]
        return Fetcher(Arc::new(curl));
        // Test builds never reach the network.
        #[cfg(test)]
        Fetcher(Arc::new(|| None))
    })
}

#[cfg(not(test))]
fn curl() -> Option<Vec<u8>> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let mut url = omni_core::update::RELEASE_URL.to_owned();
    let mut protocols = "=https";
    // Debug builds can point at a fixture to exercise the flow by hand.
    #[cfg(debug_assertions)]
    if let Ok(fixture) = std::env::var("OMNI_PANE_UPDATE_URL") {
        url = fixture;
        protocols = "=https,file";
    }
    let mut child = Command::new("/usr/bin/curl")
        .args(omni_core::update::curl_args(&url, CURRENT, protocols))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut body = Vec::new();
    let limit = omni_core::update::MAX_RESPONSE_BYTES as u64 + 1;
    let read = child.stdout.take()?.take(limit).read_to_end(&mut body);
    // A response over the limit is not waited for.
    if body.len() as u64 >= limit {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (read.is_ok() && status.success()).then_some(body)
}

fn state_file() -> PathBuf {
    crate::support().join("update.json")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// The check state every window shows.
#[derive(Default)]
pub(crate) struct Status {
    pub(crate) saved: UpdateState,
    pub(crate) checking: bool,
}
impl Global for Status {}

pub(crate) fn status(cx: &mut App) -> &mut Status {
    if !cx.has_global::<Status>() {
        let saved = UpdateState::load(&state_file(), CURRENT);
        cx.set_global(Status {
            saved,
            checking: false,
        });
    }
    cx.global_mut::<Status>()
}

fn save(cx: &mut App) {
    let state = status(cx).saved.clone();
    if let Err(error) = state.save(&state_file()) {
        omni_core::observability::warn(
            "omni_pane::update",
            "state_save_error",
            format!("Cannot save the update state: {error}"),
            None,
        );
    }
}

/// Ask for the latest release in the background, unless a check is running.
pub(crate) fn check(cx: &mut App) {
    if status(cx).checking {
        return;
    }
    status(cx).checking = true;
    status(cx).saved.last_check_ms = Some(now_ms());
    save(cx);
    cx.refresh_windows();
    let fetcher = fetcher(cx);
    let work = cx.background_executor().spawn(async move {
        match (fetcher.0)() {
            Some(body) => omni_core::update::read_release(&body, CURRENT),
            None => CheckResult::Failed,
        }
    });
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            status(cx).checking = false;
            status(cx).saved.last_result = Some(result);
            save(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The line that says how the last check went.
pub(crate) fn summary(status: &Status) -> String {
    if status.checking {
        return "Checking for updates…".into();
    }
    match &status.saved.last_result {
        None => "Not checked yet".into(),
        Some(CheckResult::UpToDate) => format!("Omni Pane {CURRENT} is up to date"),
        Some(CheckResult::Available(release)) => {
            format!("Omni Pane {} is available", release.version)
        }
        Some(CheckResult::Failed) => "Could not check for updates".into(),
    }
}

pub(crate) fn available(status: &Status) -> Option<&Release> {
    match &status.saved.last_result {
        Some(CheckResult::Available(release)) if !status.checking => Some(release),
        _ => None,
    }
}

pub(crate) struct UpdateDialog {
    /// The download was opened, so the dialog shows how to install it.
    downloading: bool,
    notes: FocusHandle,
    scroll: ScrollHandle,
}

impl Workspace {
    pub(crate) fn show_update_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        status(cx);
        if self.overlay.is_none() {
            self.focus_before_overlay = w.focused(cx).map(|focus| (focus, self.state.current()));
        }
        self.set_overlay(Overlay::Update(UpdateDialog {
            downloading: false,
            notes: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
        }));
        w.focus(&self.overlay_focus, cx);
        self.ensure_visible(w, cx);
        cx.notify();
    }

    /// Open the download in the browser and show the install steps.
    pub(crate) fn download_update(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(release) = available(status(cx)).cloned() else {
            return;
        };
        // The address may have come back from disk.
        if !omni_core::update::openable(&release.download) {
            return;
        }
        if !matches!(self.overlay, Some(Overlay::Update(_))) {
            self.show_update_dialog(w, cx);
        }
        if let Some(Overlay::Update(dialog)) = &mut self.overlay {
            dialog.downloading = true;
        }
        // The pressed button goes away with this step.
        w.focus(&self.overlay_focus, cx);
        crate::external::open(&release.download, cx);
        cx.notify();
    }
}

/// The rows of the Settings "Updates" section.
pub(crate) fn settings_rows(cx: &mut Context<Workspace>) -> Vec<AnyElement> {
    let status = status(cx);
    let checking = status.checking;
    let line = summary(status);
    let release = available(status).is_some();
    let button = |id: &'static str| crate::ui::labeled_button(id, gpui_component::Size::Small);
    let row = crate::settings_panel::settings_row;
    let check_now = button("settings-check-now")
        .label("Check Now")
        .on_press(cx.listener(|_, _, _, cx| check(cx)));
    let mut rows = vec![
        row(
            "settings-row-version",
            "Current version",
            gpui::div().child(gpui::Text::new("settings-version".into(), CURRENT.into())),
        )
        .into_any_element(),
        gpui::div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(gpui::Text::new(
                "settings-update-result".into(),
                line.clone().into(),
            ))
            .when(!checking, |el| el.child(check_now))
            .child(crate::ui::said("settings-update-said", line, false))
            .into_any_element(),
    ];
    if release {
        rows.push(
            crate::ui::action_row(vec![
                button("settings-release-notes")
                    .label("View Release Notes")
                    .on_press(cx.listener(|this, _, w, cx| this.show_update_dialog(w, cx)))
                    .into_any_element(),
                button("settings-download")
                    .label("Download")
                    .primary()
                    .on_press(cx.listener(|this, _, w, cx| this.download_update(w, cx)))
                    .into_any_element(),
            ])
            .into_any_element(),
        );
    }
    rows
}

pub(crate) fn render_overlay_update(overlay: &Overlay, cx: &mut Context<Workspace>) -> AnyElement {
    let Overlay::Update(dialog) = overlay else {
        return gpui::div().into_any_element();
    };
    let downloading = dialog.downloading;
    let status = status(cx);
    let line = summary(status);
    let release = available(status).cloned();
    let button = |id: &'static str| crate::ui::labeled_button(id, gpui_component::Size::Small);
    let dismiss = button("update-dismiss")
        .label(match &release {
            Some(_) if !downloading => "Later",
            _ => "Close",
        })
        .on_press(cx.listener(|this, _, w, cx| {
            this.dismiss_overlay();
            this.focus_after_overlay(w, cx);
            cx.notify();
        }))
        .into_any_element();
    let mut actions = vec![dismiss];
    if release.is_some() && !downloading {
        actions.push(
            button("update-download")
                .label("Download")
                .primary()
                .on_press(cx.listener(|this, _, w, cx| this.download_update(w, cx)))
                .into_any_element(),
        );
    }
    gpui::div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_2()
        .child(crate::ui::said("update-said", line.clone(), false))
        .child(gpui::Text::new("update-line".into(), line.into()))
        .children(release.as_ref().filter(|_| !downloading).map(|release| {
            let notes = if release.notes.is_empty() {
                "This release has no notes.".to_owned()
            } else {
                release.notes.clone()
            };
            crate::ui::scroll_text(
                "update-notes",
                "Release notes",
                notes,
                px(220.),
                (&dialog.notes, &dialog.scroll),
                cx,
            )
            .text_size(px(12.))
        }))
        .children(downloading.then(|| {
            gpui::div()
                .flex()
                .flex_col()
                .gap_1()
                .text_color(cx.theme().foreground)
                .children(
                    [
                        "The download is opening in your browser. To install it:",
                        "1. Quit Omni Pane.",
                        "2. Unzip it and move Omni Pane into Applications, replacing the old copy.",
                        "3. Open it. If macOS blocks it, choose Open Anyway in System Settings \u{203A} Privacy & Security.",
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(n, step)| gpui::Text::new(("update-step", n).into(), step.into())),
                )
        }))
        .child(crate::ui::action_row(actions))
        .into_any_element()
}
