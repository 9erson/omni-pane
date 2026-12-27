//! GPUI owns clipping, focus and overlay order. No native child covers workspace popovers.
use crate::surface_a11y::OnPress as _;
use crate::text_input::{DEFAULT_INDENT, SetText as _, editor_state, fit_tabs, frame};
use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture},
    viewer_commands::{Model3dCommand, ViewerCommand},
    viewer_shell::{ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::Role;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Render, RenderImage, ScrollDelta, ScrollEvent, Subscription, Task, Window, div,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable,
    input::{EditorState, Input, InputEvent, InputState, Textarea, TextareaState},
    menu::ContextMenuExt,
};
use omni_core::{
    MediaState, Resource,
    model3d::{
        self, Annotation, Camera, CameraPreset, Engine, GizmoAxis, Mesh, Metadata, Pin, Renderer,
        SceneComparison, SceneMesh, Shot, annotations_export_path, annotations_json,
        compare_scenes, format_point, parse_annotations,
    },
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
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
    /// Left-press position, kept apart from `drag` so a click that barely
    /// moves can probe the surface instead of orbiting.
    press: Option<gpui::Point<gpui::Pixels>>,
    /// Viewport element bounds in window px; click positions subtract origin
    /// and map into the square render frame through size.
    viewport_bounds: gpui::Bounds<gpui::Pixels>,
    side: f32,
    notice: Option<String>,
    /// Owns whatever the current renderer uploaded; gone on reload and close.
    engine: Option<Arc<Mutex<Engine>>>,
    /// What drew the frame on screen.
    drawn: Drawn,
    /// The camera is in motion: fast frames now, a full one once it rests.
    moving: bool,
    settle: Option<Task<()>>,
    /// Stops the frame being rendered.
    cancel: Arc<AtomicBool>,
    /// #458 pivot manipulator handle being dragged.
    gizmo: Option<GizmoAxis>,
    rendering: bool,
    pending: bool,
    // #458 surface annotations: session state, persisted only through the
    // explicit JSON sidecar copy (`Save Annotations Copy`; reload reads it).
    annotations: Vec<Annotation>,
    /// Serialized snapshot matching the last loaded or saved annotations.
    /// `None` when no sidecar has been loaded or saved yet.
    annotations_saved_json: Option<String>,
    annotation_tool: bool,
    pick_target: bool,
    selected: Option<u64>,
    next_annotation_id: u64,
    annotation_status: Option<String>,
    annotation_editor: Option<Entity<InputState>>,
    annotation_editor_sub: Option<Subscription>,
    /// Last probe readout (orbit pick or annotation placement).
    pick: Option<model3d::Hit>,
    /// #458 comparison: a second local 3D model drawn read-only in the
    /// shared camera for scale/alignment, plus its bounds deltas.
    compare: Option<CompareState>,
    // #457 source split: bounded text view beside the live render.
    source_split: bool,
    source_editor: Option<SourceEditor>,
    source_editor_sub: Option<Subscription>,
    /// The tab's wrap choice for the source editor (#733): the mirror the
    /// next split opens with, kept across close and reopen in this tab.
    source_wrap: bool,
    /// The disk source the split opened with (Reset's baseline).
    source_text: Option<String>,
    source_saved_draft: Option<String>,
    source_status: Option<String>,
    source_notice: Option<String>,
    source_diag_task: Option<Task<()>>,
    source_load_task: Option<Task<()>>,
}

#[derive(Default)]
struct Drawn {
    renderer: Renderer,
    note: Option<String>,
    settled: bool,
}

/// How long the camera must rest before slow renderers take over.
const SETTLE: Duration = Duration::from_millis(180);

/// The #458 comparison model and its pure bounds deltas against the tab's
/// own mesh. Cleared on reload and on `Clear Scene Comparison`.
struct CompareState {
    mesh: Arc<Mesh>,
    name: String,
    comparison: SceneComparison,
}

/// Tint for the comparison mesh in the shared camera.
const COMPARE_TINT: [u8; 4] = [255, 150, 60, 255];

/// The render frame side in px; click positions are normalized through it.
const FRAME_SIDE: f32 = 640.;

