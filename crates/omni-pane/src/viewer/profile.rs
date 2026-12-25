//! The ColorSync profile picker and Soft Proof state (#451). One compact
//! card over the canvas' right edge lists the local ICC profiles the
//! omni-core model discovers; the chosen profile commits through the shared
//! command in the picker's mode — an undoable Assign tag, an undoable
//! Convert color-match, or the Soft Proof preview source. The Soft Proof
//! itself is display-only derivation, exactly like the Adjust Color draft:
//! the canvas derivation folds it over the session's pixels and the file is
//! never touched.

use super::ImageView;
use crate::surface_a11y::OnPress as _;
use crate::viewer_commands::{ImageViewCommand, ProfileMode};
use gpui::Role;
use gpui::{AnyElement, Context, Window, div, prelude::*, px};
use gpui_component::ActiveTheme;
use omni_core::image_color::{IccProfile, LocalProfile, list_profiles, profile_search_dirs};
use std::sync::Arc;

/// An open profile picker: the mode it commits into and the local profiles
/// it offers.
pub(crate) struct ProfilePicker {
    pub(crate) mode: ProfileMode,
    pub(crate) profiles: Vec<LocalProfile>,
}

impl ProfilePicker {
    /// The card's heading.
    fn heading(&self) -> &'static str {
        match self.mode {
            ProfileMode::Assign => "Assign ColorSync Profile",
            ProfileMode::Convert => "Convert to Profile",
            ProfileMode::SoftProof => "Soft Proof with Profile",
        }
    }
}

/// The chosen Soft Proof output profile and whether the preview is on.
/// Display-only: the file's pixels are never touched by a proof.
#[derive(Clone)]
pub(crate) struct SoftProof {
    pub(crate) name: String,
    pub(crate) data: Arc<Vec<u8>>,
    pub(crate) enabled: bool,
}

impl ImageView {
    /// Whether the Soft Proof verbs exist on this source: any loaded
    /// single-raster canvas. Proving is a preview, so decode-only formats
    /// stay eligible.
    pub(super) fn can_proof(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self.dimensions.is_some()
            && !self.svg_split
            && !self.is_multipage_tiff()
    }

    pub(super) fn open_profile_picker(&mut self, mode: ProfileMode, cx: &mut Context<Self>) {
        self.open_profile_picker_from(mode, &profile_search_dirs(), cx);
    }

    /// The open, over an explicit directory list — the production path
    /// passes the ColorSync search dirs; tests inject a fixture folder.
    pub(crate) fn open_profile_picker_from(
        &mut self,
        mode: ProfileMode,
        dirs: &[std::path::PathBuf],
        cx: &mut Context<Self>,
    ) {
        if !self.can_proof() {
            return;
        }
        self.profile_picker = Some(ProfilePicker {
            mode,
            profiles: list_profiles(dirs),
        });
        cx.notify();
    }

