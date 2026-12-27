use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Context, FocusHandle, Focusable, IntoElement, Render, Subscription, Window, canvas, div,
    prelude::*,
};
use omni_core::{
    MediaState, Resource,
    video_host_policy::{self, VideoPlaybackAction},
    viewer,
};

use crate::command_registry::KEY_CTX_VIDEO;
use crate::commands::Command;
use crate::file_watch;
use crate::viewer_commands::{VideoCommand, ViewerCommand};
use crate::viewer_shell::{ViewerMenuEntry, ViewerShell, render_error_card};
use gpui_component::{
    button::ButtonVariants as _,
    menu::{ContextMenuExt, PopupMenu},
};

use native::NativeVideoHost;

#[cfg(all(test, target_os = "macos"))]
mod dispatch_test;

/// Video container tab (#408): local MP4/MOV/M4V play through macOS's
/// native AVKit `AVPlayerView` — play/pause, timeline seeking, elapsed/total
/// time, volume and fullscreen come from the native control set, so the
/// GPUI shell draws no transport. Codec honesty: MKV and WebM open the same
/// viewer and show the unsupported-container card; a corrupt or truncated
/// MP4 surfaces a playback-failure card, never a hang. Lifecycle is the
/// omni-core host policy executed here: the native surface attaches only
/// while this tab is its pane's active tab in a visible, active window;
/// deactivation edges pause; an inactive tab tears the player down.
/// Nothing persists: `MediaState::Video {}` carries no playback state, so
/// closing and reopening starts clean from the beginning and session
/// restore brings the tab back without position, speed or play state.
pub struct VideoView {
    path: PathBuf,
    shell: ViewerShell,
    /// Detected container label (`MP4`, `MOV`, `M4V`, `MKV`, `WebM`).
    container: Option<String>,
    /// Bounded quick container metadata rows (Inspector parity).
    rows: Vec<(String, String)>,
    /// FFprobe stream details (#638); empty until they arrive, or without it.
    streams: Vec<(String, String)>,
    file_size: u64,
    probed: bool,
    /// The native AVKit host: `AVPlayerView` + `AVPlayer`, attached only
    /// while the host policy says so.
    host: NativeVideoHost,
    /// Host-policy inputs delivered by the workspace sync.
    tab_active: bool,
    pane_visible: bool,
    /// A palette, dialog or popover needs the space the native view covers.
    obscured: bool,
    /// Set when AVFoundation reports the player item failed (corrupt or
    /// truncated file): the surface swaps to the shared playback-failure
    /// card and the native view is torn down.
    playback_failed: Option<String>,
    /// Window activation/deactivation edges re-run the policy even though
    /// the workspace sync never fires for them.
    _activation: Option<Subscription>,
    /// #627 In/Out markers in milliseconds. Runtime-only: never part of
    /// `Resource`, so session restore cannot bring them back.
    trim: (Option<u64>, Option<u64>),
}

