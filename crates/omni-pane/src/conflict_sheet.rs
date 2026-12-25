//! Interactive collision-resolution sheet (#415). Before an extraction
//! writes anything, the shell scans the destination (core
//! [`omni_core::archive_extract::collisions`]) and, when names collide,
//! presents this sheet: a Replace / Skip answer per colliding entry,
//! Replace All / Skip All shortcuts, an apply-to-all checkbox and Cancel.
//! The answers collapse into core [`ConflictDecisions`] and ride the same
//! extraction seam as the no-collision run; Numbered stays the policy
//! whenever the sheet is not shown. Rendering is a thin overlay host
//! pass, like the shortcuts cheatsheet.

use crate::Workspace;
use crate::commands::Overlay;
use crate::files::OperationGuard;
use crate::large_file::LargeFile;
use crate::surface_a11y::OnPress as _;
use gpui::{Context, Window, prelude::*, px};
use gpui_component::ActiveTheme;
use omni_core::archive_extract::ConflictDecisions;
use std::path::PathBuf;

/// One open sheet: the pending extraction's targets plus the user's
/// answers so far. Holding the operation guard keeps every other file
/// operation out until the sheet resolves; dropping it (Cancel, tab
/// changed) releases the slot without any write.
pub(crate) struct ConflictSheet {
    pub(crate) view: gpui::Entity<LargeFile>,
    pub(crate) archive: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) selection: Vec<String>,
    pub(crate) guard: OperationGuard,
    /// Scanned colliding member names, in archive order.
    pub(crate) collisions: Vec<String>,
    pub(crate) decisions: ConflictDecisions,
    /// When set, a per-row answer applies to every collision at once
    /// and the run starts immediately.
    pub(crate) apply_to_all: bool,
    /// The tab's verified session password (#416), captured so the run
    /// the sheet starts extracts encrypted members too. Memory-only,
    /// dropped with the sheet.
    pub(crate) password: Option<String>,
}

impl ConflictSheet {
    /// Every row defaults to Skip: the existing files stay unless the
    /// user explicitly replaces them.
    fn new_decisions(collisions: &[String]) -> ConflictDecisions {
        ConflictDecisions {
            per_entry: collisions
                .iter()
                .map(|name| (name.clone(), false))
                .collect(),
            apply_all: None,
        }
    }
}

impl Workspace {
    fn conflict_sheet_mut(&mut self) -> Option<&mut ConflictSheet> {
        match &mut self.overlay {
            Some(Overlay::Conflict(sheet)) => Some(sheet),
            _ => None,
        }
    }

    /// One answer on a collision row. With the apply-to-all checkbox set,
    /// this single answer decides every collision and starts the run at
    /// once; otherwise it toggles just that row.
    pub(crate) fn conflict_row_clicked(
        &mut self,
        name: &str,
        replace: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.conflict_sheet_mut() else {
            return;
        };
        if sheet.apply_to_all {
            sheet.decisions.apply_all = Some(replace);
            let decisions = sheet.decisions.clone();
            self.conflict_proceed(decisions, w, cx);
            return;
        }
        sheet.decisions.per_entry.insert(name.to_owned(), replace);
        cx.notify();
    }

    /// The apply-to-all checkbox: toggling it only changes what a row
    /// click means, it never starts the run.
    pub(crate) fn conflict_apply_all_toggled(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.conflict_sheet_mut() else {
            return;
        };
        sheet.apply_to_all = !sheet.apply_to_all;
        cx.notify();
    }

    pub(crate) fn conflict_replace_all_clicked(
        &mut self,
        replace: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sheet) = self.conflict_sheet_mut() else {
            return;
        };
        sheet.decisions.apply_all = Some(replace);
        let decisions = sheet.decisions.clone();
        self.conflict_proceed(decisions, w, cx);
    }

    /// Extract: apply the per-entry answers (apply-to-all still wins when
    /// it was set by an earlier row click).
    pub(crate) fn conflict_extract_clicked(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.conflict_sheet_mut() else {
            return;
        };
        let decisions = sheet.decisions.clone();
        self.conflict_proceed(decisions, w, cx);
    }

    /// Back out before any write: release the guard and say so.
    pub(crate) fn conflict_cancelled(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.conflict_sheet_mut().is_none() {
            return;
        }
        self.dismiss_overlay();
        self.report_toast("Extraction cancelled · nothing was written", cx);
        self.focus_after_overlay(w, cx);
        cx.notify();
    }

    /// Resolve the sheet into the run: the tab must still be the same
    /// archive listing, or the sheet is dropped with nothing written.
    fn conflict_proceed(
        &mut self,
        decisions: ConflictDecisions,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let taken = std::mem::replace(&mut self.overlay, None);
        let sheet = match taken {
            Some(Overlay::Conflict(sheet)) => sheet,
            other => {
                self.overlay = other;
                return;
            }
        };
        let still_listing = sheet.view.read(cx).is_archive_listing_at(&sheet.archive);
        if !still_listing {
            self.report_toast("The archive tab changed · extraction cancelled", cx);
            self.focus_current(w, cx);
            return;
        }
        let policy = decisions.policy();
        self.start_extraction_with(
            sheet.view,
            sheet.destination,
            sheet.guard,
            sheet.selection,
            policy,
            decisions,
            sheet.password,
            w,
            cx,
        );
        self.focus_current(w, cx);
    }

    /// Open the sheet over the pending extraction. Nothing has been
    /// written yet — the scan ran before this.
    pub(crate) fn offer_conflict_sheet(
        &mut self,
        view: gpui::Entity<LargeFile>,
        destination: PathBuf,
        archive: PathBuf,
        selection: Vec<String>,
        guard: OperationGuard,
        collisions: Vec<String>,
        password: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        w.focus(&self.overlay_focus, cx);
        self.set_overlay(Overlay::Conflict(ConflictSheet {
            view,
            archive,
            destination,
            selection,
            guard,
            collisions: collisions.clone(),
            decisions: ConflictSheet::new_decisions(&collisions),
            apply_to_all: false,
            password,
        }));
        cx.notify();
    }
}

