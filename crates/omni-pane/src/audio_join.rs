//! `Split Audio by Markers / Chapters…` and `Merge Audio Files…` (#640): one
//! sheet picks the output format (and, for a merge, the track order and join),
//! then a managed job writes new sibling files. Sources are only read.

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::PressUnless as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme, Disableable, button::ButtonVariants};
use omni_core::audio_edit::{
    convert::{self, Stage, Target},
    options::{AudioExportOptions, BITRATES_KBPS, RateControl, WavSample, sample_rates},
    structure::{AudioConcatPlan, AudioInput, AudioSplitPlan, Join, writable_targets},
};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind};

use crate::Workspace;
use crate::commands::Overlay;
use crate::jobs::JobManager;

pub(crate) enum JoinMode {
    Split {
        source: PathBuf,
        plan: AudioSplitPlan,
    },
    /// Files in playback order.
    Merge { tracks: Vec<PathBuf> },
}

pub(crate) struct AudioJoinSheet {
    pub(crate) mode: JoinMode,
    /// `None` until the local encoders have been read.
    pub(crate) targets: Option<Vec<Target>>,
    pub(crate) options: AudioExportOptions,
    pub(crate) join: Join,
    focus: FocusHandle,
}

impl AudioJoinSheet {
    pub(crate) fn label(&self) -> &'static str {
        match self.mode {
            JoinMode::Split { .. } => "Split Audio by Markers / Chapters",
            JoinMode::Merge { .. } => "Merge Audio Files",
        }
    }

    /// Why the job cannot start yet.
    pub(crate) fn blocker(&self) -> Option<String> {
        match &self.targets {
            None => return Some("Checking the local audio encoders…".into()),
            Some(targets) if targets.is_empty() => {
                return Some("FFmpeg unavailable. Install FFmpeg to write audio.".into());
            }
            Some(_) => {}
        }
        if let JoinMode::Merge { tracks } = &self.mode
            && tracks.len() < 2
        {
            return Some("Add at least two audio files".into());
        }
        self.options.validate().err()
    }

    /// Switch format, keeping the other choices the new one still supports.
    pub(crate) fn set_target(&mut self, target: Target) {
        let old = &self.options;
        let mut options = AudioExportOptions::new(target);
        if options.rate.is_some() && matches!(old.rate, Some(RateControl::Bitrate(_))) {
            options.rate = old.rate;
        }
        options.sample_rate = old.sample_rate.filter(|r| sample_rates(target).contains(r));
        options.channels = old.channels;
        options.wav_sample = old.wav_sample;
        options.loudness_lufs = old.loudness_lufs;
        self.options = options;
    }

    pub(crate) fn move_track(&mut self, index: usize, step: isize) {
        if let JoinMode::Merge { tracks } = &mut self.mode
            && let Some(other) = index.checked_add_signed(step)
            && index.max(other) < tracks.len()
        {
            tracks.swap(index, other);
        }
    }

    fn remove_track(&mut self, index: usize) {
        if let JoinMode::Merge { tracks } = &mut self.mode
            && index < tracks.len()
        {
            tracks.remove(index);
        }
    }
}

/// Audio files a merge can take, by name; the job checks their streams.
pub(crate) fn is_audio(path: &Path) -> bool {
    omni_core::viewer::detect_kind(path) == Some(omni_core::viewer::ViewerKind::Audio)
}

pub(crate) fn split_job(source: PathBuf, plan: AudioSplitPlan, options: AudioExportOptions) -> Job {
    let title = format!("Split {}", crate::name(&source));
    // Retry Failed reruns this closure, which must not repeat finished tracks.
    let published = Mutex::new(HashMap::<usize, PathBuf>::new());
    Job::new(
        JobKind::AudioExport,
        ConcurrencyClass::HeavyExclusive,
        title,
        vec![source],
        move |ctx, source| {
            let count = plan.segments.len();
            for index in 0..count {
                ctx.check()?;
                ctx.step(format!("Track {} of {count}", index + 1));
                ctx.fraction(index as f32 / count as f32);
                let mut published = published.lock().unwrap_or_else(|e| e.into_inner());
                if published.get(&index).is_some_and(|path| path.is_file()) {
                    continue;
                }
                let output = plan
                    .export_segment(
                        index,
                        source,
                        &options,
                        &|| ctx.is_cancelled(),
                        &|staged, wanted| ctx.publish(staged, wanted, Collision::NumberFrom(2)),
                    )
                    .map_err(|e| e.to_string())?;
                published.insert(index, output);
            }
            ctx.completion_message(format!("Created {count} tracks"));
            Ok(())
        },
    )
    .guard_sources()
}