impl VideoView {
    pub fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell = ViewerShell::new(&path, on_command, cx);
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.apply_policy(window, cx);
        });
        let mut this = Self {
            path,
            shell,
            container: None,
            rows: Vec::new(),
            streams: Vec::new(),
            file_size: 0,
            probed: false,
            host: NativeVideoHost::new(),
            tab_active: true,
            pane_visible: true,
            obscured: false,
            playback_failed: None,
            _activation: Some(activation),
            trim: (None, None),
        };
        this.reload(window, cx);
        file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| this.reload(w, cx),
        );
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.shell.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Video {},
        }
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::Video {
            container: self.container.clone().unwrap_or_else(|| "Video".into()),
            file_size: self.file_size,
            has_size: self.file_size > 0,
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), crate::name(&self.path)),
            (
                "Container".into(),
                self.container.clone().unwrap_or_else(|| "Video".into()),
            ),
        ];
        if self.file_size > 0 {
            rows.push(("Size".into(), format!("{} bytes", self.file_size)));
        }
        rows.extend(self.rows.clone());
        rows.extend(self.streams.clone());
        let time = |at: Option<u64>| at.map(omni_core::viewer::format_audio_time);
        if self.trim != (None, None) {
            rows.push((
                "Trim range".into(),
                format!(
                    "{} – {}",
                    time(self.trim.0).unwrap_or_else(|| "start".into()),
                    time(self.trim.1).unwrap_or_else(|| "end".into())
                ),
            ));
        }
        rows
    }

    /// Whether the native player is actually decoding right now (tab-label
    /// liveness parity with the audio viewer). The rate lives inside the
    /// native player, so this is a direct, cheap query — never a guess from
    /// a GPUI-drawn transport we do not draw.
    pub fn is_playing(&self) -> bool {
        self.host.is_playing()
    }

    /// The playhead, or 0 before the player exists.
    pub fn position_ms(&self) -> u64 {
        self.host.position_ms()
    }

    pub fn trim_markers(&self) -> (Option<u64>, Option<u64>) {
        self.trim
    }

    /// Pin the start or end marker at the playhead and return it.
    pub fn mark_trim(&mut self, start: bool, cx: &mut Context<Self>) -> u64 {
        let at = self.position_ms();
        if start {
            self.trim.0 = Some(at);
        } else {
            self.trim.1 = Some(at);
        }
        cx.notify();
        at
    }

    pub fn clear_trim(&mut self, cx: &mut Context<Self>) {
        self.trim = (None, None);
        cx.notify();
    }

    /// Receive the workspace-synced host-policy inputs and re-run the
    /// policy. Tab switches, pane visibility and zen collapses all arrive
    /// here; window activation arrives through the activation observer.
    pub fn set_host_inputs(
        &mut self,
        tab_active: bool,
        pane_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_active != tab_active || self.pane_visible != pane_visible {
            self.tab_active = tab_active;
            self.pane_visible = pane_visible;
            self.apply_policy(window, cx);
        }
    }

    /// Hide the native surface while a GPUI overlay is open: AppKit layers
    /// it above everything GPUI draws. Playback is left alone.
    pub fn set_obscured(&mut self, obscured: bool) {
        if self.obscured != obscured {
            self.obscured = obscured;
            self.host.set_hidden(obscured);
        }
    }

    /// Execute the omni-core host policy against the native host. Attach
    /// never resumes playback — resuming is a user action on the native
    /// controls — and Pause/Detach are idempotent.
    fn apply_policy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let action = video_host_policy::video_playback_policy(
            self.tab_active,
            self.pane_visible,
            window.is_window_active(),
        );
        match action {
            VideoPlaybackAction::Attach => self.attach_if_ready(window, cx),
            VideoPlaybackAction::Pause => self.host.pause(),
            VideoPlaybackAction::Detach => self.host.detach(),
        }
        cx.notify();
    }

    /// Attach the native surface when the probe has settled on an
    /// AV-playable container with no recorded playback failure. Anything
    /// else stays on the card surface — the honest fallback.
    fn attach_if_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let attachable = self.probed
            && self.playback_failed.is_none()
            && viewer::av_playable_video_container(self.container.as_deref());
        if !attachable {
            return;
        }
        // GPUI test windows panic on raw window access. Keep the real
        // AVPlayer transport, without a view, decoder or playback clock.
        #[cfg(all(test, target_os = "macos"))]
        if !self.host.is_attached() {
            self.host = NativeVideoHost::empty_player();
        }
        if self.host.is_attached() {
            return;
        }
        #[cfg(target_os = "macos")]
        let content = crate::ui::native_window_view(window);
        #[cfg(not(target_os = "macos"))]
        let (_, content) = (window, Some(()));
        let Some(content) = content else {
            self.playback_failed = Some("The native video surface is unavailable.".into());
            return;
        };
        match self.host.attach(&self.path, content) {
            Ok(()) => {
                self.host.set_hidden(self.obscured);
                #[cfg(target_os = "macos")]
                if let Some(run) = self.shell.workspace_run.clone() {
                    self.host.monitor_menu(window, cx, run);
                }
                self.schedule_failure_poll(cx)
            }
            Err(reason) => self.playback_failed = Some(reason),
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        // The native surface shows the file it was opened with; a reload
        // (path change or on-disk edit) always tears it down so playback can
        // never continue over changed content, then re-attaches from the
        // beginning once the fresh probe settles.
        self.host.detach();
        self.playback_failed = None;
        self.probed = false;
        // Markers belong to the content they were set on.
        self.trim = (None, None);
        self.streams.clear();
        self.probe_streams(generation, cx);
        let path = self.path.clone();
        // The probe is GPUI-free and bounded (`quick_metadata_rows` caps its
        // read at 512 KiB), so it runs on the background executor and the
        // completion only settles already-read values.
        let work = cx.background_executor().spawn(async move {
            let stamp = crate::file_watch::Stamp::read(&path);
            let head = std::fs::File::open(&path).ok().and_then(|mut file| {
                use std::io::Read;
                let mut buf = vec![0u8; 16];
                file.read_exact(&mut buf).ok()?;
                Some(buf)
            });
            let format = omni_core::viewer::detect_video_format_from_bytes(&path, head.as_deref());
            let rows = omni_core::pager::video::quick_metadata_rows(&path).unwrap_or_default();
            (stamp, format, rows)
        });

        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, format, rows) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                if stamp.exists {
                    this.file_size = stamp.len;
                }
                this.container = format.map(str::to_owned);
                this.rows = rows;
                this.probed = true;
                this.apply_policy(window, cx);
            });
        })
        .detach();
    }

    /// Ask FFprobe for the stream details on a background thread, separate
    /// from the header probe so opening never waits for a process.
    fn probe_streams(&mut self, generation: u64, cx: &mut Context<Self>) {
        let registry = crate::engines::current_registry(cx);
        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            registry.tool(omni_core::tools::ToolId::Ffprobe)?;
            omni_core::video_convert::probe::probe(registry, &path, &|| false).ok()
        });
        cx.spawn(async move |weak, cx| {
            let Some(info) = work.await else { return };
            let _ = weak.update(cx, |this, cx| {
                if this.shell.watch.fresh(generation) {
                    this.streams = info.rows();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// After attach, poll the player item's status briefly so a corrupt or
    /// truncated MP4 surfaces the playback-failure card instead of hanging
    /// or going blank. Ready items stop the poll; a detached host stops it
    /// too (manual playback behavior is otherwise exercised on macOS).
    fn schedule_failure_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            for _ in 0..12 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let settled = weak.update(cx, |this, cx| {
                    if !this.host.is_attached() {
                        return true;
                    }
                    if let Some(reason) = this.host.poll_failure() {
                        this.host.detach();
                        this.playback_failed = Some(reason);
                        cx.notify();
                        return true;
                    }
                    false
                });
                if matches!(settled, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// #407 dispatch seam, now live (#408): the verb set routes onto the
    /// native player. The native control set stays the primary transport —
    /// these verbs exist for key contexts, scopes and the dispatcher.
    pub fn apply_video_command(
        &mut self,
        cmd: crate::viewer_commands::VideoCommand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            VideoCommand::PlayPause => self.host.toggle_play(),
            VideoCommand::SeekBackward => self.host.seek_by_seconds(-10.0),
            VideoCommand::SeekForward => self.host.seek_by_seconds(10.0),
            VideoCommand::SeekTo(ms) => self.host.seek_to_millis(ms),
            // Handled by `Workspace::run_video_edit`.
            VideoCommand::SetTrimStart
            | VideoCommand::SetTrimEnd
            | VideoCommand::ClearTrim
            | VideoCommand::Trim
            | VideoCommand::ExtractAudio
            | VideoCommand::CaptureFrame
            | VideoCommand::ConvertToMp4
            | VideoCommand::ExportGif
            | VideoCommand::AddSubtitles
            | VideoCommand::Watermark => {}
        }
        cx.notify();
    }
}

impl TabCapabilities for gpui::Entity<VideoView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        match command {
            Command::Viewer(ViewerCommand::Video(VideoCommand::ClearTrim)) => {
                self.read(cx).trim_markers() != (None, None)
            }
            _ => true,
        }
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        match command {
            Command::Viewer(ViewerCommand::Video(VideoCommand::ClearTrim))
                if self.read(cx).trim_markers() == (None, None) =>
            {
                Some("No trim range set".into())
            }
            _ => None,
        }
    }

    fn activity(&self, cx: &gpui::App) -> Activity {
        // #408: the native player is the transport, so liveness is queried
        // from it directly (rate > 0), audio-viewer parity.
        if self.read(cx).is_playing() {
            Activity::Playing
        } else {
            Activity::Idle
        }
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        _: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        Some(crate::toolbar::ToolbarLive::new(
            &crate::toolbar::video::DECL,
        ))
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<VideoView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, _: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        None
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Video(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_video_command(command, window, cx));
        true
    }
}

impl Focusable for VideoView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl VideoView {
    /// The context menu: the rows the gate offers for this video.
    pub(crate) fn menu_entries(&self) -> Vec<ViewerMenuEntry> {
        let has_trim = self.trim != (None, None);
        menu_with(&self.path, &self.shell.facts, |cmd| {
            !matches!(
                cmd,
                Command::Viewer(ViewerCommand::Video(VideoCommand::ClearTrim))
            ) || has_trim
        })
    }
}

#[cfg(test)]
fn menu_for(path: &std::path::Path, facts: &crate::offer::SharedFacts) -> Vec<ViewerMenuEntry> {
    menu_with(path, facts, |_| true)
}

fn menu_with(
    path: &std::path::Path,
    facts: &crate::offer::SharedFacts,
    offers: impl Fn(&Command) -> bool,
) -> Vec<ViewerMenuEntry> {
    let mut rows = crate::offer::menu(
        path,
        omni_core::ViewerKind::Video,
        Default::default(),
        facts,
        |cmd| {
            matches!(
                cmd,
                Command::Viewer(ViewerCommand::Video(_))
                    | Command::Convert
                    | Command::Optimize
                    | Command::GenerateThumbnail
                    | Command::CreateContactSheet
            )
        },
        offers,
    )
    .build();
    // Local video files only offer Finder and Open With.
    rows.retain(|entry| !matches!(entry, ViewerMenuEntry::Row(row) if row.command == Command::OpenInDefaultBrowser));
    rows
}

impl Render for VideoView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut meta_lines = Vec::new();
        if let Some(container) = &self.container {
            let mut line = container.clone();
            if self.file_size > 0 {
                line.push_str(&format!(
                    " · {}",
                    omni_core::tab_footer::format_bytes(self.file_size)
                ));
            }
            meta_lines.push(line);
        }
        for (key, value) in &self.rows {
            meta_lines.push(format!("{key}: {value}"));
        }
        if !self.probed {
            meta_lines.clear();
        }

        let attachable = self.probed
            && self.playback_failed.is_none()
            && viewer::av_playable_video_container(self.container.as_deref());
        if attachable {
            // The native surface region: the AVPlayerView is layered over
            // this area by AppKit, so the shell only reserves a dark
            // backdrop and tracks the pane bounds through the paint probe.
            let weak = cx.weak_entity();
            let probe = canvas(
                move |bounds, window, cx| {
                    let bounds = crate::native_overlay::clear_of_pills(bounds, window, cx);
                    let _ = weak.update(cx, |this, _| this.host.place(bounds));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();
            let surface = self
                .shell
                .surface("video-viewer-surface", KEY_CTX_VIDEO)
                .child(div().size_full().bg(gpui::black()).relative().child(probe));
            return div().size_full().child(surface).into_any_element();
        }

        let reason = if let Some(failure) = &self.playback_failed {
            failure.clone()
        } else if !self.probed {
            "Inspecting the container…".into()
        } else {
            let container = self.container.as_deref().unwrap_or("This container");
            format!(
                "{container} containers can't be played by the native player. \
                 Use Open With… to hand the file to a player that can."
            )
        };
        // Containers AVKit cannot play offer the way to one it can.
        let convert = (self.probed
            && self.container.is_some()
            && !viewer::av_playable_video_container(self.container.as_deref()))
        .then(|| {
            let run = self.shell.workspace_run.clone();
            div()
                .debug_selector(|| "video-convert-to-mp4".into())
                .flex()
                .justify_center()
                .child(
                    crate::ui::labeled_button("video-convert-to-mp4", gpui_component::Size::Small)
                        .primary()
                        .label("Convert to MP4…")
                        // Not a view listener: the command reads this view.
                        .on_click(move |_, window, cx| {
                            if let Some(run) = &run {
                                let command = Command::Viewer(ViewerCommand::Video(
                                    VideoCommand::ConvertToMp4,
                                ));
                                run(command, window, cx);
                            }
                        }),
                )
                .into_any_element()
        });
        let surface = self
            .shell
            .surface("video-viewer-surface", KEY_CTX_VIDEO)
            .child(render_error_card(
                &crate::name(&self.path),
                &meta_lines,
                convert,
                None,
                &reason,
                |this, window, cx| this.reload(window, cx),
                &self.shell,
                cx,
            ));
        let run = self.shell.workspace_run.clone();
        let rows = self.menu_entries();
        div()
            .id("video-viewer-menu")
            .size_full()
            .child(surface.context_menu(move |menu: PopupMenu, w, _| {
                crate::viewer_shell::fill_popup_menu(menu, &rows, &run, w)
            }))
            .into_any_element()
    }
}

#[cfg(target_os = "macos")]
mod native {
    //! The native AVKit host: raw objc2 messaging into AVKit/AVFoundation,
    //! linked the way PDF OCR links Vision. GPUI-free — the GPUI shell calls
    //! into this module's plain-Rust API and this module talks to AppKit.

    use std::path::Path;

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_app_kit::{NSAccessibility as _, NSAccessibilityGroupRole, NSView, NSWindow};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    // The established framework-link precedent (PDF OCR links Vision):
    // link the two player frameworks plus CoreMedia for CMTime seeking.
    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "AVKit", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {}

    /// `CMTime`'s C struct layout (CoreMedia), for seek calls.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }
    unsafe impl Encode for CMTime {
        const ENCODING: Encoding = Encoding::Struct(
            "CMTime",
            &[
                Encoding::LongLong,
                Encoding::Int,
                Encoding::UInt,
                Encoding::LongLong,
            ],
        );
    }
    unsafe extern "C" {
        fn CMTimeMake(value: i64, timescale: i32) -> CMTime;
    }

    /// Adopt a `+0` autoreleased return (plain factory/getter selectors).
    ///
    /// SAFETY: the selector must return an autoreleased object (+0) or nil.
    unsafe fn retained_autoreleased(ptr: *mut AnyObject) -> Option<Retained<AnyObject>> {
        // SAFETY: caller guarantees a `+0` autoreleased return.
        unsafe { Retained::retain_autoreleased(ptr) }
    }

    /// Pure top-left-origin (GPUI window) to content-view frame conversion.
    /// Mirrors the shared menu-anchor bridge: works for flipped and
    /// unflipped content views and any non-zero content origin.
    fn frame_in_content(
        bounds: (f64, f64, f64, f64),
        content_origin_top_left: (f64, f64),
        content_size: (f64, f64),
        flipped: bool,
    ) -> (f64, f64, f64, f64) {
        let (x, y, w, h) = bounds;
        let fx = x - content_origin_top_left.0;
        let fy = if flipped {
            y - content_origin_top_left.1
        } else {
            content_size.1 - (y + h - content_origin_top_left.1)
        };
        (fx, fy, w, h)
    }

    /// One attached native player. Dropping it pauses playback and removes
    /// the surface — closing the tab stops playback completely.
    pub(super) struct NativeVideoHost {
        /// The `AVPlayerView` (an `NSView` subclass) once attached.
        view: Option<Retained<NSView>>,
        /// The `AVPlayer` handed to the view.
        player: Option<Retained<AnyObject>>,
        monitor: Option<Retained<AnyObject>>,
        /// Where this view was last put. It belongs to the view: a player
        /// attached again starts out of sight, whatever the tab showed before.
        placed: Option<gpui::Bounds<gpui::Pixels>>,
    }

    impl NativeVideoHost {
        pub(super) fn new() -> Self {
            Self {
                view: None,
                player: None,
                monitor: None,
                placed: None,
            }
        }

        #[cfg(test)]
        pub(super) fn empty_player() -> Self {
            // SAFETY: +new returns an owned AVPlayer.
            let player = unsafe { msg_send![class!(AVPlayer), new] };
            Self {
                view: None,
                player: Some(player),
                monitor: None,
                placed: None,
            }
        }

        pub(super) fn is_attached(&self) -> bool {
            self.player.is_some()
        }

        /// Build the player + view for the local file and add the view as a
        /// subview of the host content view. Fails honestly (never hangs):
        /// a nil player or view becomes the playback-failure card.
        pub(super) fn attach(&mut self, path: &Path, content: &NSView) -> Result<(), String> {
            self.detach();
            let ns_path = objc2_foundation::NSString::from_str(&path.to_string_lossy());
            let url = objc2_foundation::NSURL::fileURLWithPath(&ns_path);
            // SAFETY: plain factory selector, `+0` autoreleased return.
            let player_ptr: *mut AnyObject =
                unsafe { msg_send![class!(AVPlayer), playerWithURL: &*url] };
            let Some(player) = (unsafe { retained_autoreleased(player_ptr) }) else {
                return Err("Playback failed — the file may be corrupt, truncated or \
                            use an unsupported codec."
                    .into());
            };
            // init consumes the allocation. Keep a single owner when the
            // player view is retained by both the host and the menu monitor.
            // The view starts at the content's size, out of sight beside it,
            // until the first paint places it. Starting at zero size makes
            // AppKit grow the window: the resizing mask ties the player's
            // width to the content's, and the player has a minimum width.
            let size = content.bounds().size;
            let waiting = NSRect::new(NSPoint::new(size.width, 0.), size);
            let allocated: objc2::rc::Allocated<AnyObject> =
                unsafe { msg_send![class!(AVPlayerView), alloc] };
            let initialized: Option<Retained<AnyObject>> =
                unsafe { msg_send![allocated, initWithFrame: waiting] };
            let Some(initialized) = initialized else {
                return Err("The native video surface is unavailable.".into());
            };
            unsafe {
                let _: () = msg_send![&*initialized, setPlayer: &*player];
            }
            // SAFETY: AVPlayerView is an NSView subclass.
            let view = unsafe { Retained::cast_unchecked::<NSView>(initialized) };
            // Flex with the pane so intermediate resizes never float or
            // clip; the paint probe keeps the exact pane bounds synced.
            view.setAutoresizingMask(
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                    | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            // The view only holds its controls. As a named group it can also be
            // found by its picture.
            view.setAccessibilityElement(true);
            // SAFETY: the constant is a plain role name.
            view.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
            view.setAccessibilityLabel(Some(&objc2_foundation::NSString::from_str(&crate::name(
                path,
            ))));
            content.addSubview(&view);
            self.view = Some(view);
            self.player = Some(player);
            Ok(())
        }

        /// AVPlayerView sits above GPUI. Intercept only secondary clicks
        /// inside this attached player, leaving transport gestures to AVKit.
        pub(super) fn monitor_menu(
            &mut self,
            w: &mut gpui::Window,
            cx: &mut gpui::Context<super::VideoView>,
            run: std::sync::Arc<dyn Fn(crate::Command, &mut gpui::Window, &mut gpui::App)>,
        ) {
            use crate::native_menu::{MenuSelection, show_native_menu_at};
            use crate::viewer_shell::ViewerMenuEntry;
            use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType};
            use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem, PointerPoint};

            let Some(view) = self.view.clone() else {
                return;
            };
            let Some(window) = view.window() else { return };
            let number = window.windowNumber();
            let (tx, rx) = smol::channel::unbounded();
            let block = block2::RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
                // SAFETY: AppKit keeps the event alive throughout the callback.
                let e = unsafe { event.as_ref() };
                if e.windowNumber() != number
                    || view.isHiddenOrHasHiddenAncestor()
                    || (e.r#type() == NSEventType::LeftMouseDown
                        && !e.modifierFlags().contains(NSEventModifierFlags::Control))
                {
                    return event.as_ptr();
                }
                let point = e.locationInWindow();
                let local = view.convertPoint_fromView(point, None);
                if view.mouse_inRect(local, view.bounds()) && tx.try_send(point).is_ok() {
                    return std::ptr::null_mut();
                }
                event.as_ptr()
            });
            // SAFETY: the monitor is installed and removed on the AppKit thread.
            self.monitor = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::RightMouseDown | NSEventMask::LeftMouseDown,
                    &block,
                )
            };
            // Never hold a GPUI borrow across AppKit's nested tracking loop.
            cx.spawn_in(w, async move |this, cx| {
                while let Ok(point) = rx.recv().await {
                    let Ok(rows) = this.read_with(cx, |view, _| view.menu_entries()) else {
                        break;
                    };
                    let Ok(menu) = cx.update(|w, _| {
                        MenuDescriptor::new(
                            rows.into_iter()
                                .map(|entry| match entry {
                                    ViewerMenuEntry::Separator => MenuEntry::Separator,
                                    ViewerMenuEntry::Row(row) => MenuEntry::Item(MenuItem::pane(
                                        row.label,
                                        crate::commands::resolved_shortcut(row.command, w),
                                        row.command,
                                    )),
                                })
                                .collect(),
                        )
                    }) else {
                        break;
                    };
                    let origin = PointerPoint {
                        x: point.x,
                        y: window.frame().size.height - point.y,
                    };
                    if let Some(MenuSelection::Item(index)) =
                        show_native_menu_at(&menu, origin.into(), &window)
                        && let Some(item) = menu.items().nth(index)
                    {
                        let _ = cx.update(|w, cx| run(item.command, w, cx));
                    }
                }
            })
            .detach();
        }

        /// Tear the native surface down: pause the player (removing the
        /// view alone would let audio keep playing) and remove the view.
        pub(super) fn detach(&mut self) {
            self.placed = None;
            if let Some(token) = self.monitor.take() {
                // SAFETY: this is the matching local monitor token, removed once.
                unsafe { objc2_app_kit::NSEvent::removeMonitor(&token) };
            }
            if let Some(player) = self.player.take() {
                unsafe {
                    let _: () = msg_send![&*player, pause];
                }
            }
            if let Some(view) = self.view.take() {
                view.removeFromSuperview();
            }
        }

        pub(super) fn pause(&self) {
            if let Some(player) = &self.player {
                unsafe {
                    let _: () = msg_send![&**player, pause];
                }
            }
        }

        pub(super) fn set_hidden(&self, hidden: bool) {
            if let Some(view) = &self.view {
                view.setHidden(hidden);
            }
        }

        pub(super) fn is_playing(&self) -> bool {
            let Some(player) = &self.player else {
                return false;
            };
            let rate: f32 = unsafe { msg_send![&**player, rate] };
            rate > 0.0
        }

        pub(super) fn position_ms(&self) -> u64 {
            let Some(player) = &self.player else {
                return 0;
            };
            let now: CMTime = unsafe { msg_send![&**player, currentTime] };
            if now.timescale <= 0 {
                return 0;
            }
            (now.value as f64 * 1000.0 / f64::from(now.timescale)).max(0.0) as u64
        }

        pub(super) fn toggle_play(&self) {
            if let Some(player) = &self.player {
                unsafe {
                    if self.is_playing() {
                        let _: () = msg_send![&**player, pause];
                    } else {
                        let _: () = msg_send![&**player, play];
                    }
                }
            }
        }

        pub(super) fn seek_by_seconds(&self, seconds: f64) {
            let Some(player) = &self.player else {
                return;
            };
            let current: CMTime = unsafe { msg_send![&**player, currentTime] };
            let now = current.value as f64 / f64::from(current.timescale.max(1));
            self.seek_to_seconds(player, (now + seconds).max(0.0));
        }

        pub(super) fn seek_to_millis(&self, millis: u64) {
            let Some(player) = &self.player else {
                return;
            };
            self.seek_to_seconds(player, millis as f64 / 1000.0);
        }

        fn seek_to_seconds(&self, player: &AnyObject, seconds: f64) {
            unsafe {
                let time = CMTimeMake((seconds * 1000.0) as i64, 1000);
                let _: () = msg_send![player, seekToTime: time];
            }
        }

        /// `Some(reason)` when AVFoundation reports the current item failed
        /// (corrupt/truncated file or undecodable track), `None` otherwise.
        pub(super) fn poll_failure(&self) -> Option<String> {
            let player = self.player.as_ref()?;
            // SAFETY: plain getter, `+0` autoreleased return.
            let item_ptr: *mut AnyObject = unsafe { msg_send![&**player, currentItem] };
            let Some(item) = (unsafe { retained_autoreleased(item_ptr) }) else {
                return None;
            };
            // AVPlayerItemStatus: 0 = unknown, 1 = readyToPlay, 2 = failed.
            let status: isize = unsafe { msg_send![&*item, status] };
            if status == 2 {
                Some(
                    "Playback failed — the file may be corrupt, truncated or \
                      use an unsupported codec."
                        .into(),
                )
            } else {
                None
            }
        }

        /// Put the native view over `bounds` of the window, tracking pane
        /// resize and split. Does nothing while it is already there.
        pub(super) fn place(&mut self, bounds: gpui::Bounds<gpui::Pixels>) {
            if self.player.is_none() || self.placed == Some(bounds) {
                return;
            }
            self.placed = Some(bounds);
            let Some(view) = &self.view else {
                return;
            };
            let Some(window) = view.window() else {
                return;
            };
            set_frame_in_window(
                view,
                &window,
                (
                    bounds.origin.x.to_f64(),
                    bounds.origin.y.to_f64(),
                    bounds.size.width.to_f64(),
                    bounds.size.height.to_f64(),
                ),
            );
        }

        #[cfg(test)]
        pub(super) fn placed(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
            self.placed
        }
    }

    fn set_frame_in_window(view: &NSView, window: &NSWindow, bounds: (f64, f64, f64, f64)) {
        let Some(content) = window.contentView() else {
            return;
        };
        // Content view rect in AppKit window-base coords, converted to
        // top-left-origin window coordinates (the established menu-anchor
        // bridge), then the pure GPUI-to-content conversion on top.
        let base = content.convertRect_toView(content.bounds(), None);
        let frame = window.frame();
        let origin_top_left = (
            base.origin.x,
            frame.size.height - (base.origin.y + base.size.height),
        );
        let flipped = content.isFlipped();
        let (fx, fy, fw, fh) = frame_in_content(
            bounds,
            origin_top_left,
            (base.size.width, base.size.height),
            flipped,
        );
        view.setFrame(NSRect::new(NSPoint::new(fx, fy), NSSize::new(fw, fh)));
    }

    impl Drop for NativeVideoHost {
        fn drop(&mut self) {
            self.detach();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Every verb the palette dispatches must be a selector AVPlayer
        /// answers: an unknown one raises and aborts the app.
        #[test]
        fn transport_verbs_reach_a_real_player() {
            let url = objc2_foundation::NSURL::fileURLWithPath(
                &objc2_foundation::NSString::from_str("/nonexistent/clip.mp4"),
            );
            // SAFETY: plain factory selector, `+0` autoreleased return.
            let player = unsafe {
                let ptr: *mut AnyObject = msg_send![class!(AVPlayer), playerWithURL: &*url];
                retained_autoreleased(ptr)
            };
            assert!(player.is_some());
            let host = NativeVideoHost {
                player,
                view: None,
                monitor: None,
                placed: None,
            };
            host.toggle_play();
            host.seek_by_seconds(10.0);
            host.seek_by_seconds(-10.0);
            host.seek_to_millis(1_000);
            host.pause();
        }

        #[test]
        fn frame_conversion_tracks_flippedness_and_content_origin() {
            // GPUI window coords (100, 200, 320x180) in a flipped content
            // view at origin (0, 0): unchanged.
            assert_eq!(
                frame_in_content((100., 200., 320., 180.), (0., 0.), (800., 600.), true),
                (100., 200., 320., 180.)
            );
            // Unflipped content view: flip around the content height.
            assert_eq!(
                frame_in_content((100., 200., 320., 180.), (0., 0.), (800., 600.), false),
                (100., 220., 320., 180.)
            );
            // Non-zero content origin (menu bar / title-bar insets): both
            // axes subtract the content's top-left origin.
            assert_eq!(
                frame_in_content((100., 200., 320., 180.), (10., 28.), (800., 600.), true),
                (90., 172., 320., 180.)
            );
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    //! Non-macOS stub: the video tab stays on the honest card surface (the
    //! native AVKit host is a macOS capability; other platforms keep the
    //! unsupported-container / inspecting card from the same shell logic).

    use std::path::Path;

    pub(super) struct NativeVideoHost;

    impl NativeVideoHost {
        pub(super) fn new() -> Self {
            Self
        }
        pub(super) fn is_attached(&self) -> bool {
            false
        }
        pub(super) fn attach(&mut self, _path: &Path, _content: ()) -> Result<(), String> {
            Err("Native playback is only available on macOS.".into())
        }
        pub(super) fn detach(&mut self) {}
        pub(super) fn pause(&self) {}
        pub(super) fn set_hidden(&self, _: bool) {}
        pub(super) fn is_playing(&self) -> bool {
            false
        }
        pub(super) fn position_ms(&self) -> u64 {
            0
        }
        pub(super) fn toggle_play(&self) {}
        pub(super) fn seek_by_seconds(&self, _: f64) {}
        pub(super) fn seek_to_millis(&self, _: u64) {}
        pub(super) fn poll_failure(&self) -> Option<String> {
            None
        }
        pub(super) fn place(&mut self, _: gpui::Bounds<gpui::Pixels>) {}
    }
}
