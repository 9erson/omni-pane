use super::{large_file, name};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, FontWeight, Render, Timer, Window, div,
    prelude::*, px,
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
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

type FileStamp = Option<(SystemTime, u64)>;

fn read_stamp(path: &PathBuf) -> FileStamp {
    fs::metadata(path)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())))
}

/// Convert a bounded [`JsonTree`] into the tree component's item hierarchy.
/// Truncation is marked in the model itself (a `"…"` child at the cut site),
/// so conversion can never exceed the model's node budget.
fn tree_items(tree: &JsonTree) -> Vec<TreeItem> {
    fn convert(node: &omni_core::json::JsonTreeNode) -> TreeItem {
        let item = TreeItem::new(node.label.clone(), node.label.clone());
        if node.children.is_empty() {
            item
        } else {
            item.children(node.children.iter().map(convert))
        }
    }
    vec![convert(&tree.root)]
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
    generation: u64,
    observed_stamp: FileStamp,
    file_size: u64,
}

impl JsonTreeView {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            path,
            focus: cx.focus_handle(),
            tree_state: None,
            tree: None,
            probed: false,
            error: None,
            generation: 0,
            observed_stamp: None,
            file_size: 0,
        };
        this.reload(window, cx);
        this.start_watcher(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.observed_stamp = None;
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Json {},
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
        self.generation += 1;
        let generation = self.generation;
        self.probed = false;
        self.error = None;
        self.tree = None;
        // Expansion state is view-local and resets on every refresh: the
        // re-parsed document may have a different shape, and mapping old
        // expansion onto it is not worth the state.
        self.tree_state = None;

        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            fs::read_to_string(&path)
                .map_err(|e| format!("Could not read file: {e}"))
                .and_then(|text| {
                    serde_json::from_str::<serde_json::Value>(&text)
                        .map_err(|e| format!("Invalid JSON: {e}"))
                        .map(|value| omni_core::json::tree_model(&value))
                })
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.observed_stamp = read_stamp(&this.path);
                if let Some((_, size)) = this.observed_stamp {
                    this.file_size = size;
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

    fn start_watcher(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                Timer::after(Duration::from_secs(1)).await;
                let Ok((path, previous)) =
                    weak.update(cx, |this, _| (this.path.clone(), this.observed_stamp))
                else {
                    break;
                };
                let Some(previous) = previous else {
                    continue;
                };
                let disk_path = path.clone();
                let current_stamp = cx
                    .background_executor()
                    .spawn(async move { read_stamp(&disk_path) })
                    .await;
                if current_stamp == Some(previous) {
                    continue;
                }
                let _ = weak.update_in(cx, |this, window, cx| {
                    if this.path == path && this.observed_stamp == Some(previous) {
                        this.observed_stamp = current_stamp;
                        this.reload(window, cx);
                    }
                });
            }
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
            let mut column = div().w_full().flex().flex_col();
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
                        .size_full()
                        .overflow_y_scroll()
                        .child(tree(&state, |ix, entry, _selected, _w, _cx| {
                            gpui_component::list::ListItem::new(ix)
                                .pl(px(16.) * entry.depth())
                                .child(entry.item().label.clone())
                        })),
                );
            }
            div()
                .id(("json-tree-scroll", self.generation))
                .size_full()
                .overflow_y_scroll()
                .p(px(12.))
                .child(column)
                .into_any_element()
        };

        let path_for_menu = self.path.clone();
        let context_menu =
            move |mut menu: PopupMenu, _w: &mut Window, _: &mut Context<PopupMenu>| {
                let reveal_path = path_for_menu.clone();
                menu = menu.item(PopupMenuItem::new("Reveal in Finder").on_click(
                    move |_, _, _| {
                        large_file::reveal_in_finder(&reveal_path);
                    },
                ));
                menu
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
