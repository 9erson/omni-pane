//! GPUI owns clipping, focus and overlay order. No native child covers workspace popovers.
use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture},
    viewer_commands::{Model3dCommand, ViewerCommand},
    viewer_shell::{ViewerMenuBuilder, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, MouseButton, MouseDownEvent, MouseMoveEvent,
    Render, RenderImage, ScrollDelta, ScrollWheelEvent, Subscription, Task, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt,
};
use omni_core::{
    MediaState, Resource, ViewerKind,
    model3d::{self, Camera, CameraPreset, Mesh, Metadata, Renderer},
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Host macOS major version (0 elsewhere), cached once per process. The
/// #457 Vision Pro gate keys on this; a one-shot read-only `sw_vers` call.
pub(crate) fn macos_major_version() -> u32 {
    use std::sync::OnceLock;
    static MAJOR: OnceLock<u32> = OnceLock::new();
    *MAJOR.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("/usr/bin/sw_vers")
                .arg("-productVersion")
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .and_then(|v| v.split('.').next().and_then(|m| m.parse().ok()))
                .unwrap_or(0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    })
}

/// #457: the local handoff seam. macOS exposes no public API to invoke the
/// Vision Pro spatial handoff directly — the system one lives inside
/// Preview.app's window for spatial types. Opening the asset with the
/// system default handler (`/usr/bin/open`, fire-and-forget) surfaces that
/// handoff locally; nothing here touches the network.
pub(crate) fn vision_handoff_open(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(path)
            .spawn()
            .is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// The toast text that reports the #457 handoff honestly: what opened and
/// where the system's Vision Pro button lives.
pub(crate) fn vision_handoff_message(opened: bool) -> &'static str {
    if opened {
        "Opened in Preview · use its Preview on Apple Vision Pro button to hand off"
    } else {
        "Could not open the asset with the system spatial preview"
    }
}

pub(super) struct ModelView {
    shell: ViewerShell,
    state: MediaState,
    metadata: Metadata,
    mesh: Option<Arc<Mesh>>,
    frame: Option<Arc<RenderImage>>,
    /// The pixels behind the latest frame, kept so Export Snapshot can
    /// write the exact framing the user sees without re-rendering.
    snapshot_rgba: Option<Arc<image::RgbaImage>>,
    camera: Camera,
    drag: Option<gpui::Point<gpui::Pixels>>,
    side: f32,
    notice: Option<&'static str>,
    rendering: bool,
    pending: bool,
    // #457 source split: bounded text view beside the live render.
    source_split: bool,
    source_editor: Option<Entity<InputState>>,
    source_editor_sub: Option<Subscription>,
    /// The disk source the split opened with (Reset's baseline).
    source_text: Option<String>,
    source_saved_draft: Option<String>,
    source_status: Option<String>,
    source_notice: Option<String>,
    source_diag_task: Option<Task<()>>,
}