/// #458: load a second local 3D file for comparison. Same bounded read and
/// parser as the tab itself; no network, no reference resolution.
pub(crate) fn load_mesh(path: &Path) -> Result<(Arc<Mesh>, String), String> {
    let size = std::fs::metadata(path)
        .map_err(|e| crate::file_watch::short_error(&e.to_string(), "file cannot be read"))?
        .len();
    let limit = model3d::viewport_limit(path);
    if size > limit {
        return Err(model3d::viewport_limit_message(path));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    let metadata = model3d::inspect(path, &bytes, size)?;
    let mesh = model3d::load_viewport_mesh(path, metadata.format, &bytes)?;
    Ok((Arc::new(mesh), metadata.format.to_owned()))
}

/// The source split's text: a source editor for the formats it has a grammar
/// for, plain text for the others.
#[derive(Clone)]
enum SourceEditor {
    Code(Entity<EditorState>),
    Plain(Entity<TextareaState>),
}

impl SourceEditor {
    fn text(&self, cx: &App) -> String {
        match self {
            Self::Code(state) => state.read(cx).value(),
            Self::Plain(state) => state.read(cx).value(),
        }
        .to_string()
    }

    fn set_text(&self, text: &str, window: &mut Window, cx: &mut App) {
        let text = text.to_owned();
        match self {
            Self::Code(state) => state.update(cx, |state, cx| state.set_text(text, window, cx)),
            Self::Plain(state) => state.update(cx, |state, cx| state.set_text(text, window, cx)),
        }
    }

    fn fit_tabs(&self, cx: &mut App) {
        match self {
            Self::Code(state) => state.update(cx, |state, cx| fit_tabs(state, DEFAULT_INDENT, cx)),
            Self::Plain(state) => state.update(cx, |state, cx| fit_tabs(state, DEFAULT_INDENT, cx)),
        }
    }

    fn element(&self, name: String, cx: &App) -> gpui::Div {
        match self {
            Self::Code(state) => {
                let editor =
                    crate::text_input::editor(state, true, crate::text_input::SOURCE_TEXT_SIZE, cx)
                        .aria_label(name);
                frame(state, DEFAULT_INDENT, editor)
            }
            Self::Plain(state) => {
                let text = Textarea::new(state)
                    .h(gpui::relative(1.))
                    .appearance(false)
                    .bordered(false)
                    .aria_label(name);
                frame(state, DEFAULT_INDENT, text)
            }
        }
    }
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
            this.cancel.store(true, Ordering::Relaxed);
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
            press: None,
            viewport_bounds: gpui::Bounds::new(
                gpui::Point::default(),
                gpui::size(px(640.), px(640.)),
            ),
            side: 640.,
            notice: None,
            engine: None,
            drawn: Drawn::default(),
            moving: false,
            settle: None,
            cancel: Arc::default(),
            gizmo: None,
            rendering: false,
            pending: false,
            annotations: Vec::new(),
            annotations_saved_json: None,
            annotation_tool: false,
            pick_target: false,
            selected: None,
            next_annotation_id: 1,
            annotation_status: None,
            annotation_editor: None,
            annotation_editor_sub: None,
            pick: None,
            compare: None,
            source_split: false,
            source_editor: None,
            source_editor_sub: None,
            source_wrap: true,
            source_text: None,
            source_saved_draft: None,
            source_status: None,
            source_notice: None,
            source_diag_task: None,
            source_load_task: None,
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
        // #457 shell-level verbs: snapshot export, the Vision Pro handoff
        // and the #458 comparison prompt run in Workspace::run against the
        // whole view; the source split never touches the camera, so none of
        // these request a frame here.
        if command == Model3dCommand::ToggleSourceSplit {
            self.toggle_source_split(w, cx);
            return;
        }
        if matches!(
            command,
            Model3dCommand::ExportSnapshotPng
                | Model3dCommand::PreviewOnVisionPro
                | Model3dCommand::CompareWithFile
        ) {
            return;
        }
        // #458 annotation and pivot verbs: session state only.
        match command {
            Model3dCommand::ToggleAnnotationTool => {
                self.annotation_tool = !self.annotation_tool;
                if self.annotation_tool && std::mem::take(&mut self.pick_target) {
                    self.request_frame(w, cx);
                }
                self.annotation_status = None;
                cx.notify();
                return;
            }
            Model3dCommand::ToggleOrbitTarget => {
                self.pick_target = !self.pick_target;
                if self.pick_target {
                    self.annotation_tool = false;
                }
                self.request_frame(w, cx);
                cx.notify();
                return;
            }
            Model3dCommand::DeleteSelectedAnnotation => {
                if let Some(id) = self.selected.take() {
                    self.annotations.retain(|a| a.id != id);
                    self.sync_annotation_editor(w, cx);
                    self.request_frame(w, cx);
                }
                return;
            }
            Model3dCommand::SaveAnnotationsCopy => {
                self.save_annotations_copy(w, cx);
                return;
            }
            Model3dCommand::ClearComparison => {
                self.compare = None;
                self.request_frame(w, cx);
                return;
            }
            _ => {}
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
                self.camera = Camera::new(preset);
            }
            Model3dCommand::ToggleDoubleSided => *double_sided = !*double_sided,
            Model3dCommand::Shaded
            | Model3dCommand::Wireframe
            | Model3dCommand::Software
            | Model3dCommand::RealityKit
            | Model3dCommand::Storm
            | Model3dCommand::RayTraced => {
                if let Some(chosen) = command.renderer() {
                    *renderer = chosen;
                }
            }
            Model3dCommand::ZoomBy(factor) => {
                self.camera.zoom(factor as f32);
                self.camera_moved(w, cx);
                return;
            }
            // Shell/session verbs are handled before the camera destructure
            // above; they never request a frame here.
            Model3dCommand::ToggleSourceSplit
            | Model3dCommand::ExportSnapshotPng
            | Model3dCommand::PreviewOnVisionPro
            | Model3dCommand::CompareWithFile
            | Model3dCommand::ToggleAnnotationTool
            | Model3dCommand::ToggleOrbitTarget
            | Model3dCommand::DeleteSelectedAnnotation
            | Model3dCommand::SaveAnnotationsCopy
            | Model3dCommand::ClearComparison => return,
        }
        self.request_frame(w, cx);
    }

    /// The camera moved under the pointer. Slow renderers refine the view
    /// once it has rested for [`SETTLE`]; nothing is scheduled after that.
    fn camera_moved(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.moving, true) {
            // A refinement of the view being left is wasted time.
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.settle = Some(cx.spawn_in(w, async move |weak, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = weak.update_in(cx, |this, w, cx| {
                this.moving = false;
                if this.rendering || !this.drawn.settled {
                    this.request_frame(w, cx);
                }
            });
        }));
        self.request_frame(w, cx);
    }

    // One worker per viewport. A gesture updates the desired camera while the
    // current frame completes. Always present progress, then catch up once.
    fn request_frame(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let (Some(mesh), Some(engine)) = (self.mesh.clone(), self.engine.clone()) else {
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
        let moving = self.moving;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let generation = self.shell.watch.generation();
        let pins: Vec<Pin> = self
            .annotations
            .iter()
            .map(|a| Pin {
                point: a.point,
                color: a.color(),
            })
            .collect();
        let compare = self.compare.as_ref().map(|c| c.mesh.clone());
        let gizmo = self.pick_target.then(|| (mesh.center(), mesh.radius()));
        let task = cx.background_executor().spawn(async move {
            const SIDE: usize = FRAME_SIDE as usize;
            let mut scene = vec![SceneMesh {
                mesh: &mesh,
                tint: None,
            }];
            if let Some(added) = compare.as_deref() {
                scene.push(SceneMesh {
                    mesh: added,
                    tint: Some(COMPARE_TINT),
                });
            }
            let frame = engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .render(&Shot {
                    meshes: &scene,
                    pins: &pins,
                    camera,
                    renderer,
                    double_sided,
                    moving,
                    size: SIDE,
                    cancel: &cancel,
                })?;
            let Some(frame) = frame else {
                return Ok(None);
            };
            let drawn = Drawn {
                renderer: frame.renderer,
                note: frame.note,
                settled: frame.settled,
            };
            let pixels = image::RgbaImage::from_raw(SIDE as u32, SIDE as u32, frame.rgba)
                .ok_or("Invalid frame size.")?;
            // The manipulator is inspection chrome: on screen, never in the
            // exported snapshot.
            let mut shown = pixels.clone();
            if let Some((center, radius)) = gizmo {
                camera.draw_gizmo(&mut shown, SIDE, center, radius);
            }
            Ok::<_, String>(Some((
                crate::viewer::rgba_to_render_image(shown),
                pixels,
                drawn,
            )))
        });
        cx.spawn_in(w, async move |weak, cx| {
            let result = task.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                this.rendering = false;
                // A cancelled frame leaves the previous one on screen.
                let result = result.transpose();
                if let Some(result) = result.filter(|_| this.shell.watch.fresh(generation)) {
                    if let Some(old) = this.frame.take() {
                        cx.drop_image(old, Some(w));
                    }
                    match result {
                        Ok((image, pixels, drawn)) => {
                            this.drawn = drawn;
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
        let MediaState::Model3d { double_sided, .. } = self.state else {
            unreachable!()
        };
        let mut mode = self.drawn.renderer.label().to_owned();
        if let Some(note) = &self.drawn.note {
            mode += &format!(" ({note})");
        }
        // `usdrecord` has no culling switch.
        let sides = if double_sided || self.drawn.renderer == Renderer::Storm {
            "Double-sided"
        } else {
            "Single-sided"
        };
        let mut status = format!(
            "{mode} · {sides} · Drag to orbit · Shift-drag to pan · Scroll to zoom · 0 to reset"
        );
        if let Some(mesh) = &self.mesh {
            status += &format!(" · Pivot {}", format_point(mesh.center()));
            let target = self.camera.target();
            status += &format!(
                " · Orbit {}",
                format_point(std::array::from_fn(
                    |i| mesh.center()[i] + mesh.radius() * target[i]
                ))
            );
        }
        if self.pick_target {
            status += " · Click a surface or drag an axis to move the pivot";
        }
        if self.annotation_tool {
            status += " · Click a surface to annotate";
        }
        if !self.annotations.is_empty() {
            status += &format!(" · {} pins", self.annotations.len());
        }
        if let Some(hit) = &self.pick {
            status += &format!(
                " · Pick {} · {:.3} from camera",
                format_point(hit.point),
                hit.distance
            );
        }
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
                    w.focus(&this.shell.focus, cx);
                    this.gizmo = this.gizmo_under(e.position);
                    if e.click_count == 2 && this.gizmo.is_none() {
                        this.apply(Model3dCommand::View(CameraPreset::Default), w, cx);
                        this.drag = None;
                        this.press = None;
                        return;
                    }
                    this.drag = Some(e.position);
                    this.press = this.gizmo.is_none().then_some(e.position);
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
                if let (Some(axis), Some(mesh)) = (this.gizmo, &this.mesh) {
                    let scale = FRAME_SIDE / this.side;
                    let (center, radius) = (mesh.center(), mesh.radius());
                    this.camera.gizmo_drag(
                        axis,
                        center,
                        radius,
                        FRAME_SIDE,
                        dx * scale,
                        dy * scale,
                    );
                } else if e.modifiers.shift {
                    this.camera.pan(dx / this.side, dy / this.side)
                } else {
                    this.camera.orbit(dx * 0.009, dy * 0.009)
                }
                this.camera_moved(w, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, w, cx| {
                    this.drag = None;
                    this.gizmo = None;
                    if let Some(press) = this.press.take()
                        && f32::from(e.position.x - press.x).abs() < 3.
                        && f32::from(e.position.y - press.y).abs() < 3.
                    {
                        this.surface_click(e.position, w, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag = None;
                    this.press = None;
                }),
            )
            .on_scroll(cx.listener(|this, e: &ScrollEvent, w, cx| {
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
                                    f32::from(bounds.size.width.min(bounds.size.height)).max(1.);
                                this.viewport_bounds = bounds;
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
                    .child(
                        self.notice
                            .clone()
                            .unwrap_or_else(|| "Rendering geometry…".into()),
                    )
                    .into_any_element(),
            });
        let status_row = |id: &'static str, text: String, warn: bool, cx: &Context<Self>| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(if warn {
                    cx.theme().warning
                } else {
                    cx.theme().muted_foreground
                })
                .truncate()
                .child(gpui::Text::new(id.into(), text.into()))
        };
        let canvas_column = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(canvas);
        let status_lines = crate::ui::chrome_surface(div().flex_none().border_t_1(), cx)
            .child(status_row("model3d-status", status, false, cx))
            .children(self.compare.as_ref().map(|c| {
                status_row(
                    "model3d-compare",
                    format!("Compare {} · {}", c.name, c.comparison.summary()),
                    false,
                    cx,
                )
            }))
            .children(self.annotation_status.as_deref().map(|text| {
                status_row(
                    "model3d-annotation-status",
                    text.to_string(),
                    text.starts_with("No ")
                        || text.starts_with("Save failed")
                        || text.starts_with("Annotation limit"),
                    cx,
                )
            }));
        let canvas_column = canvas_column.child(status_lines);
        if self.annotations.is_empty() && !self.annotation_tool {
            return canvas_column.into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(canvas_column)
            .child(self.annotations_rail(cx))
            .into_any_element()
    }

    /// #458: a barely-moved left click over the canvas. With the annotation
    /// tool armed it pins an annotation at the surface hit; with orbit
    /// target armed it re-aims orbiting at the picked point. Plain views
    /// ignore clicks (drag still orbits).
    fn surface_click(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.annotation_tool && !self.pick_target {
            return;
        }
        let Some(mesh) = self.mesh.clone() else {
            return;
        };
        let Some((fx, fy)) = self.frame_point(position) else {
            return;
        };
        let Some(hit) = mesh.probe(self.camera, fx, fy, FRAME_SIDE) else {
            self.annotation_status = Some("No surface under the cursor".into());
            cx.notify();
            return;
        };
        if self.pick_target {
            self.camera.focus(hit.point, mesh.center(), mesh.radius());
        } else {
            if self.annotations.len() >= model3d::ANNOTATION_LIMIT {
                self.annotation_status = Some(format!(
                    "Annotation limit reached ({})",
                    model3d::ANNOTATION_LIMIT
                ));
                cx.notify();
                return;
            }
            let id = self.next_annotation_id;
            self.next_annotation_id += 1;
            self.annotations.push(Annotation::new(
                id,
                hit.point,
                hit.normal,
                hit.distance,
                self.annotations.len(),
            ));
            self.selected = Some(id);
            self.sync_annotation_editor(w, cx);
        }
        self.pick = Some(hit);
        self.annotation_status = None;
        self.request_frame(w, cx);
    }

    /// A window position as render-frame pixels; the square frame is
    /// centered in the element (object-fit contain).
    fn frame_point(&self, position: gpui::Point<gpui::Pixels>) -> Option<(f32, f32)> {
        let vw = f32::from(self.viewport_bounds.size.width);
        let vh = f32::from(self.viewport_bounds.size.height);
        let side = vw.min(vh);
        if side < 1. {
            return None;
        }
        let local_x = f32::from(position.x - self.viewport_bounds.origin.x);
        let local_y = f32::from(position.y - self.viewport_bounds.origin.y);
        let fx = (local_x - (vw - side) * 0.5) / side * FRAME_SIDE;
        let fy = (local_y - (vh - side) * 0.5) / side * FRAME_SIDE;
        ((0. ..=FRAME_SIDE).contains(&fx) && (0. ..=FRAME_SIDE).contains(&fy)).then_some((fx, fy))
    }

    fn gizmo_under(&self, position: gpui::Point<gpui::Pixels>) -> Option<GizmoAxis> {
        let mesh = self.mesh.as_ref().filter(|_| self.pick_target)?;
        let (x, y) = self.frame_point(position)?;
        self.camera
            .gizmo_hit(mesh.center(), mesh.radius(), FRAME_SIDE, x, y)
    }

    /// Select a pin, frame it (orbit pivot moves to the hit) and open its
    /// label editor.
    fn select_annotation(&mut self, id: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(id);
        if let Some(mesh) = &self.mesh
            && let Some(a) = self.annotations.iter().find(|a| a.id == id)
        {
            self.camera.focus(a.point, mesh.center(), mesh.radius());
            self.request_frame(w, cx);
        }
        self.sync_annotation_editor(w, cx);
        cx.notify();
    }

    fn cycle_selected_color(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return;
        };
        if let Some(a) = self.annotations.iter_mut().find(|a| a.id == id) {
            a.cycle_color();
        }
        self.request_frame(w, cx);
    }

    fn set_selected_label(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            return;
        };
        if let Some(a) = self.annotations.iter_mut().find(|a| a.id == id) {
            a.set_label(&text);
        }
        cx.notify();
    }

    /// Keep the single label editor in step with the selected annotation.
    fn sync_annotation_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self
            .selected
            .and_then(|id| self.annotations.iter().find(|a| a.id == id))
        {
            Some(a) => {
                let label = a.label.clone();
                if let Some(editor) = &self.annotation_editor {
                    editor.update(cx, |state, cx| state.set_text(label, window, cx));
                } else {
                    let editor = cx.new(|cx| {
                        let mut state = InputState::new(window, cx);
                        state.set_text(label, window, cx);
                        state
                    });
                    let sub = cx.subscribe_in(&editor, window, |this, input, event, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            this.set_selected_label(text, cx);
                        }
                    });
                    self.annotation_editor = Some(editor);
                    self.annotation_editor_sub = Some(sub);
                }
            }
            None => {
                self.annotation_editor = None;
                self.annotation_editor_sub = None;
            }
        }
    }

    /// Write the session pins to a never-overwrite JSON sidecar beside the
    /// asset. The asset itself is never touched — the viewer's parsers are
    /// read-only, so the sidecar is the explicit persistence format.
    fn save_annotations_copy(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.annotations.is_empty() && self.annotations_saved_json.is_none() {
            self.annotation_status = Some("No annotations to save".into());
            cx.notify();
            return;
        }
        let source = self.shell.watch.path().to_owned();
        let out = annotations_export_path(&source);
        let json = annotations_json(&self.annotations);
        let saved_json = json.clone();
        let work = cx
            .background_executor()
            .spawn(async move { model3d::write_annotations_exclusive(&out, &json).map(|()| out) });
        cx.spawn_in(w, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                if result.is_ok() {
                    this.annotations_saved_json = Some(saved_json);
                }
                this.annotation_status = Some(match &result {
                    Ok(out) => format!("Saved copy: {}", crate::name(out)),
                    Err(err) => {
                        crate::save_flow::log_error(this.shell.watch.path(), err);
                        format!("Save failed: {err}")
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn has_unsaved_source_draft(&self, cx: &App) -> bool {
        self.source_editor.as_ref().is_some_and(|editor| {
            let draft = editor.text(cx);
            Some(&draft) != self.source_text.as_ref()
                && Some(&draft) != self.source_saved_draft.as_ref()
        })
    }

    fn has_unsaved_annotations(&self) -> bool {
        match &self.annotations_saved_json {
            None => !self.annotations.is_empty(),
            Some(saved) => annotations_json(&self.annotations) != *saved,
        }
    }

    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        self.has_unsaved_source_draft(cx) || self.has_unsaved_annotations()
    }

    /// Persist any unsaved source-split draft and/or annotations as
    /// never-overwrite sibling copies so the original asset stays untouched.
    pub(super) fn save_edits(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let source_draft = self
            .has_unsaved_source_draft(cx)
            .then(|| self.source_editor.as_ref().map(|editor| editor.text(cx)));
        let source_draft = source_draft.flatten();
        let annotations_payload = self
            .has_unsaved_annotations()
            .then(|| annotations_json(&self.annotations));
        if source_draft.is_none() && annotations_payload.is_none() {
            return Task::ready(Ok(()));
        }
        let path = self.shell.watch.path().to_owned();
        let draft_for_io = source_draft.clone();
        let ann_for_io = annotations_payload.clone();
        let work = cx.background_executor().spawn(async move {
            let source_result = draft_for_io
                .as_deref()
                .map(|draft| omni_core::media_transforms::write_text_copy_exclusive(&path, draft));
            let ann_result = ann_for_io.as_deref().map(|json| {
                let out = annotations_export_path(&path);
                model3d::write_annotations_exclusive(&out, json).map(|()| out)
            });
            (source_result, ann_result)
        });
        cx.spawn(async move |weak, cx| {
            let (source_result, ann_result) = work.await;
            let mut first_err: Option<String> = None;
            let _ = weak.update(cx, |this, cx| {
                if let Some(res) = source_result {
                    match &res {
                        Ok(out) => {
                            this.source_saved_draft = source_draft;
                            this.source_status = Some(format!("Saved copy: {}", crate::name(out)));
                        }
                        Err(err) => {
                            crate::save_flow::log_error(this.shell.watch.path(), err);
                            this.source_status = Some(format!("Save copy failed: {err}"));
                            if first_err.is_none() {
                                first_err = Some(err.clone());
                            }
                        }
                    }
                }
                if let Some(res) = ann_result {
                    match &res {
                        Ok(out) => {
                            this.annotations_saved_json = annotations_payload;
                            this.annotation_status =
                                Some(format!("Saved copy: {}", crate::name(out)));
                        }
                        Err(err) => {
                            crate::save_flow::log_error(this.shell.watch.path(), err);
                            this.annotation_status = Some(format!("Save failed: {err}"));
                            if first_err.is_none() {
                                first_err = Some(err.clone());
                            }
                        }
                    }
                }
                cx.notify();
            });
            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        })
    }

    /// #458: attach a comparison mesh (a local file parsed by the same
    /// bounded loader as the tab itself, drawn read-only in the shared
    /// camera). The bounds deltas are computed once here so the status row
    /// never re-derives them per frame.
    pub(super) fn set_compare(
        &mut self,
        mesh: Arc<Mesh>,
        name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(own) = self.mesh.clone() else {
            self.annotation_status = Some("Comparison needs a loaded model".into());
            cx.notify();
            return;
        };
        self.compare = Some(CompareState {
            comparison: compare_scenes(&own, &mesh),
            mesh,
            name,
        });
        self.request_frame(w, cx);
    }

    fn annotations_rail(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mut rail = div()
            .id("annotation-rail")
            .h_full()
            .w(px(224.))
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(border)
            .bg(theme.muted)
            .overflow_y_scroll()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Annotations ({})", self.annotations.len())),
            );
        if self.annotation_tool {
            rail = rail.child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Click the model to pin an annotation"),
            );
        }
        for a in &self.annotations {
            let id = a.id;
            let selected = self.selected == Some(id);
            let color = a.color();
            let distance = format!("{:.3}", a.distance);
            let mut row = div()
                .id(id as usize)
                .role(Role::ListBoxOption)
                .aria_label(format!("{}, {distance} from camera", a.label))
                .aria_selected(selected)
                .px_2()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .map(|row| crate::viewer_shell::rail_item(row, selected, cx))
                .on_press({
                    let weak = cx.weak_entity();
                    move |_, w, cx| {
                        let _ = weak.update(cx, |this, cx| this.select_annotation(id, w, cx));
                    }
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(
                            div()
                                .size_2()
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(gpui::rgba(u32::from_be_bytes(color))),
                        )
                        .child(div().min_w_0().truncate().text_xs().child(a.label.clone())),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(format!("{} from camera", distance)),
                );
            if selected {
                if let Some(editor) = &self.annotation_editor {
                    row = row.child(
                        Input::new(editor)
                            .aria_label("Annotation")
                            .xsmall()
                            .appearance(false),
                    );
                }
                row = row.child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            crate::ui::labeled_button(
                                "annotation-color",
                                gpui_component::Size::XSmall,
                            )
                            .label("Color")
                            .on_press({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak
                                        .update(cx, |this, cx| this.cycle_selected_color(w, cx));
                                }
                            }),
                        )
                        .child(
                            crate::ui::labeled_button(
                                "annotation-delete",
                                gpui_component::Size::XSmall,
                            )
                            .label("Delete")
                            .on_press({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.apply(Model3dCommand::DeleteSelectedAnnotation, w, cx)
                                    });
                                }
                            }),
                        ),
                );
            }
            rail = rail.child(row);
        }
        rail.into_any_element()
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        self.mesh = None;
        self.notice = None;
        self.pending = false;
        self.drag = None;
        self.press = None;
        self.gizmo = None;
        self.engine = None;
        self.drawn = Drawn::default();
        self.moving = false;
        self.settle = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.snapshot_rgba = None;
        self.source_diag_task = None;
        self.source_load_task = None;
        // #458: a file change clears the comparison and the transient pick;
        // the annotation sidecar (the explicit persistence format) is
        // re-read below so saved pins come back after an external edit.
        self.compare = None;
        self.pick = None;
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
        let inspect_path = path.clone();
        let read_and_inspect = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&inspect_path);
            let mut bytes = Vec::new();
            let viewport_limit = model3d::viewport_limit(&inspect_path);
            let limit = if stamp.len <= viewport_limit {
                viewport_limit
            } else {
                model3d::READ_LIMIT
            };
            let result = std::fs::File::open(&inspect_path)
                .and_then(|file| file.take(limit).read_to_end(&mut bytes))
                .map_err(|e| e.to_string())
                .and_then(|_| model3d::inspect(&inspect_path, &bytes, stamp.len));
            // #458: bounded sidecar read. Sixty-four annotations with
            // bounded labels can never approach this cap. A missing file is
            // `None`, and so is a hostile or truncated sidecar — either way
            // the session pins survive untouched.
            const SIDECAR_LIMIT: u64 = 256 * 1024;
            let mut sidecar_bytes = Vec::new();
            let annotations = std::fs::File::open(model3d::annotations_sidecar_path(&inspect_path))
                .and_then(|file| file.take(SIDECAR_LIMIT).read_to_end(&mut sidecar_bytes))
                .ok()
                .and_then(|_| parse_annotations(&sidecar_bytes).ok());
            (stamp, viewport_limit, Arc::new(bytes), result, annotations)
        });
        cx.spawn_in(window, async move |weak, cx| {
            // Stage 1: publish metadata (and annotations/errors) as soon as
            // `inspect` completes instead of blocking behind mesh loading.
            let (stamp, viewport_limit, bytes, inspect_result, annotations) =
                read_and_inspect.await;
            let mut format = None;
            let mut alive = false;
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.file_size = stamp.len;
                match inspect_result {
                    Ok(metadata) => {
                        if let Some(pins) = annotations
                            && !this.has_unsaved_annotations()
                        {
                            this.annotations = pins;
                            this.annotations_saved_json = Some(annotations_json(&this.annotations));
                            this.selected = None;
                            this.next_annotation_id =
                                this.annotations.iter().map(|a| a.id).max().unwrap_or(0) + 1;
                            this.sync_annotation_editor(w, cx);
                        }
                        if stamp.len > viewport_limit {
                            this.shell.load.probed = true;
                            this.notice = Some(model3d::viewport_limit_message(&path));
                        } else {
                            format = Some(metadata.format);
                            alive = true;
                        }
                        this.metadata = metadata;
                    }
                    Err(reason) => {
                        this.shell.load.probed = true;
                        this.shell.load.error = Some(reason);
                    }
                }
                cx.notify();
            });
            let (Some(format), true) = (format, alive) else {
                return;
            };

            // Stage 2: for non-trivial OpenVDB files, show a fast topology-only
            // bounding-box preview before decompressing voxel leaves.
            const VDB_PREVIEW_THRESHOLD: u64 = 64 * 1024;
            if format == "OpenVDB" && stamp.len > VDB_PREVIEW_THRESHOLD {
                let preview_bytes = Arc::clone(&bytes);
                let preview = cx
                    .background_executor()
                    .spawn(async move { model3d::preview_vdb_bounds(&preview_bytes) })
                    .await;
                let mut still_fresh = false;
                let _ = weak.update_in(cx, |this, w, cx| {
                    if !this.shell.watch.fresh(generation) {
                        return;
                    }
                    still_fresh = true;
                    if let Ok(mesh) = preview {
                        this.engine = Some(Arc::new(Mutex::new(Engine::new(
                            this.shell.watch.path(),
                            format,
                        ))));
                        this.mesh = Some(Arc::new(mesh));
                        this.request_frame(w, cx);
                        cx.notify();
                    }
                });
                if !still_fresh {
                    return;
                }
            }

            // Stage 3: load full-resolution mesh and swap it in.
            let mesh_bytes = Arc::clone(&bytes);
            let mesh_path = path.clone();
            let mesh = cx
                .background_executor()
                .spawn(async move { model3d::load_viewport_mesh(&mesh_path, format, &mesh_bytes) })
                .await;
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.load.probed = true;
                match mesh {
                    Ok(mesh) => {
                        this.cancel.store(true, Ordering::Relaxed);
                        this.engine = Some(Arc::new(Mutex::new(Engine::new(
                            this.shell.watch.path(),
                            format,
                        ))));
                        this.mesh = Some(Arc::new(mesh));
                        this.request_frame(w, cx);
                    }
                    Err(reason) => this.notice = Some(reason),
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
    /// #733: flip this tab's wrap state for the 3D source editor. Records
    /// the choice for the next split open and applies it to the live editor
    /// without touching its text, drafts or diagnostics.
    pub(crate) fn set_source_wrap(
        &mut self,
        wrapped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source_wrap = wrapped;
        if let Some(editor) = &self.source_editor {
            match editor {
                SourceEditor::Code(state) => {
                    state.update(cx, |state, cx| state.set_soft_wrap(wrapped, window, cx))
                }
                SourceEditor::Plain(state) => {
                    state.update(cx, |state, cx| state.set_soft_wrap(wrapped, window, cx))
                }
            }
        }
        cx.notify();
    }

    /// Test visibility for the #733 per-tab wrap choice.
    #[cfg(test)]
    pub(super) fn source_wrap(&self) -> bool {
        self.source_wrap
    }

    fn toggle_source_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.source_split {
            self.close_source_split(window, cx);
            return;
        }
        if self.source_load_task.take().is_some() {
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
        let generation = self.shell.watch.generation();
        let max_bytes = model3d::SOURCE_SPLIT_MAX_BYTES;
        let work = cx.background_executor().spawn(async move {
            let mut bytes = Vec::new();
            let file = std::fs::File::open(&path).map_err(|err| {
                format!(
                    "Source view unavailable: {}",
                    crate::file_watch::short_error(&err.to_string(), "file cannot be read")
                )
            })?;
            file.take(max_bytes + 1)
                .read_to_end(&mut bytes)
                .map_err(|err| {
                    format!(
                        "Source view unavailable: {}",
                        crate::file_watch::short_error(&err.to_string(), "file cannot be read")
                    )
                })?;
            if bytes.len() as u64 > max_bytes {
                return Err(model3d::source_split_reason(bytes.len() as u64, admitted)
                    .unwrap_or_else(|| "Source view unavailable".into()));
            }
            String::from_utf8(bytes)
                .map_err(|_| "Source view unavailable: file is not valid UTF-8 text".to_string())
        });
        self.source_load_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.source_load_task = None;
                if !this.shell.watch.fresh(generation) || this.source_split {
                    return;
                }
                match result {
                    Ok(text) => this.open_source_split_with(format, text, window, cx),
                    Err(reason) => this.block_source_split(&reason, cx),
                }
            });
        }));
    }

    fn open_source_split_with(
        &mut self,
        format: &'static str,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            let changed = |this: &mut Self,
                           event: &InputEvent,
                           window: &mut Window,
                           cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change)
                    && let Some(editor) = &this.source_editor
                {
                    editor.fit_tabs(cx);
                    let draft = editor.text(cx);
                    this.schedule_source_diagnostics(draft, window, cx);
                }
            };
            let (editor, sub) = if let Some(language) = language {
                let state = cx.new(|cx| {
                    let mut state = editor_state(language, window, cx)
                        .line_number(true)
                        // #733: the source starts wrapped, or as the tab chose.
                        .soft_wrap(self.source_wrap);
                    state.set_text(text_for_editor, window, cx);
                    fit_tabs(&mut state, DEFAULT_INDENT, cx);
                    state
                });
                let sub = cx.subscribe_in(&state, window, move |this, _, event, window, cx| {
                    changed(this, event, window, cx)
                });
                (SourceEditor::Code(state), sub)
            } else {
                let state = cx.new(|cx| {
                    let mut state = TextareaState::new(window, cx).soft_wrap(self.source_wrap);
                    state.set_text(text_for_editor, window, cx);
                    fit_tabs(&mut state, DEFAULT_INDENT, cx);
                    state
                });
                let sub = cx.subscribe_in(&state, window, move |this, _, event, window, cx| {
                    changed(this, event, window, cx)
                });
                (SourceEditor::Plain(state), sub)
            };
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
        self.source_load_task = None;
        self.source_diag_task = None;
        self.source_status = None;
        self.source_notice = None;
        window.focus(&self.shell.focus, cx);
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
    /// Prompts before discarding an unsaved draft.
    fn reset_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_source_draft(cx) {
            let answer = window.prompt(
                gpui::PromptLevel::Warning,
                "Discard unsaved source draft?",
                Some("Resetting restores the on-disk source and discards your unsaved draft."),
                &["Discard", "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |weak, cx| {
                if let Ok(0) = answer.await {
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.apply_source_reset(w, cx);
                    });
                }
            })
            .detach();
            return;
        }
        self.apply_source_reset(window, cx);
    }

    fn apply_source_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(initial) = self.source_text.clone() else {
            return;
        };
        if let Some(editor) = &self.source_editor {
            editor.set_text(&initial, window, cx);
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
        let draft = editor.text(cx);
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
                    Err(err) => {
                        crate::save_flow::log_error(this.shell.watch.path(), err);
                        format!("Save copy failed: {err}")
                    }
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
                        crate::ui::labeled_button(
                            "model3d-save-copy",
                            gpui_component::Size::XSmall,
                        )
                        .label("Save Copy")
                        .on_press({
                            let weak = cx.weak_entity();
                            move |_, w, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.save_source_copy(w, cx);
                                });
                            }
                        }),
                    )
                    .child(
                        crate::ui::labeled_button("model3d-reset", gpui_component::Size::XSmall)
                            .label("Reset")
                            .on_press({
                                let weak = cx.weak_entity();
                                move |_, w, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.reset_source(w, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "model3d-close-split",
                            gpui_component::Size::XSmall,
                        )
                        .label("Close")
                        .on_press({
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
                            editor.element(
                                self.shell
                                    .watch
                                    .path()
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                cx,
                            ),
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

    /// Whether Export Mesh As… has geometry to read (#646). USDZ has no
    /// parser of its own; ModelIO reads it. Other ModelIO-only formats are
    /// not conversion sources.
    pub(super) fn exportable_mesh(&self) -> bool {
        self.metadata.format == "USDZ"
            || (self.mesh.as_ref().is_some_and(|m| m.is_asset_geometry())
                && self.metadata.format != "OpenVDB"
                && !model3d::model_io_format(self.metadata.format))
    }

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
                                self.notice
                                    .clone()
                                    .unwrap_or_else(|| "Metadata only.".into())
                            } else {
                                "Inspecting 3D asset…".into()
                            },
                        )),
                )
                .into_any_element()
        };
        let rows = self.menu_entries();
        let run = self.shell.workspace_run.clone();
        surface
            .child(content)
            .context_menu(move |menu, w, _| fill_popup_menu(menu, &rows, &run, w))
    }
}