fn merge_job(tracks: Vec<PathBuf>, join: Join, options: AudioExportOptions) -> Job {
    let title = format!("Merge {} audio files", tracks.len());
    Job::new(
        JobKind::Merge,
        ConcurrencyClass::HeavyExclusive,
        title,
        vec![tracks[0].clone()],
        move |ctx, first| {
            let cancelled = || ctx.is_cancelled();
            ctx.step("Reading inputs");
            let mut inputs = Vec::with_capacity(tracks.len());
            for track in &tracks {
                ctx.check()?;
                inputs.push(AudioInput::probe(track, &cancelled).map_err(|e| format!("{e:#}"))?);
            }
            let plan = AudioConcatPlan::new(inputs, join, options.clone())?;
            let folder = first.parent().ok_or("Missing folder")?;
            let stem = first.file_stem().ok_or("Missing source name")?;
            let mut name = stem.to_os_string();
            name.push(format!("-merged.{}", plan.options.target.extension()));
            let stage = Stage::new(folder).map_err(|e| e.to_string())?;
            ctx.step("Merging");
            let staged = plan.export(&stage, &cancelled).map_err(|e| e.to_string())?;
            let output = ctx.publish(&staged, &folder.join(name), Collision::NumberFrom(2))?;
            ctx.completion_message(format!("Created {}", crate::name(&output)));
            Ok(())
        },
    )
    .guard_sources()
}

impl Workspace {
    fn audio_tab(&self) -> Option<gpui::Entity<crate::audio::AudioView>> {
        self.views.get(&self.state.current())?.as_audio().cloned()
    }

    /// Plan a split of the active audio tab's file and ask for a format.
    pub(crate) fn open_split_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.audio_tab() else {
            return;
        };
        match view.read(cx).split_plan() {
            Ok((source, plan)) => {
                self.open_audio_sheet(JoinMode::Split { source, plan }, window, cx)
            }
            Err(reason) => self.report_failure(&reason, cx),
        }
    }

    /// Merge the given files, else the Explorer selection, else start from the
    /// active audio file and let the sheet add more.
    pub(crate) fn open_merge_sheet(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut tracks = explicit.unwrap_or_else(|| self.multi_selection(cx));
        tracks.retain(|path| is_audio(path));
        if tracks.len() < 2 {
            tracks = match self.audio_tab() {
                Some(view) => vec![view.read(cx).path().to_path_buf()],
                None => {
                    self.report_toast("Select two or more audio files to merge", cx);
                    return;
                }
            };
        }
        self.open_audio_sheet(JoinMode::Merge { tracks }, window, cx);
    }

    /// Whether `Merge Audio Files…` has something to start from.
    pub(crate) fn merge_audio_offered(&self, cx: &App) -> bool {
        self.audio_tab().is_some()
            || self
                .multi_selection(cx)
                .iter()
                .filter(|path| is_audio(path))
                .count()
                >= 2
    }

    fn open_audio_sheet(&mut self, mode: JoinMode, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.set_overlay(Overlay::AudioJoin(AudioJoinSheet {
            mode,
            targets: None,
            options: AudioExportOptions::new(Target::Flac),
            join: Join::Butt,
            focus,
        }));
        self.ensure_visible(window, cx);
        cx.notify();
        // The first encoder query runs FFmpeg.
        let found = cx
            .background_executor()
            .spawn(async { writable_targets(&convert::probe_encoders()) });
        cx.spawn(async move |weak, cx| {
            let targets = found.await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(sheet) = this.audio_join_sheet() {
                    if let Some(&first) = targets.first()
                        && !targets.contains(&sheet.options.target)
                    {
                        sheet.set_target(first);
                    }
                    sheet.targets = Some(targets);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn audio_join_sheet(&mut self) -> Option<&mut AudioJoinSheet> {
        match &mut self.overlay {
            Some(Overlay::AudioJoin(sheet)) => Some(sheet),
            _ => None,
        }
    }

    fn edit_audio_sheet(&mut self, edit: impl FnOnce(&mut AudioJoinSheet), cx: &mut Context<Self>) {
        if let Some(sheet) = self.audio_join_sheet() {
            edit(sheet);
            cx.notify();
        }
    }

    fn add_merge_tracks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                let _ = weak.update(cx, |this, cx| {
                    this.edit_audio_sheet(
                        |sheet| {
                            if let JoinMode::Merge { tracks } = &mut sheet.mode {
                                tracks.extend(paths.into_iter().filter(|p| is_audio(p)));
                            }
                        },
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub(crate) fn close_audio_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay();
        self.ensure_visible(window, cx);
        self.focus_after_overlay(window, cx);
        cx.notify();
    }

    pub(crate) fn run_audio_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.audio_join_sheet() else {
            return;
        };
        if sheet.blocker().is_some() {
            return;
        }
        let options = sheet.options.clone();
        let job = match &sheet.mode {
            JoinMode::Split { source, plan } => split_job(source.clone(), plan.clone(), options),
            JoinMode::Merge { tracks } => merge_job(tracks.clone(), sheet.join, options),
        };
        self.close_audio_sheet(window, cx);
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(job, cx);
        });
    }
}

/// One row of mutually exclusive choices.
fn choices<T: Clone + PartialEq + 'static>(
    key: &'static str,
    title: &'static str,
    selected: T,
    options: Vec<(SharedString, T)>,
    apply: fn(&mut AudioJoinSheet, T),
    cx: &mut Context<Workspace>,
) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(div().w(px(90.)).child(title))
        .children(options.into_iter().enumerate().map(|(i, (label, value))| {
            let chosen = value == selected;
            crate::ui::labeled_button((key, i), gpui_component::Size::XSmall)
                .accessibility_label(format!("{title}: {label}"))
                .aria_selected(chosen)
                .label(label)
                .when(chosen, |b| b.primary())
                .on_press(cx.listener(move |this, _, _, cx| {
                    let value = value.clone();
                    this.edit_audio_sheet(|sheet| apply(sheet, value), cx);
                }))
        }))
        .into_any_element()
}

