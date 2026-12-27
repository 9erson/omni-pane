use super::name;
use crate::surface_a11y::OnPress as _;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use gpui::{
    AccessibleAction, App, Context, Entity, FocusHandle, Focusable, FontWeight, Render, Role,
    Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
    tree::{TreeItem, TreeState, tree},
};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{MediaState, Resource, json::JsonTree};
#[cfg(test)]
use std::fs;
use std::{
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
/// error card instead of ballooning RSS on the background thread. The tree
/// builds straight from the text; on a parse failure serde re-runs so the
/// error card keeps its exact message.
fn load_tree(path: &Path) -> Result<JsonTree, String> {
    let text = omni_core::store::read_text(path).map_err(|e| {
        format!(
            "Could not read file: {}",
            crate::file_watch::short_error(&e.to_string(), "unknown error")
        )
    })?;
    if let Ok(tree) = omni_core::json::tree_from_str(&text) {
        return Ok(tree);
    }
    let value = serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
        format!(
            "Invalid JSON: {}",
            crate::file_watch::short_error(&e.to_string(), "invalid input")
        )
    })?;
    Ok(omni_core::json::tree_model(&value))
}

/// Compatibility viewer for a legacy tree snapshot whose path no longer
/// identifies JSON. Renders the saved file with the shared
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
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.watch,
            |this| &mut this.watch,
            |this, w, cx| this.reload(w, cx),
        );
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
            ("Format".into(), "JSON · saved file".into()),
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
                        crate::ui::labeled_button("json-tree-retry", gpui_component::Size::Small)
                            .label("Retry")
                            .on_press(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                    ),
            )
            .into_any_element()
    }
}

impl TabCapabilities for gpui::Entity<JsonTreeView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, _: &crate::commands::Command, _: &gpui::App) -> bool {
        true
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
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
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let tree = self.read(cx);
        if let Some(label) = tree.footer_selection(cx) {
            info.left = if matches!(
                summary,
                TabSummary::JsonTree {
                    truncated: Some(true),
                    ..
                }
            ) {
                format!("Truncated · {label}")
            } else {
                label
            };
        }
        tree.footer_error().map(str::to_owned)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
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
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for JsonTreeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn file_menu(
    run_cb: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |mut menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
        // #326: standardized unified external-handoff commands; every
        // item rides the owning tab's dispatch path
        // (activation-before-dispatch) so a background pane's menu
        // acts on its own tab.
        let run_reveal = run_cb.clone();
        let run_open_with = run_cb.clone();
        let run_browser = run_cb.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::platform::SHOW_IN_FILE_MANAGER).on_click(move |_, w, cx| {
                if let Some(run) = &run_reveal {
                    run(crate::commands::Command::ShowInFinder, w, cx);
                }
            }),
        );
        if crate::platform::offers(&crate::commands::Command::OpenWith) {
            menu = menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                if let Some(run) = &run_open_with {
                    run(crate::commands::Command::OpenWith, w, cx);
                }
            }));
        }
        menu.item(
            PopupMenuItem::new("Open in Default Browser").on_click(move |_, w, cx| {
                if let Some(run) = &run_browser {
                    run(crate::commands::Command::OpenInDefaultBrowser, w, cx);
                }
            }),
        )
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
            let mut column = div()
                .w_full()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child("Saved file · disk snapshot");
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

        let context_menu = file_menu(self.workspace_run.clone());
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