    pub(super) fn close_profile_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.profile_picker.take().is_some() {
            window.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    /// Commit the picker's chosen profile. The command carries the list
    /// index; the bytes resolve here (profiles are small, and the picker is
    /// open — they were just listed). Refusals land in the footer notice.
    pub(super) fn commit_profile(
        &mut self,
        mode: ProfileMode,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self
            .profile_picker
            .as_ref()
            .and_then(|picker| picker.profiles.get(index))
            .cloned()
        else {
            return;
        };
        self.close_profile_picker(window, cx);
        let Ok(data) = std::fs::read(&profile.path) else {
            self.edit_notice = Some("Unable to read the selected profile".into());
            cx.notify();
            return;
        };
        let parsed = IccProfile::parse(&data);
        match mode {
            ProfileMode::Assign => {
                let Some(_) = parsed else {
                    self.edit_notice = Some("That file is not a usable ICC profile".into());
                    cx.notify();
                    return;
                };
                self.apply_edit(
                    omni_core::image_edit::ImageEditOp::AssignProfile {
                        name: profile.name,
                        data,
                    },
                    window,
                    cx,
                );
            }
            ProfileMode::Convert => {
                // The pixel pipeline holds RGBA; converting into a non-RGB
                // space (a CMYK printer profile) has no raster target, so
                // it is refused honestly rather than silently mis-tagged.
                if !parsed.is_some_and(|p| p.is_rgb()) {
                    self.edit_notice = Some("Only RGB profiles can be conversion targets".into());
                    cx.notify();
                    return;
                }
                let (from_name, from_data) = match self.edits.session_profile() {
                    Some((name, data)) => (name.to_owned(), data.to_vec()),
                    None => (String::new(), Vec::new()),
                };
                self.apply_edit(
                    omni_core::image_edit::ImageEditOp::ConvertProfile {
                        name: profile.name,
                        data,
                        from_name,
                        from_data,
                    },
                    window,
                    cx,
                );
            }
            ProfileMode::SoftProof => {
                // The proof pass renders proof values back through an RGB
                // raster context, so the same honest refusal applies.
                if !parsed.is_some_and(|p| p.is_rgb()) {
                    self.edit_notice =
                        Some("Only RGB profiles can proof against this canvas".into());
                    cx.notify();
                    return;
                }
                self.soft_proof = Some(SoftProof {
                    name: profile.name,
                    data: Arc::new(data),
                    enabled: true,
                });
                cx.notify();
            }
        }
    }

    /// Flip the Soft Proof preview (#451). Display-only: invalidating the
    /// derived canvas is the whole effect on screen.
    pub(super) fn toggle_soft_proof(&mut self, cx: &mut Context<Self>) {
        let Some(proof) = &mut self.soft_proof else {
            return;
        };
        proof.enabled = !proof.enabled;
        cx.notify();
    }

    /// The proof as the canvas derivation consumes it: `None` while unset
    /// or off, else the profile bytes. The name is the derivation's cache
    /// key half.
    pub(super) fn active_proof(&self) -> Option<(&str, &[u8])> {
        let proof = self.soft_proof.as_ref().filter(|proof| proof.enabled)?;
        Some((&proof.name, &proof.data))
    }

    // --- test seams ---

    #[cfg(test)]
    pub(crate) fn profile_picker_open(&self) -> bool {
        self.profile_picker.is_some()
    }

    #[cfg(test)]
    pub(crate) fn profile_picker_mode(&self) -> Option<ProfileMode> {
        self.profile_picker.as_ref().map(|picker| picker.mode)
    }

    #[cfg(test)]
    pub(crate) fn profile_picker_count(&self) -> usize {
        self.profile_picker
            .as_ref()
            .map(|picker| picker.profiles.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn soft_proof_state(&self) -> Option<(String, bool)> {
        self.soft_proof
            .as_ref()
            .map(|proof| (proof.name.clone(), proof.enabled))
    }

    /// The profile name the Inspector reports: the session's tag, else the
    /// file's embedded profile, else the native probe's report.
    pub(crate) fn effective_profile_name(&self) -> Option<String> {
        if let Some((name, _)) = self.edits.session_profile() {
            return Some(name.to_owned());
        }
        if let Some((name, _)) = &self.embedded_profile {
            return Some(name.clone());
        }
        self.native_info
            .as_ref()
            .and_then(|info| info.profile.clone())
    }

    /// The picker card, floating over the canvas' right edge. Each row
    /// dispatches the shared CommitProfile command with its list index.
    pub(super) fn profile_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.profile_picker.as_ref()?;
        let run = self.shell.workspace_run.clone();
        let muted = cx.theme().muted_foreground;
        let mut rows = Vec::new();
        if picker.profiles.is_empty() {
            rows.push(
                div()
                    .text_color(muted)
                    .text_size(px(11.))
                    .child(gpui::text!("No local ICC profiles found"))
                    .into_any_element(),
            );
        }
        for (index, profile) in picker.profiles.iter().enumerate() {
            let command = crate::commands::Command::Viewer(
                crate::viewer_commands::ViewerCommand::Image(ImageViewCommand::CommitProfile {
                    mode: picker.mode,
                    index,
                }),
            );
            let run = run.clone();
            rows.push(
                div()
                    .id(("image-profile-row", index))
                    .role(Role::Button)
                    .aria_label(profile.name.clone())
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .hover(|style| style.bg(cx.theme().accent.opacity(0.15)))
                    .on_press(move |_, window, cx| {
                        if let Some(run) = &run {
                            run(command, window, cx);
                        }
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .max_w(px(210.))
                            .text_ellipsis()
                            .child(profile.name.clone()),
                    )
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("image-profile-picker")
                .occlude()
                .absolute()
                .top_3()
                .right_3()
                .w(px(240.))
                .max_h(px(320.))
                .overflow_y_scroll()
                .rounded(px(10.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .shadow_lg()
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(gpui::text!(picker.heading())),
                )
                .children(rows)
                .into_any_element(),
        )
    }
}