fn target_label(target: Target) -> &'static str {
    match target {
        Target::Wav(_) => "WAV",
        Target::Flac => "FLAC",
        Target::Aac => "AAC (M4A)",
        Target::Alac => "ALAC (M4A)",
        Target::Mp3 => "MP3",
        Target::Opus => "Opus",
        Target::Vorbis => "OGG",
        Target::Aiff => "AIFF",
        Target::Caf => "CAF",
        Target::M4r => "M4R",
        Target::Wma => "WMA",
        Target::Ac3 => "AC3",
        Target::Amr => "AMR",
        _ => "Other",
    }
}

fn time(ms: u64) -> String {
    format!("{}:{:02}.{}", ms / 60_000, ms / 1000 % 60, ms / 100 % 10)
}

fn track_rows(sheet: &AudioJoinSheet, cx: &mut Context<Workspace>) -> AnyElement {
    let list = div()
        .id("audio-join-tracks")
        .flex()
        .flex_col()
        .gap_1()
        .max_h(px(220.))
        .overflow_y_scroll();
    match &sheet.mode {
        JoinMode::Split { plan, .. } => list
            .children(plan.segments.iter().map(|segment| {
                div().child(format!(
                    "{}  ({} – {})",
                    segment.name,
                    time(segment.start_ms),
                    time(segment.end_ms)
                ))
            }))
            .into_any_element(),
        JoinMode::Merge { tracks } => list
            .children(tracks.iter().enumerate().map(|(i, track)| {
                let step = |id: &'static str, label: &'static str, step: isize| {
                    crate::ui::labeled_button((id, i), gpui_component::Size::XSmall)
                        .label(label)
                        .disabled(i.checked_add_signed(step).is_none_or(|n| n >= tracks.len()))
                };
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().truncate().child(format!(
                        "{}. {}",
                        i + 1,
                        crate::name(track)
                    )))
                    .child(
                        step("audio-join-up", "↑", -1)
                            .accessibility_label(format!("Move {} up", crate::name(track)))
                            .on_press(cx.listener(move |this, _, _, cx| {
                                this.edit_audio_sheet(|s| s.move_track(i, -1), cx);
                            })),
                    )
                    .child(
                        step("audio-join-down", "↓", 1)
                            .accessibility_label(format!("Move {} down", crate::name(track)))
                            .on_press(cx.listener(move |this, _, _, cx| {
                                this.edit_audio_sheet(|s| s.move_track(i, 1), cx);
                            })),
                    )
                    .child(
                        crate::ui::labeled_button(
                            ("audio-join-remove", i),
                            gpui_component::Size::XSmall,
                        )
                        .label("Remove")
                        .accessibility_label(format!("Remove {}", crate::name(track)))
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.edit_audio_sheet(|s| s.remove_track(i), cx);
                        })),
                    )
            }))
            .into_any_element(),
    }
}

