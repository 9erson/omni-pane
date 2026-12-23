use std::path::PathBuf;
use std::sync::Arc;

use gpui::{App, Context, FocusHandle, Focusable, IntoElement, Render, Window, div, prelude::*};
use omni_core::{MediaState, Resource};

use crate::command_registry::KEY_CTX_VIDEO;
use crate::file_watch::{self, FileWatch};
use crate::viewer_shell::{ViewerShell, render_error_card};

/// Interim Video container tab (#407): routing slice only. The surface is
/// an honest placeholder on the shared viewer-card scaffolding — it states
/// plainly that playback is not wired up yet (never "unsupported
/// container") while keeping the bounded container metadata lines that the
/// native AVKit host ticket turns into the real player / error surface.
/// Nothing persists: `MediaState::Video {}` carries no playback state, so
/// closing and reopening starts clean and session restore brings the tab
/// back without position, speed or play state.
pub struct VideoView {
    path: PathBuf,
    shell: ViewerShell,
    /// Detected container label (`MP4`, `MOV`, `M4V`, `MKV`, `WebM`).
    container: Option<String>,
    /// Bounded quick container metadata rows (Inspector parity).
    rows: Vec<(String, String)>,
    file_size: u64,
    probed: bool,
}

impl VideoView {
    pub fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell = ViewerShell::new(&path, on_command, cx);
        let mut this = Self {
            path,
            shell,
            container: None,
            rows: Vec::new(),
            file_size: 0,
            probed: false,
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
        rows
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        self.probed = false;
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
            let _ = weak.update_in(cx, |this, _window, cx| {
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
                cx.notify();
            });
        })
        .detach();
    }

    /// #407 dispatch stub: the verb set exists so key contexts, scopes and
    /// the dispatcher have the route ready, but native playback is the
    /// host ticket's work. Every verb is an explicit no-op.
    pub fn apply_video_command(
        &mut self,
        _cmd: crate::viewer_commands::VideoCommand,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

impl Focusable for VideoView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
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
        let surface = self
            .shell
            .surface("video-viewer-surface", KEY_CTX_VIDEO)
            .child(render_error_card(
                &crate::name(&self.path),
                &meta_lines,
                None,
                None,
                "Playback is not wired up yet.",
                |this, window, cx| this.reload(window, cx),
                &self.shell,
                cx,
            ));
        div().size_full().child(surface).into_element()
    }
}