impl ModelView {
    /// What the view can run right now: the snapshot needs a rendered frame,
    /// the mesh export a loaded mesh and the source split a read file.
    fn offers_command(&self, command: &Command) -> bool {
        match command {
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ExportSnapshotPng)) => {
                self.snapshot_frame().is_some()
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit)) => {
                self.shell.load.probed
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleAnnotationTool)) => {
                self.mesh.is_some()
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::DeleteSelectedAnnotation)) => {
                self.selected.is_some()
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::SaveAnnotationsCopy)) => {
                !self.annotations.is_empty() || self.annotations_saved_json.is_some()
            }
            Command::ExportMesh => self.exportable_mesh(),
            // #733: the wrap control only while the source editor is open.
            Command::ToggleWordWrap => self.source_split && self.source_editor.is_some(),
            _ => true,
        }
    }

    /// The viewport's context menu.
    pub(crate) fn menu_entries(&self) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        crate::offer::menu(
            self.watch_path(),
            omni_core::ViewerKind::Model3d,
            Default::default(),
            &self.shell.facts,
            |command| {
                matches!(
                    command,
                    Command::Viewer(ViewerCommand::Model3d(_)) | Command::ExportMesh
                )
            },
            |command| self.offers_command(command),
        )
        .build()
    }
}