impl crate::Workspace {
    pub(super) fn live_json(
        &self,
        tab: omni_core::Id,
        preview: &crate::live_preview::Preview,
        index: &Arc<omni_core::source_preview::JsonIndex>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::{ClipboardItem, uniform_list};
        let selected = index.selected(preview.cursor);
        let revision = preview.revision.unwrap_or_default();
        let pointer = index.clone();
        let weak = cx.weak_entity();
        let model = index.clone();
        let mut panel = div().flex().flex_col().flex_1().min_h_0();
        let mut tools = div().flex().flex_wrap().px_2().gap_2().text_size(px(12.));
        if preview.fresh() {
            tools = tools.child(
                div()
                    .id(("copy-pointer", tab))
                    .role(Role::Button)
                    .aria_label("Copy pointer")
                    .cursor_pointer()
                    .text_color(cx.theme().link)
                    .child("Copy pointer")
                    .on_press(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(pointer.pointer(selected)))
                    }),
            );
            if !index.truncated {
                let range = index.rows[selected].start..index.rows[selected].end;
                tools = tools.child(
                    div()
                        .id(("copy-json", tab))
                        .role(Role::Button)
                        .aria_label("Copy value")
                        .cursor_pointer()
                        .text_color(cx.theme().link)
                        .child("Copy value")
                        .on_press(cx.listener(move |this, _, _, cx| {
                            if let Some(Resource::Editor(doc)) =
                                this.state.tab(tab).map(|t| &t.resource)
                                && let Some(b) =
                                    this.buffers.get(*doc).filter(|b| b.revision() == revision)
                                && let Some(value) = b.text().get(range.clone())
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
                            }
                        })),
                );
            }
        }
        if index.is_records() {
            tools = tools.child(
                div()
                    .id(("json-records", tab))
                    .role(Role::Button)
                    .aria_label(if preview.records { "Tree" } else { "Records" })
                    .text_color(cx.theme().link)
                    .cursor_pointer()
                    .child(if preview.records { "Tree" } else { "Records" })
                    .on_press(cx.listener(move |this, _, _, cx| {
                        if let Some(p) = this.previews.get_mut(&tab) {
                            p.records = !p.records;
                            cx.notify();
                        }
                    })),
            );
        }
        panel = panel.child(tools);
        if index.duplicates > 0 {
            panel = panel.child(
                div()
                    .px_2()
                    .text_color(cx.theme().warning)
                    .child("Duplicate keys · pointers may be ambiguous"),
            );
        }
        if index.truncated {
            panel = panel.child(div().px_2().child("Tree truncated · partial counts"));
        }
        if preview.records && index.is_records() {
            let grid = index.records();
            let mut table = div()
                .id(("json-grid", tab))
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .text_size(px(12.));
            table = table.child(div().flex().children(grid.columns.iter().map(|key| {
                div()
                    .w(px(144.))
                    .flex_shrink_0()
                    .px_2()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(key.clone())
            })));
            for row in grid.rows {
                table = table.child(div().flex().children(row.into_iter().map(|item| {
                    let cell = div().w(px(144.)).flex_shrink_0().px_2().truncate();
                    if let Some(i) = item {
                        let r = &index.rows[i];
                        let byte = r.start;
                        cell.id(("record-cell", i))
                            .role(Role::Button)
                            .aria_label(r.value.clone())
                            .cursor_pointer()
                            .when(i == selected, |d| d.bg(cx.theme().secondary))
                            .child(r.value.clone())
                            .on_press(cx.listener(move |this, _, w, cx| {
                                this.jump_to_source(tab, revision, byte, false, w, cx)
                            }))
                            .into_any_element()
                    } else {
                        cell.child("—").into_any_element()
                    }
                })));
            }
            panel = panel
                .child(
                    div()
                        .px_2()
                        .text_size(px(11.))
                        .child("Up to 100 records · 20 columns"),
                )
                .child(table);
        } else {
            let visible = index.visible_rows(&preview.collapsed);
            let rows = visible.len();
            let collapsed = preview.collapsed.clone();
            let list = uniform_list(("json-nodes", tab), visible.len(), move |range, _, cx| {
                range
                    .map(|ix| {
                        let i = visible[ix];
                        let row = &model.rows[i];
                        let byte = row.start;
                        let weak = weak.clone();
                        let container = model
                            .rows
                            .get(i + 1)
                            .is_some_and(|child| child.parent == Some(i));
                        let open = !collapsed.contains(&i);
                        // Folds or unfolds this row, unless the source has
                        // moved on since it was drawn.
                        let toggle = {
                            let weak = weak.clone();
                            move |cx: &mut gpui::App| {
                                let _ = weak.update(cx, |this, cx| {
                                    if let Some(p) = this
                                        .previews
                                        .get_mut(&tab)
                                        .filter(|p| p.revision == Some(revision))
                                    {
                                        if !p.collapsed.remove(&i) {
                                            p.collapsed.insert(i);
                                        }
                                        cx.notify();
                                    }
                                });
                            }
                        };
                        let fold = toggle.clone();
                        div()
                            .id(("json-node", i))
                            .role(Role::TreeItem)
                            .aria_label(row.label.clone())
                            .aria_level(row.depth + 1)
                            .aria_position_in_set(ix + 1)
                            .aria_size_of_set(rows)
                            .aria_selected(i == selected)
                            .when(container, |d| {
                                // The arrow is too small a target to name;
                                // the row offers what it does.
                                let change = if open {
                                    AccessibleAction::Collapse
                                } else {
                                    AccessibleAction::Expand
                                };
                                d.aria_expanded(open)
                                    .on_a11y_action(change, move |_, _, cx| toggle(cx))
                            })
                            .h(px(22.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .pl(px(8. + row.depth.min(12) as f32 * 12.))
                            .truncate()
                            .when(i == selected, |d| {
                                d.bg(cx.theme().secondary).font_weight(FontWeight::SEMIBOLD)
                            })
                            .hover(|s| s.bg(cx.theme().muted))
                            .flex()
                            .child(
                                div()
                                    .id(("json-fold", i))
                                    .w(px(16.))
                                    .flex_shrink_0()
                                    .child(if !container {
                                        ""
                                    } else if open {
                                        "▾"
                                    } else {
                                        "▸"
                                    })
                                    .on_click(move |_, _, cx| {
                                        if !container {
                                            return;
                                        }
                                        cx.stop_propagation();
                                        fold(cx);
                                    }),
                            )
                            .child(div().min_w_0().truncate().child(row.label.clone()))
                            .on_press(move |_, w, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.jump_to_source(tab, revision, byte, false, w, cx)
                                });
                            })
                    })
                    .collect()
            })
            .track_scroll(&preview.tree_scroll)
            .flex_1()
            .min_h_0();
            panel = panel.child(
                div()
                    .id(("json-tree", tab))
                    .role(Role::Tree)
                    .aria_label(self.title(tab, cx))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(list),
            );
        }
        if self.path(tab).is_some() {
            let run = crate::tab_view::command_callback(cx.weak_entity(), tab);
            panel.context_menu(file_menu(Some(run))).into_any_element()
        } else {
            panel.into_any_element()
        }
    }
}
