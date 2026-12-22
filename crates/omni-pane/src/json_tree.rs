use super::name;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, FontWeight, Render, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::Button,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
    tree::{TreeItem, TreeState, tree},
};
use omni_core::{MediaState, Resource, json::JsonTree};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Convert a bounded [`JsonTree`] into the tree component's item hierarchy.
/// Truncation is marked in the model itself (a `"…"` child at the cut site),
/// so conversion can never exceed the model's node budget. Containers start
/// expanded so the opened tab shows the structure instead of a single
/// collapsed root row (expansion stays view-local and resets on refresh).
fn tree_items(tree: &JsonTree) -> Vec<TreeItem> {
    fn convert(node: &omni_core::json::JsonTreeNode) -> TreeItem {
        let item = TreeItem::new(node.label.clone(), node.label.clone());
        if node.children.is_empty() {
            item
        } else {
            item.expanded(true)
                .children(node.children.iter().map(convert))
        }
    }
    vec![convert(&tree.root)]
}

/// Read and parse the on-disk file into a bounded [`JsonTree`]. GPUI-free.
/// The input is bounded by the editor's 16 MiB gate (shared via
/// [`omni_core::store::read_text`]), so an over-cap file fails into the
/// error card instead of ballooning RSS on the background thread.
fn load_tree(path: &Path) -> Result<JsonTree, String> {
    let text = omni_core::store::read_text(path).map_err(|e| {
        format!(
            "Could not read file: {}",
            crate::file_watch::short_error(&e.to_string(), "unknown error")
        )
    })?;
    let value = serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
        format!(
            "Invalid JSON: {}",
            crate::file_watch::short_error(&e.to_string(), "invalid input")
        )
    })?;
    Ok(omni_core::json::tree_model(&value))
}

/// Read-only JSON structure viewer: parses the ON-DISK file (a dirty editor
/// buffer reads as stale until saved — intended), renders it with the shared
/// tree component, refreshes when the file changes on disk, and shows the
/// media viewers' inline error card when the on-disk text fails to parse.
/// Expansion state is view-local and resets on every refresh (re-parse).
pub struct JsonTreeView {
    path: PathBuf,
    focus: FocusHandle,
    tree_state: Option<Entity<TreeState>>,
    tree: Option<Arc<JsonTree>>,
    probed: bool,
    error: Option<String>,
    watch: crate::file_watch::FileWatch,
    file_size: u64,
    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
}

impl JsonTreeView {
    pub fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let mut this = Self {
            path,
            focus: cx.focus_handle(),
            tree_state: None,
            tree: None,
            probed: false,
            error: None,
            watch,
            file_size: 0,
            workspace_run: Some(on_command),
        };
        this.reload(window, cx);
        crate::file_watch::poll_loop(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Json {},
        }
    }

    pub(super) fn footer_selection(&self, cx: &gpui::App) -> Option<String> {
        Some(
            self.tree_state
                .as_ref()?
                .read(cx)
                .selected_entry()?
                .item()
                .label
                .to_string(),
        )
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::JsonTree {
            truncated: self.tree.as_ref().map(|t| t.truncated),
            file_size: self.file_size,
            has_size: self.file_size > 0 || self.error.is_none(),
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            ("Format".into(), "JSON".into()),
        ];
        if let Some(tree) = &self.tree {
            rows.push((
                "Truncated".into(),
                if tree.truncated { "yes" } else { "no" }.into(),
            ));
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push(("Size".into(), format!("{} bytes", self.file_size)));
        }
        rows
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.bump();
        let generation = self.watch.generation();
        self.probed = false;
        self.error = None;
        self.tree = None;
        // Expansion state is view-local and resets on every refresh: the
        // re-parsed document may have a different shape, and mapping old
        // expansion onto it is not worth the state.
        self.tree_state = None;

        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            // The stamp comes from the background probe; the completion
            // never stats on the main thread. Both outcomes carry it so a
            // deleted or replaced file settles the watcher like before.
            let stamp = crate::file_watch::Stamp::read(&path);
            let outcome = load_tree(&path);
            (outcome, stamp)
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                let (outcome, stamp) = outcome;
                this.watch.observe(stamp);
                if stamp.exists {
                    this.file_size = stamp.len;
                }
                match outcome {
                    Ok(tree) => {
                        let state = cx.new(|cx| {
                            let mut state = TreeState::new(cx);
                            state.set_items(tree_items(&tree), cx);
                            state
                        });
                        cx.observe(&state, |_, _, cx| cx.notify()).detach();
                        this.tree_state = Some(state);
                        this.tree = Some(Arc::new(tree));
                        this.error = None;
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                    }
                }
                this.probed = true;
                cx.notify();
                let _ = window;
            });
        })
        .detach();
    }

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child("Format: JSON"),
                    )
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        Button::new("json-tree-retry")
                            .small()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                    ),
            )
            .into_any_element()
    }
}