impl ModelView {
    pub(super) fn new(
        path: PathBuf,
        state: MediaState,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let MediaState::Model3d { camera, .. } = state else {
            unreachable!()
        };
        cx.on_release(|this, cx| {
            if let Some(image) = this.frame.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut this = Self {
            camera: Camera::new(camera),
            mesh: None,
            frame: None,
            snapshot_rgba: None,
            drag: None,
            side: 640.,
            notice: None,
            rendering: false,
            pending: false,
            source_split: false,
            source_editor: None,
            source_editor_sub: None,
            source_text: None,
            source_saved_draft: None,
            source_status: None,
            source_notice: None,
            source_diag_task: None,
            shell: ViewerShell::new(&path, run, cx),
            state,
            metadata: Metadata::default(),
        };
        this.reload(window, cx);
        file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            Self::reload,
        );
        this
    }

    fn apply(&mut self, command: Model3dCommand, w: &mut Window, cx: &mut Context<Self>) {
        // #457 shell-level verbs: snapshot export and the Vision Pro handoff
        // run in Workspace::run against the whole view; the source split
        // never touches the camera, so neither requests a frame.
        if command == Model3dCommand::ToggleSourceSplit {
            self.toggle_source_split(w, cx);
            return;
        }
        if matches!(
            command,
            Model3dCommand::ExportSnapshotPng | Model3dCommand::PreviewOnVisionPro
        ) {
            return;
        }
        let MediaState::Model3d {
            camera,
            renderer,
            double_sided,
        } = &mut self.state
        else {
            return;
        };
        match command {
            Model3dCommand::View(preset) => {
                *camera = preset;
                self.camera.reset(preset);
            }
            Model3dCommand::ToggleDoubleSided => *double_sided = !*double_sided,
            Model3dCommand::Shaded => *renderer = Renderer::Automatic,
            Model3dCommand::Wireframe => *renderer = Renderer::Wireframe,
            Model3dCommand::ZoomBy(factor) => self.camera.zoom(factor as f32),
            // #457 verbs are handled before the camera destructure above;
            // they never request a frame.
            Model3dCommand::ToggleSourceSplit
            | Model3dCommand::ExportSnapshotPng
            | Model3dCommand::PreviewOnVisionPro => return,
        }
        self.request_frame(w, cx);
    }

    // One worker per viewport. A gesture updates the desired camera while the
    // current frame completes. Always present progress, then catch up once.
    fn request_frame(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(mesh) = self.mesh.clone() else {
            return;
        };
        if self.rendering {
            self.pending = true;
            return;
        }
        let MediaState::Model3d {
            renderer,
            double_sided,
            ..
        } = self.state
        else {
            return;
        };
        self.rendering = true;
        let camera = self.camera;
        let generation = self.shell.watch.generation();
        let task = cx.background_executor().spawn(async move {
            const SIDE: usize = 640;
            let rgba = mesh.render(camera, double_sided, renderer == Renderer::Wireframe, SIDE)?;
            let pixels = image::RgbaImage::from_raw(SIDE as u32, SIDE as u32, rgba)
                .ok_or("Invalid frame size.")?;
            Ok::<_, &'static str>((crate::viewer::rgba_to_render_image(pixels.clone()), pixels))
        });
        cx.spawn_in(w, async move |weak, cx| {
            let result = task.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                this.rendering = false;
                if this.shell.watch.fresh(generation) {
                    if let Some(old) = this.frame.take() {
                        cx.drop_image(old, Some(w));
                    }
                    match result {
                        Ok((image, pixels)) => {
                            this.frame = Some(image);
                            this.snapshot_rgba = Some(Arc::new(pixels));
                            this.notice = None;
                        }
                        Err(message) => this.notice = Some(message),
                    }
                    cx.notify();
                }
                if std::mem::take(&mut this.pending) {
                    this.request_frame(w, cx);
                }
            });
        })
        .detach();
    }

    fn viewport(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let MediaState::Model3d {
            renderer,
            double_sided,
            ..
        } = self.state
        else {
            unreachable!()
        };
        let mode = if renderer == Renderer::Wireframe {
            "Wireframe"
        } else {
            "Shaded"
        };
        let sides = if double_sided {
            "Double-sided"
        } else {
            "Single-sided"
        };
        let status = format!(
            "{mode} · {sides} · Drag to orbit · Shift-drag to pan · Scroll to zoom · 0 to reset"
        );
        let canvas = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| {
                    w.focus(&this.shell.focus);
                    if e.click_count == 2 {
                        this.apply(Model3dCommand::View(CameraPreset::Default), w, cx);
                    }
                    this.drag = Some(e.position);
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, w, cx| {
                if !e.dragging() {
                    this.drag = None;
                    return;
                }
                let Some(last) = this.drag.replace(e.position) else {
                    return;
                };
                let dx = f32::from(e.position.x - last.x);
                let dy = f32::from(e.position.y - last.y);
                if e.modifiers.shift {
                    this.camera.pan(dx / this.side, dy / this.side)
                } else {
                    this.camera.orbit(dx * 0.009, dy * 0.009)
                }
                this.request_frame(w, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, w, cx| {
                let dy = match e.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y),
                    ScrollDelta::Lines(p) => p.y * 24.,
                };
                this.apply(
                    Model3dCommand::ZoomBy((dy as f64 * 0.006).clamp(-1., 1.).exp()),
                    w,
                    cx,
                );
                cx.stop_propagation();
            }))
            .relative()
            .child(
                gpui::canvas(
                    {
                        let weak = cx.weak_entity();
                        move |bounds, _, cx| {
                            let _ = weak.update(cx, |this, _| {
                                this.side =
                                    f32::from(bounds.size.width.min(bounds.size.height)).max(1.)
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(match &self.frame {
                Some(image) => gpui::img(image.clone())
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element(),
                None => div()
                    .child(self.notice.unwrap_or("Rendering geometry…"))
                    .into_any_element(),
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(canvas)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(status),
            )
            .into_any_element()
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        self.mesh = None;
        self.notice = None;
        self.pending = false;
        self.drag = None;
        self.source_diag_task = None;
        // An open split keeps its editor across reloads (the #379 SVG
        // pattern): the draft lives nowhere else, and closing the split is
        // the explicit way to drop it.
        if !self.source_split {
            self.source_editor = None;
            self.source_editor_sub = None;
            self.source_text = None;
            self.source_status = None;
            self.source_notice = None;
        }
        if let Some(image) = self.frame.take() {
            cx.drop_image(image, Some(window));
        }
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        self.shell.load = Default::default();
        self.metadata = Metadata {
            format: model3d::detect(&path, None).unwrap_or("3D"),
            ..Default::default()
        };
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&path);
            let mut bytes = Vec::new();
            let limit = if stamp.len <= model3d::MESH_LIMIT {
                model3d::MESH_LIMIT
            } else {
                model3d::READ_LIMIT
            };
            let result = std::fs::File::open(&path)
                .and_then(|file| file.take(limit).read_to_end(&mut bytes))
                .map_err(|e| e.to_string())
                .and_then(|_| model3d::inspect(&path, &bytes, stamp.len))
                .map(|metadata| {
                    let mesh = if stamp.len > model3d::MESH_LIMIT {
                        Err("Viewport limit is 16 MiB.")
                    } else {
                        Mesh::load(metadata.format, &bytes)
                    };
                    (metadata, mesh)
                });
            (stamp, result)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, result) = work.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.file_size = stamp.len;
                this.shell.load.probed = true;
                match result {
                    Ok((metadata, mesh)) => {
                        match mesh {
                            Ok(mesh) => {
                                this.mesh = Some(Arc::new(mesh));
                                this.request_frame(w, cx);
                            }
                            Err(reason) => this.notice = Some(reason),
                        }
                        this.metadata = metadata;
                    }
                    Err(reason) => this.shell.load.error = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- #457 source split -------------------------------------------------

    /// Open or close the bounded text source view beside the live render.
    /// Gating happens twice: `command_applies` admits the row only for
    /// UTF-8 text formats (extension plus STL/PLY magic probe), and this
    /// toggle re-checks the loaded file (size cap, real encoding) so a
    /// binary or oversized asset refuses with a footer notice instead of a
    /// blank editor. The original file is never touched: Save Copy writes a
    /// sibling, Reset restores the disk source.
    fn toggle_source_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_split {
            self.close_source_split(window, cx);
            return;
        }
        // While loading, format and size still describe the previous read.
        if !self.shell.load.probed {
            return;
        }
        let path = self.shell.watch.path().to_owned();
        let format = self.metadata.format;
        let size = self.shell.load.file_size;
        let admitted = model3d::source_split_format(format).then_some(format);
        if let Some(reason) = model3d::source_split_reason(size, admitted) {
            self.block_source_split(&reason, cx);
            return;
        }
        match std::fs::metadata(&path) {
            Ok(m) if m.len() > model3d::SOURCE_SPLIT_MAX_BYTES => {
                let reason = model3d::source_split_reason(m.len(), admitted)
                    .unwrap_or_else(|| "Source view unavailable".into());
                self.block_source_split(&reason, cx);
                return;
            }
            Ok(_) => {}
            Err(err) => {
                self.block_source_split(
                    &format!(
                        "Source view unavailable: {}",
                        crate::file_watch::short_error(&err.to_string(), "file cannot be read")
                    ),
                    cx,
                );
                return;
            }
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => {
                self.block_source_split(
                    "Source view unavailable: file is not valid UTF-8 text",
                    cx,
                );
                return;
            }
        };
        if self.source_editor.is_none() {
            let text_for_editor = text.clone();
            // A code editor (with highlighting) only where the format is
            // actually one of the editor's grammars; OBJ/USDA/STL/PLY stay
            // plain multi-line text.
            let language = match format {
                "glTF" => Some("json"),
                "MaterialX" => Some("xml"),
                _ => None,
            };
            let editor = cx.new(|cx| {
                let mut state = InputState::new(window, cx).multi_line(true);
                if let Some(language) = language {
                    state = state
                        .code_editor(language)
                        .line_number(true)
                        .soft_wrap(false);
                } else {
                    state = state.soft_wrap(false);
                }
                state.set_value(text_for_editor, window, cx);
                state
            });
            let sub = cx.subscribe_in(&editor, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let draft = input.read(cx).value().to_string();
                    this.schedule_source_diagnostics(draft, window, cx);
                }
            });
            self.source_editor = Some(editor);
            self.source_editor_sub = Some(sub);
        }
        self.source_text = Some(text.clone());
        self.source_split = true;
        self.source_status = None;
        self.source_notice = None;
        self.schedule_source_diagnostics(text, window, cx);
        cx.notify();
    }

    fn close_source_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.source_split = false;
        self.source_diag_task = None;
        self.source_status = None;
        self.source_notice = None;
        window.focus(&self.shell.focus);
        cx.notify();
    }

    /// Refuse to open the source split: keep the viewer closed, surface the
    /// reason in both the split status slot and the tab footer notice, and
    /// leave the original file untouched.
    fn block_source_split(&mut self, notice: &str, cx: &mut Context<Self>) {
        self.source_status = Some(notice.to_string());
        self.source_notice = Some(notice.to_string());
        cx.notify();
    }

    /// Bounded decode diagnostics for the current draft, debounced 150 ms
    /// onto an executor timer so tests drive it deterministically. The
    /// draft re-runs the same `model3d::inspect` the tab load used, so the
    /// footer reports what a copy of this draft would hold.
    fn schedule_source_diagnostics(
        &mut self,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.shell.watch.path().to_owned();
        let generation = self.shell.watch.generation();
        self.source_diag_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let diagnostic = cx
                .background_executor()
                .spawn(async move {
                    match model3d::inspect(&path, draft.as_bytes(), draft.len() as u64) {
                        Ok(metadata) => format!("Draft parses · {}", metadata.summary()),
                        Err(reason) => format!("Draft rejected · {reason}"),
                    }
                })
                .await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) || !this.source_split {
                    return;
                }
                this.source_status = Some(diagnostic.clone());
                this.source_notice = Some(diagnostic);
                cx.notify();
            });
        }));
    }

    /// Restore the editor to the disk source; never rewrites the file.
    fn reset_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self
            .source_text
            .clone()
            .or_else(|| std::fs::read_to_string(self.shell.watch.path()).ok())
            .unwrap_or_default();
        if let Some(editor) = &self.source_editor {
            let text = initial.clone();
            editor.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        self.source_status = Some("Reset to disk source".into());
        self.schedule_source_diagnostics(initial, window, cx);
        cx.notify();
    }

    /// Write the draft to a never-overwrite `{stem}-edited.{ext}` sibling.
    fn save_source_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.source_editor else {
            return;
        };
        let draft = editor.read(cx).value().to_string();
        let source = self.shell.watch.path().to_owned();
        let saved = draft.clone();
        let work = cx.background_executor().spawn(async move {
            omni_core::media_transforms::write_text_copy_exclusive(&source, &draft)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                if result.is_ok() {
                    this.source_saved_draft = Some(saved);
                }
                this.source_status = Some(match &result {
                    Ok(out) => format!("Saved copy: {}", crate::name(out)),
                    Err(err) => format!("Save copy failed: {err}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn source_split_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let rejected = self
            .source_status
            .as_deref()
            .is_some_and(|s| s.starts_with("Draft rejected"));
        let status_text = self.source_status.clone().unwrap_or_else(|| {
            "3D Source (source unchanged · render shows the loaded mesh)".into()
        });
        let header = div()
            .h(px(28.))
            .px_2()
            .border_b_1()
            .border_color(border)
            .bg(theme.muted)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(if rejected { theme.warning } else { muted_fg })
                    .child(status_text),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("model3d-save-copy")
                            .xsmall()
                            .label("Save Copy")
                            .on_click({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.save_source_copy(w, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("model3d-reset")
                            .xsmall()
                            .label("Reset")
                            .on_click({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.reset_source(w, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("model3d-close-split")
                            .xsmall()
                            .label("Close")
                            .on_click({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.close_source_split(w, cx);
                                    });
                                }
                            }),
                    ),
            );
        let Some(editor) = &self.source_editor else {
            return self.viewport(cx);
        };
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(header)
                    .child(
                        div().flex_1().min_h_0().child(
                            Input::new(editor)
                                .h_full()
                                .appearance(false)
                                .bordered(false),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_l_1()
                    .border_color(border)
                    .child(self.viewport(cx)),
            )
            .into_any_element()
    }

    // --- #457 accessors for the shell-level verbs --------------------------

    /// The pixels of the frame currently on screen, for Export Snapshot.
    pub(super) fn snapshot_frame(&self) -> Option<Arc<image::RgbaImage>> {
        self.snapshot_rgba.clone()
    }

    pub(super) fn watch_path(&self) -> &Path {
        self.shell.watch.path()
    }

    #[cfg(test)]
    pub(super) fn source_split_open(&self) -> bool {
        self.source_split
    }

    #[cfg(test)]
    pub(super) fn source_split_status(&self) -> Option<&str> {
        self.source_status.as_deref()
    }

    #[cfg(test)]
    fn set_source_draft_for_test(
        &mut self,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.source_editor.clone().expect("split open");
        let draft = draft.to_owned();
        editor.update(cx, |state, cx| state.set_value(draft, window, cx));
    }
}

impl Focusable for ModelView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for ModelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = crate::name(self.shell.watch.path());
        let format = self.metadata.format;
        let theme = cx.theme();
        let surface = self
            .shell
            .surface("model3d-surface", crate::command_registry::KEY_CTX_MODEL3D)
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden();
        // A platform limitation affects the surface only. The Inspector
        // and footer can still show the local metadata on every platform.
        let unsupported = self.shell.load.probed && !cfg!(target_os = "macos");
        let error = self
            .shell
            .load
            .error
            .as_deref()
            .or(unsupported.then_some("3D viewing requires macOS."));
        let content = if let Some(error) = error {
            render_error_card(
                &title,
                &[format.into()],
                None,
                None,
                error,
                Self::reload,
                &self.shell,
                cx,
            )
        } else if self.source_split && self.source_editor.is_some() {
            self.source_split_view(cx)
        } else if self.mesh.is_some() {
            self.viewport(cx)
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .max_w(px(440.))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_4()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .truncate()
                                .child(title),
                        )
                        .child(format!("{} · {}", format, self.metadata.summary()))
                        .child(div().text_color(theme.muted_foreground).child(
                            if self.shell.load.probed {
                                self.notice.unwrap_or("Metadata only.")
                            } else {
                                "Inspecting 3D asset…"
                            },
                        )),
                )
                .into_any_element()
        };
        let rows = ViewerMenuBuilder::registry(
            |cmd| matches!(cmd, Command::Viewer(v) if v.kind() == ViewerKind::Model3d),
        )
        .build();
        let run = self.shell.workspace_run.clone();
        surface
            .child(content)
            .context_menu(move |menu, w, _| fill_popup_menu(menu, &rows, &run, w))
    }
}

impl ViewerVerbs for Entity<ModelView> {
    fn zoom_command(&self, gesture: ZoomGesture) -> Option<ViewerCommand> {
        Some(ViewerCommand::Model3d(match gesture {
            ZoomGesture::Magnify(factor) => Model3dCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => Model3dCommand::View(CameraPreset::Default),
        }))
    }
    fn dispatch(&self, command: ViewerCommand, w: &mut Window, cx: &mut App) -> bool {
        let ViewerCommand::Model3d(command) = command else {
            return false;
        };
        self.update(cx, |this, cx| this.apply(command, w, cx));
        true
    }
}

impl TabCapabilities for Entity<ModelView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }
    fn activity(&self, _: &App) -> Activity {
        Activity::Idle
    }
    fn is_oversized(&self) -> bool {
        false
    }
    fn summary(&self, _: Option<&Path>, cx: &App) -> TabSummary {
        let view = self.read(cx);
        TabSummary::Model3d {
            metadata: view.metadata.clone(),
            file_size: view
                .shell
                .watch
                .observed()
                .filter(|s| s.exists)
                .map(|s| s.len),
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let mut rows = view.metadata.rows();
        if view.mesh.is_some() {
            rows.push((
                "Viewport".into(),
                "Local geometry only · no materials or scene transforms".into(),
            ));
        }
        if let Some(stamp) = view.shell.watch.observed().filter(|s| s.exists) {
            rows.push(("Size".into(), format!("{} bytes", stamp.len)));
        }
        rows
    }
    fn footer_detail(&self, _: &TabSummary, _: &mut TabFooterInfo, cx: &App) -> Option<String> {
        let view = self.read(cx);
        // #457: blocked-split and draft diagnostics stay visible in the
        // footer, under the load error.
        view.shell
            .load
            .error
            .clone()
            .or_else(|| view.source_notice.clone())
    }
    fn live_resource(&self, cx: &App) -> Option<Resource> {
        let view = self.read(cx);
        Some(Resource::Media {
            path: view.shell.watch.path().to_owned(),
            state: view.state.clone(),
        })
    }
    fn live_title(&self, _: &App) -> Option<String> {
        None
    }
    fn set_path(&self, path: PathBuf, window: &mut Window, cx: &mut App) {
        self.update(cx, |view, cx| {
            if path != view.shell.watch.path() {
                view.shell.watch.set_path(path);
                view.reload(window, cx);
            }
        });
    }
    fn toolbar_state(
        &self,
        _: &App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.focus_handle(cx))
    }
    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command_registry::{CONTEXT_BINDINGS, KEY_CTX_MODEL3D, PALETTE_COMMANDS},
        viewer_shell::ViewerMenuEntry,
    };

    #[test]
    fn model3d_presets_and_render_controls_share_palette_menu_and_bindings() {
        let model =
            |cmd: &Command| matches!(cmd, Command::Viewer(v) if v.kind()==ViewerKind::Model3d);
        let palette = PALETTE_COMMANDS
            .iter()
            .filter(|s| model(&s.command))
            .collect::<Vec<_>>();
        let rows = ViewerMenuBuilder::registry(model).build();
        assert_eq!(palette.len(), 13);
        for (i, spec) in palette.iter().enumerate() {
            assert!(
                matches!(&rows[i],ViewerMenuEntry::Row(row) if row.command==spec.command && row.label==spec.label)
            );
        }
        // The #457 verbs are palette-only (no default keybindings, like the
        // PDF export rows); every camera/render verb stays shortcut-bound.
        for (_, command, context) in CONTEXT_BINDINGS {
            if *context == KEY_CTX_MODEL3D {
                assert!(
                    palette.iter().any(|spec| spec.command == *command),
                    "bound 3D command must be a palette row"
                );
            }
        }
        for spec in palette {
            let bound = CONTEXT_BINDINGS
                .iter()
                .any(|(_, cmd, ctx)| *cmd == spec.command && *ctx == KEY_CTX_MODEL3D);
            match &spec.command {
                Command::Viewer(ViewerCommand::Model3d(
                    Model3dCommand::ToggleSourceSplit
                    | Model3dCommand::ExportSnapshotPng
                    | Model3dCommand::PreviewOnVisionPro,
                )) => assert!(!bound, "#457 verbs are palette-only: {}", spec.label),
                _ => assert!(bound, "camera/render verb needs a binding: {}", spec.label),
            }
        }
    }

    #[test]
    fn source_split_and_handoff_rows_gate_per_file_and_host() {
        use crate::command_registry::command_applies;
        use omni_core::Tab;
        let dir = std::env::temp_dir().join(format!("omni-m3d-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let obj = dir.join("cube.obj");
        std::fs::write(&obj, b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let glb = dir.join("scene.glb");
        std::fs::write(&glb, b"glTF\x02\0\0\0").unwrap();
        let tab = |path: &std::path::Path| Tab {
            resource: Resource::Media {
                path: path.to_owned(),
                state: MediaState::for_kind(ViewerKind::Model3d),
            },
            pinned: false,
            preview: false,
        };
        let applies = |tab: &Tab, command: &Command| {
            command_applies(Some(tab), None, None, None, false, &[], command)
        };
        assert!(applies(
            &tab(&obj),
            &Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit))
        ));
        assert!(!applies(
            &tab(&glb),
            &Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit))
        ));
        assert!(applies(
            &tab(&obj),
            &Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ExportSnapshotPng))
        ));
        // The Vision Pro row follows the host's reported availability, the
        // same pure gate everywhere.
        assert_eq!(
            applies(
                &tab(&obj),
                &Command::Viewer(ViewerCommand::Model3d(Model3dCommand::PreviewOnVisionPro))
            ),
            omni_core::model3d::vision_handoff_available(macos_major_version())
        );
        // The split row never leaves the Model3d scope.
        let png = dir.join("photo.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        let image_tab = Tab {
            resource: Resource::Media {
                path: png,
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        assert!(!applies(
            &image_tab,
            &Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
#[gpui::test]
fn model3d_window_renders_and_yields_focus_to_palette(cx: &mut gpui::TestAppContext) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let path = std::env::temp_dir().join(format!("omni-viewport-{}.obj", std::process::id()));
    std::fs::write(&path, b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        let mut settings = omni_core::Settings::default();
        settings.model3d.double_sided = true;
        cx.set_global(Preferences(settings));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let mut workspace = None;
    let window = cx.add_window(|w, cx| {
        let ws = cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], w, cx));
        workspace = Some(ws.clone());
        Root::new(ws, w, cx)
    });
    let workspace = workspace.unwrap();
    cx.run_until_parked();
    let view = window
        .update(cx, |_, w, cx| {
            let Some(TabView::Model3d(view)) = workspace.read(cx).active_view() else {
                panic!("expected OBJ viewer")
            };
            let view = view.clone();
            assert!(view.read(cx).frame.is_some());
            assert!(matches!(
                view.live_resource(cx),
                Some(Resource::Media {
                    state: MediaState::Model3d {
                        double_sided: true,
                        ..
                    },
                    ..
                })
            ));
            w.focus(&view.focus_handle(cx));
            workspace.update(cx, |ws, cx| ws.run(Command::Palette, w, cx));
            view
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            assert!(workspace.read(cx).has_overlay());
            assert!(!view.focus_handle(cx).is_focused(w));
            workspace.update(cx, |ws, cx| {
                ws.run_palette_command(
                    Command::Viewer(ViewerCommand::Model3d(Model3dCommand::View(
                        CameraPreset::Front,
                    ))),
                    w,
                    cx,
                )
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!workspace.read(cx).has_overlay());
        assert!(matches!(
            view.live_resource(cx),
            Some(Resource::Media {
                state: MediaState::Model3d {
                    camera: CameraPreset::Front,
                    ..
                },
                ..
            })
        ));
        assert!(view.read(cx).frame.is_some());
    });
    cx.simulate_keystrokes(window.into(), "5 w d");
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(matches!(
            view.live_resource(cx),
            Some(Resource::Media {
                state: MediaState::Model3d {
                    camera: CameraPreset::Top,
                    renderer: Renderer::Wireframe,
                    double_sided: false
                },
                ..
            })
        ));
    });
    for overlay in [
        Command::Settings,
        Command::Shortcuts,
        Command::FindAcrossRoots,
    ] {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.run(overlay, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(cx, |_, w, cx| {
                assert!(workspace.read(cx).has_overlay());
                assert!(!view.focus_handle(cx).is_focused(w));
                workspace.update(cx, |ws, cx| {
                    ws.dismiss_overlay();
                    ws.focus_current(w, cx);
                });
            })
            .unwrap();
    }
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn model3d_source_split_and_snapshot_never_touch_the_original(cx: &mut gpui::TestAppContext) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let dir = std::env::temp_dir().join(format!(
        "omni-m3d-split-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cube.obj");
    const OBJ: &[u8] = b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n";
    std::fs::write(&path, OBJ).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(omni_core::Settings::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let mut workspace = None;
    let window = cx.add_window(|w, cx| {
        let ws = cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], w, cx));
        workspace = Some(ws.clone());
        Root::new(ws, w, cx)
    });
    let workspace = workspace.unwrap();
    cx.run_until_parked();
    let view = window
        .update(cx, |_, _, cx| {
            let Some(TabView::Model3d(view)) = workspace.read(cx).active_view() else {
                panic!("expected OBJ viewer")
            };
            let view = view.clone();
            assert!(view.read(cx).snapshot_frame().is_some());
            view
        })
        .unwrap();
    let toggle = Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit));
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(toggle, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    // Draft diagnostics debounce 150 ms on the executor's fake clock.
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(this.source_split_open());
            let status = this.source_split_status().expect("draft diagnostics");
            assert!(status.contains("Draft parses"), "{status}");
            let editor = this.source_editor.clone().expect("editor seeded");
            assert_eq!(
                editor.read(cx).value().as_ref(),
                std::str::from_utf8(OBJ).unwrap(),
                "the split opens with the disk source"
            );
        })
        .unwrap();
    // An invalid draft is diagnosed, not rendered or written anywhere.
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| {
                this.schedule_source_diagnostics("not an obj".into(), w, cx)
            });
        })
        .unwrap();
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let status = view
                .read(cx)
                .source_split_status()
                .expect("draft diagnostics");
            assert!(status.contains("Draft rejected"), "{status}");
        })
        .unwrap();
    // Save Copy writes a numbered sibling; the original stays byte-identical.
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| {
                let editor = this.source_editor.clone().expect("split open");
                editor.update(cx, |state, cx| {
                    state.set_value("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n", w, cx)
                });
                this.save_source_copy(w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(
                this.source_saved_draft,
                Some("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".into())
            );
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), OBJ);
    let copy = dir.join("cube-edited.obj");
    assert_eq!(
        std::fs::read_to_string(&copy).unwrap(),
        "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"
    );
    // Reset restores the disk source into the editor.
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| this.reset_source(w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let editor = this.source_editor.clone().unwrap();
            assert_eq!(
                editor.read(cx).value().as_ref(),
                std::str::from_utf8(OBJ).unwrap()
            );
        })
        .unwrap();
    // Closing the split drops the notice and returns the plain viewport.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(toggle, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(!this.source_split_open());
            assert_eq!(this.source_split_status(), None);
        })
        .unwrap();
    // Export Snapshot as PNG: a never-overwrite sibling of the source.
    let snapshot = Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ExportSnapshotPng));
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(snapshot, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let png = dir.join("cube-snapshot.png");
    let bytes = std::fs::read(&png).expect("snapshot written beside the source");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(std::fs::read(&path).unwrap(), OBJ, "source untouched");
    std::fs::remove_dir_all(&dir).unwrap();
}
