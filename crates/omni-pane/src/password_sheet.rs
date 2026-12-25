//! Masked archive password recovery card (#416). When the active archive
//! listing or one of its extraction runs hits encrypted entries, this sheet
//! takes a password, verifies it against the archive through core's honest
//! end-to-end decode check, and on success stores it only in that tab's
//! session — never persisted, never logged, never written into any
//! [`omni_core::pager::Request`]. A refusal keeps the card open with the
//! input cleared; rendering is a thin overlay host pass, like the conflict
//! sheet.

use crate::Workspace;
use crate::commands::Overlay;
use crate::large_file::LargeFile;
use crate::surface_a11y::OnPress as _;
use crate::tab_view::TabView;
use crate::text_input::SetText as _;
use gpui::{Context, Window, prelude::*, px};
use gpui_component::{ActiveTheme, input::Input, input::InputState};
use omni_core::pager;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One open card: the tab whose archive is locked plus the verify state.
/// The password itself only lives in the input and the in-flight verify
/// closure; nothing on this struct stores it.
pub(crate) struct PasswordSheet {
    pub(crate) view: gpui::Entity<LargeFile>,
    pub(crate) archive: PathBuf,
    /// Masked single-line input: typed characters render as dots.
    pub(crate) input: gpui::Entity<InputState>,
    /// How many verifications refused the password so far.
    pub(crate) attempts: usize,
    /// A verification is in flight; the button holds until it lands.
    pub(crate) verifying: bool,
    /// Archive-level failure from the last verification, shown verbatim.
    pub(crate) error: Option<String>,
    /// Stops an in-flight verification when the card closes.
    pub(crate) cancelled: CancelOnDrop,
}

#[derive(Default)]
pub(crate) struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Workspace {
    /// Open the card over the active archive tab (#416). The tab is either
    /// a live archive listing or one whose listing failed because the
    /// archive is locked; a no-op when the tab already holds a verified
    /// password.
    pub(crate) fn offer_password_sheet(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self
            .views
            .get(&self.state.current())
            .and_then(TabView::as_large)
            .cloned()
        else {
            return;
        };
        if view.read(cx).password.is_some() {
            return;
        }
        let archive = view.read(cx).watched_path().to_owned();
        if !view.read(cx).archive_listing() && !pager::archive_locked(&archive) {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(w, cx)
                .masked(true)
                .placeholder("Archive password")
                .clean_on_escape()
        });
        input.update(cx, |input, cx| input.focus(w, cx));
        self.set_overlay(Overlay::Password(PasswordSheet {
            view,
            archive,
            input,
            attempts: 0,
            verifying: false,
            error: None,
            cancelled: CancelOnDrop::default(),
        }));
        cx.notify();
    }

    /// Verify the typed password against the archive in the background.
    /// `Ok(true)` stores the password in the tab's session and reloads the
    /// listing so encrypted entries join the selectable slice; `Ok(false)`
    /// keeps the card open and clears the input; `Err` shows the archive's
    /// own failure verbatim.
    pub(crate) fn password_verify_clicked(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.password_sheet_mut() else {
            return;
        };
        if sheet.verifying {
            return;
        }
        let password = sheet.input.read(cx).value().to_owned();
        if password.is_empty() {
            return;
        }
        let archive = sheet.archive.clone();
        sheet.verifying = true;
        let verify_password = password.clone();
        let cancelled = sheet.cancelled.0.clone();
        let work = cx.background_executor().spawn(async move {
            pager::verify_archive_password(&archive, &verify_password, &cancelled)
        });
        cx.spawn_in(w, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                let Some(sheet) = this.password_sheet_mut() else {
                    return;
                };
                sheet.verifying = false;
                match result {
                    Ok(true) => {
                        let taken = std::mem::replace(&mut this.overlay, None);
                        let sheet = match taken {
                            Some(Overlay::Password(sheet)) => sheet,
                            other => {
                                this.overlay = other;
                                return;
                            }
                        };
                        // The verified password lives only in this tab's
                        // session: dropped with the tab, never persisted.
                        sheet.view.update(cx, |view, cx| {
                            view.password = Some(password.to_string());
                            view.unlock_offered = true;
                            view.load(omni_core::pager::Request::default(), w, cx);
                        });
                        this.report_toast(
                            "Archive unlocked · encrypted entries are now selectable",
                            cx,
                        );
                        this.focus_current(w, cx);
                    }
                    Ok(false) => {
                        sheet.attempts += 1;
                        sheet
                            .input
                            .update(cx, |input, cx| input.set_text("", w, cx));
                        cx.notify();
                    }
                    Err(error) => {
                        sheet.error = Some(error.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Back out without unlocking: nothing was decrypted or written.
    pub(crate) fn password_cancelled(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.password_sheet_mut().is_none() {
            return;
        }
        self.dismiss_overlay();
        self.focus_after_overlay(w, cx);
        cx.notify();
    }

    fn password_sheet_mut(&mut self) -> Option<&mut PasswordSheet> {
        match &mut self.overlay {
            Some(Overlay::Password(sheet)) => Some(sheet),
            _ => None,
        }
    }
}

pub(crate) fn render_overlay_password(
    _this: &Workspace,
    overlay: &Overlay,
    _w: &Window,
    cx: &mut Context<Workspace>,
) -> gpui::AnyElement {
    let crate::commands::Overlay::Password(sheet) = overlay else {
        return gpui::div().into_any_element();
    };
    let verifying = sheet.verifying;
    let attempts = sheet.attempts;
    let problem = sheet
        .error
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| (attempts > 0).then(|| "Wrong password · try again".to_owned()));
    gpui::div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_2()
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            match event.keystroke.key.as_str() {
                "escape" => {
                    this.password_cancelled(w, cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    this.password_verify_clicked(w, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }))
        .child(gpui::Text::new(
            "password-message".into(),
            "This archive has encrypted entries. Enter its password to unlock \
             listing and extraction — it stays in this tab only."
                .into(),
        ))
        .child(Input::new(&sheet.input).aria_label(match &problem {
            Some(problem) => format!("Archive password, {problem}"),
            None => "Archive password".to_owned(),
        }))
        .children(
            problem
                .clone()
                .map(|problem| crate::ui::said("password-error", problem, true)),
        )
        .when_some(sheet.error.as_ref(), |el, error| {
            el.child(error.clone()).text_color(cx.theme().danger)
        })
        .when(attempts > 0, |el| {
            el.child("Wrong password · try again")
                .text_color(cx.theme().danger)
        })
        .child(
            gpui::div()
                .flex()
                .gap_2()
                .child(
                    gpui::div()
                        .id("password-cancel")
                        .role(gpui::Role::Button)
                        .aria_label("Cancel")
                        .child("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.password_cancelled(w, cx);
                        })),
                )
                .child(
                    gpui::div()
                        .id("password-verify")
                        .role(gpui::Role::Button)
                        .aria_label(if verifying { "Verifying…" } else { "Unlock" })
                        .aria_description("Default action")
                        .bg(cx.theme().border)
                        .child(if verifying { "Verifying…" } else { "Unlock" })
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.password_verify_clicked(w, cx);
                        })),
                ),
        )
        .into_any_element()
}
