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
    Render, RenderImage, ScrollDelta, ScrollWheelEvent, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme, menu::ContextMenuExt};
use omni_core::{
    MediaState, Resource, ViewerKind,
    model3d::{self, Camera, CameraPreset, Mesh, Metadata, Renderer},
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct ModelView {
    shell: ViewerShell,
    state: MediaState,
    metadata: Metadata,
    mesh: Option<Arc<Mesh>>,
    frame: Option<Arc<RenderImage>>,
    camera: Camera,
    drag: Option<gpui::Point<gpui::Pixels>>,
    side: f32,
    notice: Option<&'static str>,
    rendering: bool,
    pending: bool,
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
            drag: None,
            side: 640.,
            notice: None,
            rendering: false,
            pending: false,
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
            Ok::<_, &'static str>(crate::viewer::rgba_to_render_image(pixels))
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
                        Ok(image) => {
                            this.frame = Some(image);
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
        self.read(cx).shell.load.error.clone()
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
        assert_eq!(palette.len(), 10);
        for (i, spec) in palette.iter().enumerate() {
            assert!(
                matches!(&rows[i],ViewerMenuEntry::Row(row) if row.command==spec.command && row.label==spec.label)
            );
            assert!(
                CONTEXT_BINDINGS
                    .iter()
                    .any(|(_, cmd, ctx)| *cmd == spec.command && *ctx == KEY_CTX_MODEL3D)
            );
        }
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