/// A click target with the chosen state marked by a check.
fn choice(label: &'static str, chosen: bool) -> String {
    if chosen {
        format!("{label} ✓")
    } else {
        label.to_owned()
    }
}

pub(crate) fn render_overlay_conflict(
    _this: &Workspace,
    overlay: &Overlay,
    _w: &Window,
    cx: &mut Context<Workspace>,
) -> gpui::AnyElement {
    let crate::commands::Overlay::Conflict(sheet) = overlay else {
        return gpui::div().into_any_element();
    };
    let collisions = sheet.collisions.len();
    let destination = sheet.destination.display().to_string();
    gpui::div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_2()
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.conflict_cancelled(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(gpui::Text::new(
            "conflict-message".into(),
            format!(
                "{collisions} name{} in the archive already exist{} in {destination}",
                if collisions == 1 { "" } else { "s" },
                if collisions == 1 { "s" } else { "" },
            )
            .into(),
        ))
        .child(gpui::Text::new(
            "conflict-help".into(),
            "Choose per file, apply one answer to all, or skip everything.".into(),
        ))
        .children(sheet.collisions.iter().enumerate().map(|(index, name)| {
            let name = name.clone();
            let replace = sheet.decisions.per_entry.get(&name).copied() == Some(true);
            let for_replace = name.clone();
            gpui::div()
                .flex()
                .gap_2()
                .child(gpui::Text::new(
                    ("conflict-name", index).into(),
                    name.escape_debug().to_string().into(),
                ))
                .child(
                    gpui::div()
                        .id(("conflict-replace", index))
                        .role(gpui::Role::RadioButton)
                        .aria_label(format!("Replace {}", for_replace.escape_debug()))
                        .aria_description("Overwrites the existing file")
                        .aria_toggled(crate::ui::toggled(replace))
                        .child(choice("Replace", replace))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.conflict_row_clicked(&for_replace, true, w, cx);
                        })),
                )
                .child(
                    gpui::div()
                        .id(("conflict-skip", index))
                        .role(gpui::Role::RadioButton)
                        .aria_label(format!("Skip {}", name.escape_debug()))
                        .aria_description("Keeps the existing file, the default")
                        .aria_toggled(crate::ui::toggled(!replace))
                        .child(choice("Skip", !replace))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.conflict_row_clicked(&name, false, w, cx);
                        })),
                )
        }))
        .child(
            gpui::div()
                .id("conflict-apply-all")
                .role(gpui::Role::CheckBox)
                .aria_label("Apply to all collisions")
                .aria_toggled(crate::ui::toggled(sheet.apply_to_all))
                .child(format!(
                    "Apply to all collisions: {}",
                    if sheet.apply_to_all { "On" } else { "Off" }
                ))
                .on_press(cx.listener(|this, _, _, cx| {
                    this.conflict_apply_all_toggled(cx);
                })),
        )
        .child(
            gpui::div()
                .flex()
                .gap_2()
                .child(
                    gpui::div()
                        .id("conflict-cancel")
                        .role(gpui::Role::Button)
                        .aria_label("Cancel")
                        .child("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.conflict_cancelled(w, cx);
                        })),
                )
                .child(
                    gpui::div()
                        .id("conflict-skip-all")
                        .role(gpui::Role::Button)
                        .aria_label("Skip All")
                        .child("Skip All")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.conflict_replace_all_clicked(false, w, cx);
                        })),
                )
                .child(
                    gpui::div()
                        .id("conflict-replace-all")
                        .role(gpui::Role::Button)
                        .aria_label("Replace All")
                        .aria_description("Destructive: overwrites every existing file")
                        .child("Replace All")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.conflict_replace_all_clicked(true, w, cx);
                        })),
                )
                .child(
                    gpui::div()
                        .id("conflict-extract")
                        .role(gpui::Role::Button)
                        .aria_label("Extract")
                        .aria_description("Default action")
                        .bg(cx.theme().border)
                        .child("Extract")
                        .on_press(cx.listener(|this, _, w, cx| {
                            this.conflict_extract_clicked(w, cx);
                        })),
                ),
        )
        .into_any_element()
}