impl TabEdits for Entity<ModelView> {
    fn is_dirty(&self, cx: &App) -> bool {
        self.read(cx).is_dirty(cx)
    }

    fn save_edits(&self, cx: &mut App) -> Task<Result<(), String>> {
        self.update(cx, |this, cx| this.save_edits(cx))
    }
}

impl ViewerVerbs for Entity<ModelView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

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
        Some(self)
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }
    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        let view = self.read(cx);
        match command {
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleAnnotationTool))
                if view.mesh.is_none() =>
            {
                Some("Model has not finished loading".into())
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::DeleteSelectedAnnotation))
                if view.selected.is_none() =>
            {
                Some("Select an annotation first".into())
            }
            Command::Viewer(ViewerCommand::Model3d(Model3dCommand::SaveAnnotationsCopy))
                if view.annotations.is_empty() && view.annotations_saved_json.is_none() =>
            {
                Some("No annotations to save".into())
            }
            _ => None,
        }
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
        if let Some(mesh) = &view.mesh {
            let shows = match view.drawn.renderer {
                Renderer::Storm => "Materials, textures and volumes",
                _ => "Geometry only · no materials",
            };
            rows.push(("Renderer".into(), view.drawn.renderer.label().into()));
            rows.push(("Viewport".into(), shows.into()));
            rows.push((
                "Viewport triangles".into(),
                mesh.triangle_count().to_string(),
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
    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let mut active = Vec::new();
        if self.read(cx).annotation_tool {
            active.push(Command::Viewer(ViewerCommand::Model3d(
                Model3dCommand::ToggleAnnotationTool,
            )));
        }
        Some(crate::toolbar::ToolbarLive {
            active,
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::model3d::DECL)
        })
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
    use omni_core::ViewerKind;

    #[test]
    fn model3d_presets_and_render_controls_share_palette_menu_and_bindings() {
        let model =
            |cmd: &Command| matches!(cmd, Command::Viewer(v) if v.kind()==ViewerKind::Model3d);
        let palette = PALETTE_COMMANDS
            .iter()
            .filter(|s| model(&s.command))
            .collect::<Vec<_>>();
        let rows = crate::viewer_shell::ViewerMenuBuilder::registry(model).build();
        assert_eq!(palette.len(), 23);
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
                // The #457 split/snapshot/handoff verbs and the #458
                // annotation/comparison verbs are palette-only (no default
                // keybindings, like the PDF export rows); every camera and
                // render verb stays shortcut-bound.
                Command::Viewer(ViewerCommand::Model3d(
                    Model3dCommand::ToggleSourceSplit
                    | Model3dCommand::ExportSnapshotPng
                    | Model3dCommand::PreviewOnVisionPro
                    | Model3dCommand::ToggleAnnotationTool
                    | Model3dCommand::ToggleOrbitTarget
                    | Model3dCommand::DeleteSelectedAnnotation
                    | Model3dCommand::SaveAnnotationsCopy
                    | Model3dCommand::CompareWithFile
                    | Model3dCommand::ClearComparison,
                )) => assert!(!bound, "session verbs are palette-only: {}", spec.label),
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
            command_applies(&crate::command_registry::TabQuery::tab(Some(tab)), command)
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
            w.focus(&view.focus_handle(cx), cx);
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
                editor.text(cx),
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
            assert!(!view.read(cx).is_dirty(cx));
            view.update(cx, |this, cx| {
                let editor = this.source_editor.clone().expect("split open");
                editor.set_text("v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n", w, cx);
                assert!(this.is_dirty(cx), "unsaved draft marks tab dirty");
                this.save_source_copy(w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert!(!this.is_dirty(cx), "saved draft copy clears dirty state");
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
            assert_eq!(editor.text(cx), std::str::from_utf8(OBJ).unwrap());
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

#[gpui::test]
fn model3d_compare_and_annotation_sidecar_round_trip(cx: &mut gpui::TestAppContext) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let dir = std::env::temp_dir().join(format!(
        "omni-m3d-compare-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    const OBJ: &[u8] = b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n";
    let path = dir.join("cube.obj");
    std::fs::write(&path, OBJ).unwrap();
    // The comparison target: two triangles spanning twice the bounds.
    let other = dir.join("bigger.obj");
    std::fs::write(
        &other,
        b"v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\nv 2 2 0\nv 3 2 0\nv 2 3 0\nf 4 5 6\n",
    )
    .unwrap();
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
            view.clone()
        })
        .unwrap();
    cx.run_until_parked();
    // Attaching the comparison mesh draws it read-only in the shared
    // camera and reports the bounds deltas once.
    window
        .update(cx, |_, w, cx| {
            let (mesh, format) = crate::model3d::load_mesh(&other).unwrap();
            view.update(cx, |this, cx| {
                this.set_compare(mesh, format!("bigger.obj ({format})"), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            let compare = this.compare.as_ref().expect("comparison attached");
            assert_eq!(compare.name, "bigger.obj (OBJ)");
            assert_eq!(
                (
                    compare.comparison.triangles_a,
                    compare.comparison.triangles_b
                ),
                (1, 2)
            );
            assert_eq!(compare.comparison.max_delta, [2., 2., 0.]);
            assert_eq!(compare.comparison.size_delta, [1., 1., 0.]);
            assert!(this.frame.is_some(), "comparison frame rendered");
        })
        .unwrap();
    // Clear Scene Comparison detaches the mesh again.
    let clear = Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ClearComparison));
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(clear, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            assert!(view.read(cx).compare.is_none());
        })
        .unwrap();
    // The sidecar is the explicit persistence format: writing it beside
    // the asset and reloading restores the pins, and a file change clears
    // the comparison in the same pass.
    let pins = vec![
        Annotation::new(1, [0., 0., 0.], [0., 0., 1.], 1.5, 2),
        Annotation::new(4, [1., 1., 0.], [1., 0., 0.], 2.5, 0),
    ];
    std::fs::write(
        model3d::annotations_sidecar_path(&path),
        annotations_json(&pins),
    )
    .unwrap();
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| this.reload(w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            let this = view.read(cx);
            assert_eq!(this.annotations, pins, "sidecar pins restored");
            assert_eq!(this.next_annotation_id, 5, "new pins never collide");
            assert_eq!(this.selected, None);
            assert!(this.compare.is_none(), "file change clears comparison");
            assert_eq!(
                this.annotations[0].color(),
                omni_core::model3d::ANNOTATION_COLORS[2]
            );
        })
        .unwrap();
    // A hostile sidecar is ignored, not trusted: the pins stay as-is.
    std::fs::write(
        model3d::annotations_sidecar_path(&path),
        b"{\"version\":99,\"annotations\":[]}",
    )
    .unwrap();
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| this.reload(w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            assert_eq!(view.read(cx).annotations.len(), 2);
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn model3d_surface_click_uses_bounds_origin_and_enforces_annotation_limit(
    cx: &mut gpui::TestAppContext,
) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let dir = std::env::temp_dir().join(format!(
        "omni-m3d-origin-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tri.obj");
    std::fs::write(&path, b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n").unwrap();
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
            view.clone()
        })
        .unwrap();
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| {
                this.camera = Camera::new(CameraPreset::Front);
                this.annotation_tool = true;
                this.viewport_bounds = gpui::Bounds::new(
                    gpui::point(px(240.), px(60.)),
                    gpui::size(px(640.), px(640.)),
                );
                // Raw element-local center without origin offset falls outside.
                this.surface_click(gpui::point(px(320.), px(320.)), w, cx);
                assert!(this.annotations.is_empty(), "must subtract bounds.origin");
                assert!(!this.is_dirty(cx));
                // Window-space center (origin + 320, 320) hits the triangle.
                this.surface_click(gpui::point(px(560.), px(380.)), w, cx);
                assert_eq!(this.annotations.len(), 1);
                assert!(this.is_dirty(cx), "placing a pin marks tab dirty");
            });
        })
        .unwrap();
    // Reload with a sidecar must not clobber unsaved annotations.
    let disk_pins = vec![Annotation::new(9, [0., 0., 0.], [0., 0., 1.], 1., 0)];
    std::fs::write(
        model3d::annotations_sidecar_path(&path),
        annotations_json(&disk_pins),
    )
    .unwrap();
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| this.reload(w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |this, cx| {
                assert_eq!(this.annotations.len(), 1);
                assert_eq!(this.annotations[0].id, 1, "unsaved pin preserved on reload");
                // Fill to ANNOTATION_LIMIT and confirm the next click is capped.
                while this.annotations.len() < model3d::ANNOTATION_LIMIT {
                    let id = this.next_annotation_id;
                    this.next_annotation_id += 1;
                    this.annotations
                        .push(Annotation::new(id, [0., 0., 0.], [0., 0., 1.], 1., 0));
                }
                let id_before = this.next_annotation_id;
                // Restore the offset bounds in case the reload re-layout
                // updated them from the headless test window.
                this.viewport_bounds = gpui::Bounds::new(
                    gpui::point(px(240.), px(60.)),
                    gpui::size(px(640.), px(640.)),
                );
                this.surface_click(gpui::point(px(560.), px(380.)), w, cx);
                assert_eq!(this.annotations.len(), model3d::ANNOTATION_LIMIT);
                assert_eq!(this.next_annotation_id, id_before);
                assert!(
                    this.annotation_status
                        .as_deref()
                        .is_some_and(|s| s.contains("Annotation limit")),
                    "{:?}",
                    this.annotation_status
                );
            });
        })
        .unwrap();
    // TabEdits::save_edits persists the sidecar copy and clears dirty state.
    let result = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = result.clone();
    cx.update(|cx| {
        let task = TabEdits::save_edits(&view, cx);
        cx.spawn(async move |_| {
            *slot.lock().unwrap() = Some(task.await);
        })
        .detach();
    });
    cx.run_until_parked();
    assert_eq!(result.lock().unwrap().take(), Some(Ok(())));
    window
        .update(cx, |_, _, cx| {
            assert!(!view.read(cx).is_dirty(cx));
        })
        .unwrap();
    // Existing sidecar was never clobbered; numbered sibling holds the 64 pins.
    let saved_copy = dir.join("tri-annotations-1.json");
    assert_eq!(
        parse_annotations(&std::fs::read(&saved_copy).unwrap())
            .unwrap()
            .len(),
        model3d::ANNOTATION_LIMIT
    );
    assert_eq!(
        parse_annotations(&std::fs::read(model3d::annotations_sidecar_path(&path)).unwrap())
            .unwrap(),
        disk_pins
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(all(test, target_os = "macos"))]
#[gpui::test]
fn model3d_tab_renders_usd_with_scenekit_and_switches_renderers(cx: &mut gpui::TestAppContext) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quad.usda");
    let source = "#usda 1.0\ndef Mesh \"q\" {\n int[] faceVertexCounts = [4]\n int[] faceVertexIndices = [0,1,2,3]\n point3f[] points = [(0,0,0),(1,0,0),(1,1,0),(0,1,0)]\n uniform token subdivisionScheme = \"none\"\n}\n";
    std::fs::write(&path, source).unwrap();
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
        .update(cx, |_, w, cx| {
            let Some(TabView::Model3d(view)) = workspace.read(cx).active_view() else {
                panic!("expected USD viewer")
            };
            let view = view.clone();
            w.focus(&view.focus_handle(cx), cx);
            view
        })
        .unwrap();
    cx.run_until_parked();
    let pixels = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.drawn.note, None);
            assert_eq!(view.mesh.as_ref().unwrap().triangle_count(), 2);
            view.snapshot_frame().expect("a rendered frame")
        })
    };
    let scenekit = pixels(cx);
    assert!(scenekit.pixels().any(|p| p[3] > 0));
    cx.simulate_keystrokes(window.into(), "c");
    cx.run_until_parked();
    assert_ne!(pixels(cx).as_raw(), scenekit.as_raw());
    cx.update(|cx| {
        assert!(matches!(
            view.live_resource(cx),
            Some(Resource::Media {
                state: MediaState::Model3d {
                    renderer: Renderer::Software,
                    ..
                },
                ..
            })
        ));
        assert!(!view.read(cx).exportable_mesh());
    });
    // The manipulator draws on screen only, never into the snapshot.
    let before = pixels(cx);
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |view, cx| {
                view.apply(Model3dCommand::ToggleOrbitTarget, w, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(pixels(cx).as_raw(), before.as_raw());
    cx.update(|cx| {
        assert!(view.read(cx).pick_target);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
    });
}

#[cfg(all(test, target_os = "macos"))]
#[gpui::test]
fn model3d_tab_shows_materialx_and_refines_once_the_camera_rests(cx: &mut gpui::TestAppContext) {
    use crate::{Database, Preferences, Workspace, tab_view::TabView};
    use gpui_component::Root;
    use omni_core::{Session, Store};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("paint.mtlx");
    let source = r#"<materialx version="1.38">
  <standard_surface name="S" type="surfaceshader">
    <input name="base_color" type="color3" value="0.9, 0.02, 0.02" />
  </standard_surface>
  <surfacematerial name="Paint" type="material">
    <input name="surfaceshader" type="surfaceshader" nodename="S" />
  </surfacematerial>
</materialx>"#;
    std::fs::write(&path, source).unwrap();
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
        .update(cx, |_, w, cx| {
            let Some(TabView::Model3d(view)) = workspace.read(cx).active_view() else {
                panic!("expected MaterialX viewer")
            };
            let view = view.clone();
            w.focus(&view.focus_handle(cx), cx);
            view
        })
        .unwrap();
    let state = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.snapshot_frame().is_some());
            // Preview spheres are not the asset's geometry.
            assert!(!view.exportable_mesh());
            (view.drawn.renderer, view.drawn.settled)
        })
    };
    let rest = if Renderer::Storm.available() {
        Renderer::Storm
    } else {
        Renderer::Automatic
    };
    assert_eq!(state(cx), (rest, true));
    let zoom = |cx: &mut gpui::TestAppContext| {
        window
            .update(cx, |_, w, cx| {
                view.update(cx, |view, cx| {
                    view.apply(Model3dCommand::ZoomBy(1.2), w, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
    };
    zoom(cx);
    // SceneKit stands in while the camera moves.
    assert_eq!(state(cx).0, Renderer::Automatic);
    cx.executor().advance_clock(SETTLE * 2);
    cx.run_until_parked();
    assert_eq!(state(cx), (rest, true));
    cx.update(|cx| assert!(!view.read(cx).rendering && !view.read(cx).moving));

    if Renderer::RayTraced.available() {
        cx.simulate_keystrokes(window.into(), "t");
        cx.run_until_parked();
        assert_eq!(state(cx), (Renderer::RayTraced, true));
        zoom(cx);
        assert_eq!(state(cx), (Renderer::RayTraced, false));
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
        assert_eq!(state(cx), (Renderer::RayTraced, true));
    }
    // Reload drops the uploaded scene; closing the tab drops the engine.
    let engine = cx.update(|cx| Arc::downgrade(view.read(cx).engine.as_ref().unwrap()));
    window
        .update(cx, |_, w, cx| {
            view.update(cx, |view, cx| view.reload(w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert!(engine.upgrade().is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
}