impl crate::file_watch::Watched for JsonTreeView {
    fn watch(&self) -> &crate::file_watch::FileWatch {
        &self.watch
    }
    fn watch_mut(&mut self) -> &mut crate::file_watch::FileWatch {
        &mut self.watch
    }
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reload(w, cx);
    }
}

impl Focusable for JsonTreeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for JsonTreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: gpui::AnyElement = if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed {
            div().size_full().into_any_element()
        } else {
            let model = self.tree.clone().expect("probed without a parsed tree");
            // `column` is the flex-growing child of the definite-height scroll
            // wrapper so the tree component's `size_full` chain resolves to a
            // real height: under an auto-height ancestor the percentage
            // collapses to zero and the tree paints nothing (same seam as the
            // sheet grid and PDF page canvas).
            let mut column = div().w_full().flex().flex_col().flex_1().min_h_0();
            if model.truncated {
                column = column.child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground)
                        .child("Tree truncated: too many nodes to display"),
                );
            }
            if let Some(state) = self.tree_state.clone() {
                column = column.child(
                    div()
                        .id("json-tree-inner")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(tree(&state, |ix, entry, _selected, _w, _cx| {
                            gpui_component::list::ListItem::new(ix)
                                .pl(px(16.) * entry.depth())
                                .child(entry.item().label.clone())
                        })),
                );
            }
            div()
                .id(("json-tree-scroll", self.watch.generation()))
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .p(px(12.))
                .child(column)
                .into_any_element()
        };

        let run_cb = self.workspace_run.clone();
        let context_menu =
            move |mut menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
                // #326: standardized unified external-handoff commands; every
                // item rides the owning tab's dispatch path
                // (activation-before-dispatch) so a background pane's menu
                // acts on its own tab.
                let run_reveal = run_cb.clone();
                let run_open_with = run_cb.clone();
                menu = menu.item(
                    PopupMenuItem::new("Show in Finder").on_click(move |_, w, cx| {
                        if let Some(run) = &run_reveal {
                            run(crate::commands::Command::ShowInFinder, w, cx);
                        }
                    }),
                );
                menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                    if let Some(run) = &run_open_with {
                        run(crate::commands::Command::OpenWith, w, cx);
                    }
                }))
            };

        let surface = div()
            .id("json-tree-viewer-surface")
            .key_context("JsonTreeViewer")
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .child(content);

        div()
            .id("json-tree-viewer-menu")
            .size_full()
            .child(surface.context_menu(context_menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_tree_load_refuses_files_over_the_editor_cap_without_parsing() {
        let dir = std::env::temp_dir().join(format!("omni-json-tree-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.json");
        // One byte past the shared editor gate, filled with bytes that would
        // fail JSON parsing: the cap must refuse the read before any parse,
        // so the load cannot balloon RSS or panic on over-cap input.
        let bytes = vec![b'x'; omni_core::buffers::MAX_EDITABLE_BYTES + 1];
        std::fs::write(&path, &bytes).unwrap();
        let err = load_tree(&path).unwrap_err();
        assert!(err.contains("16 MiB"), "unexpected error: {err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_tree_load_parses_files_at_the_cap_boundary_below() {
        let dir = std::env::temp_dir().join(format!("omni-json-tree-ok-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ok.json");
        std::fs::write(&path, "{\"a\": [1, 2, 3]}").unwrap();
        let tree = load_tree(&path).unwrap();
        assert!(!tree.truncated);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
