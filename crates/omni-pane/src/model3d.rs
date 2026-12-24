//! Read-only 3D metadata surface until the native viewport arrives (#456).
use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs},
    viewer_shell::{ViewerMenuBuilder, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{App, Context, Entity, FocusHandle, Focusable, Render, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme, menu::ContextMenuExt};
use omni_core::{
    MediaState, Resource, ViewerKind,
    model3d::{self, Metadata},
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
}

impl ModelView {
    pub(super) fn new(
        path: PathBuf,
        state: MediaState,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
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

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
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
            let result = std::fs::File::open(&path)
                .and_then(|file| file.take(model3d::READ_LIMIT).read_to_end(&mut bytes))
                .map_err(|e| e.to_string())
                .and_then(|_| model3d::inspect(&path, &bytes, stamp.len));
            (stamp, result)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, result) = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.file_size = stamp.len;
                this.shell.load.probed = true;
                match result {
                    Ok(metadata) => {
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
                                "Interactive viewport arrives with #456."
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

impl TabCapabilities for Entity<ModelView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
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