pub(crate) fn render_overlay_audio_join(
    overlay: &Overlay,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::AudioJoin(sheet) = overlay else {
        return div().into_any_element();
    };
    let options = &sheet.options;
    let target = options.target;
    let mut rows = Vec::new();
    if let Some(targets) = &sheet.targets {
        rows.push(choices(
            "audio-join-format",
            "Format",
            target,
            targets
                .iter()
                .map(|&t| (target_label(t).into(), t))
                .collect(),
            |sheet, t| sheet.set_target(t),
            cx,
        ));
    }
    if let Some(rate @ RateControl::Bitrate(_)) = options.rate {
        rows.push(choices(
            "audio-join-bitrate",
            "Bitrate",
            rate,
            BITRATES_KBPS
                .iter()
                .map(|&k| (format!("{k}k").into(), RateControl::Bitrate(k)))
                .collect(),
            |sheet, rate| sheet.options.rate = Some(rate),
            cx,
        ));
    }
    if !sample_rates(target).is_empty() {
        let mut rates: Vec<(SharedString, Option<u32>)> = vec![("Original".into(), None)];
        rates.extend(
            sample_rates(target)
                .iter()
                .map(|&r| (format!("{r} Hz").into(), Some(r))),
        );
        rows.push(choices(
            "audio-join-rate",
            "Sample rate",
            options.sample_rate,
            rates,
            |sheet, rate| sheet.options.sample_rate = rate,
            cx,
        ));
    }
    if target != Target::Amr {
        rows.push(choices(
            "audio-join-channels",
            "Channels",
            options.channels,
            vec![
                ("Original".into(), None),
                ("Mono".into(), Some(1)),
                ("Stereo".into(), Some(2)),
            ],
            |sheet, channels| sheet.options.channels = channels,
            cx,
        ));
    }
    if matches!(target, Target::Wav(_)) {
        rows.push(choices(
            "audio-join-depth",
            "Bit depth",
            options.wav_sample,
            vec![
                ("16-bit".into(), WavSample::Pcm16),
                ("24-bit".into(), WavSample::Pcm24),
                ("32-bit float".into(), WavSample::Float32),
            ],
            |sheet, depth| sheet.options.wav_sample = depth,
            cx,
        ));
    }
    rows.push(choices(
        "audio-join-loudness",
        "Loudness",
        options.loudness_lufs.is_some(),
        vec![
            ("As is".into(), false),
            ("Normalize to -16 LUFS".into(), true),
        ],
        |sheet, on| sheet.options.loudness_lufs = on.then_some(-16.0),
        cx,
    ));
    let merging = matches!(sheet.mode, JoinMode::Merge { .. });
    if merging {
        let join_row = |key, title, kind: fn(u64) -> Join, cx: &mut Context<Workspace>| {
            let lengths = [500, 1_000, 2_000, 5_000];
            let mut options: Vec<(SharedString, Join)> = vec![("None".into(), Join::Butt)];
            options
                .extend(lengths.map(|ms| (format!("{} s", ms as f64 / 1000.0).into(), kind(ms))));
            // A row whose join is not in use shows "None".
            let selected = options
                .iter()
                .map(|(_, join)| *join)
                .find(|join| *join == sheet.join)
                .unwrap_or_default();
            choices(
                key,
                title,
                selected,
                options,
                |sheet, join| sheet.join = join,
                cx,
            )
        };
        rows.push(join_row("audio-join-gap", "Silence gap", Join::Gap, cx));
        rows.push(join_row(
            "audio-join-fade",
            "Crossfade",
            Join::Crossfade,
            cx,
        ));
    }
    let blocker = sheet.blocker();
    let tracks = track_rows(sheet, cx);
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
                "escape" => this.close_audio_sheet(w, cx),
                "enter" => this.run_audio_sheet(w, cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .child(tracks)
        .when(merging, |el| {
            el.child(
                div().flex().child(
                    crate::ui::labeled_button("audio-join-add", gpui_component::Size::XSmall)
                        .label("Add Files…")
                        .on_press(cx.listener(|this, _, w, cx| this.add_merge_tracks(w, cx))),
                ),
            )
        })
        .children(rows)
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child("New files are written beside the source; nothing is replaced."),
        )
        .when_some(blocker.clone(), |el, reason| {
            el.child(div().text_color(cx.theme().danger).child(reason.clone()))
                .child(crate::ui::said("audio-join-blocker", reason, true))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    crate::ui::labeled_button("audio-join-cancel", gpui_component::Size::Small)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| this.close_audio_sheet(w, cx))),
                )
                .child(
                    crate::ui::labeled_button("audio-join-run", gpui_component::Size::Small)
                        .primary()
                        .label(if merging { "Merge" } else { "Split" })
                        .on_press_unless(
                            blocker.is_some(),
                            cx.listener(|this, _, w, cx| this.run_audio_sheet(w, cx)),
                        ),
                ),
        )
        .into_any_element()
}
