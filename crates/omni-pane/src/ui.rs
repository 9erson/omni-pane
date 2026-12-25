// Targeted imports (replacing the crate-root glob).
use crate::surface_a11y::OnPress as _;
use std::{path::PathBuf, time::Duration};

use super::commands::Command;
use super::tab_capabilities::TabCapabilities;
use super::{Workspace, commands, drag};
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{
    AccessibleAction, Animation, AnimationExt, AnyElement, App, Bounds, Context, Focusable as _,
    KeyDownEvent, MouseButton, Pixels, Point, Role, SharedString, Size, Window, WindowControlArea,
    canvas, div, ease_out_quint, px, relative, svg,
};
use gpui_base::A11yDisabledExt as _;
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    tooltip::Tooltip,
};
use omni_core::pane_menu::{MenuDescriptor, TriggerRect};
use omni_core::{Id, Layout, Pane, Resource};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The app's plain button: a filled, borderless one. The component library's
/// default is an outlined button.
pub(crate) fn button(id: impl Into<gpui::ElementId>) -> Button {
    Button::new(id).secondary()
}

/// [`button`] at `size` with the side padding the app gives a text label.
pub(crate) fn labeled_button(id: impl Into<gpui::ElementId>, size: gpui_component::Size) -> Button {
    use gpui_component::Size;
    match size {
        Size::XSmall => button(id).with_size(size).px(px(5.)),
        Size::Small => button(id).with_size(size).px(px(13.)),
        // Medium's height, with the larger text only Large has now.
        _ => button(id).with_size(Size::Large).px(px(17.)),
    }
}

/// The GPUI window's underlying NSView, used to reach the host `NSWindow`
/// for native AppKit popup presentation.
pub(crate) fn native_window_view(window: &Window) -> Option<&objc2_app_kit::NSView> {
    use raw_window_handle::RawWindowHandle;
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(app_kit) => unsafe {
            app_kit
                .ns_view
                .as_ptr()
                .cast::<objc2_app_kit::NSView>()
                .as_ref()
        },
        _ => None,
    }
}

/// The state of a checkbox or radio button for assistive technology.
pub(crate) fn toggled(on: bool) -> gpui::accesskit::Toggled {
    if on {
        gpui::accesskit::Toggled::True
    } else {
        gpui::accesskit::Toggled::False
    }
}

/// Text for assistive technology to announce when it appears or changes,
/// where the screen already shows it another way.
pub(crate) fn said(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
    urgent: bool,
) -> LiveRegion {
    let region = LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden();
    if urgent { region.assertive() } else { region }
}

/// A click, also taken from assistive technology. Without its own handler a
/// press is a synthetic click at the element's centre, which a control
/// scrolled out of view never receives.
pub(crate) fn pressable(
    el: gpui::Stateful<gpui::Div>,
    cx: &Context<Workspace>,
    press: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let click = press.clone();
    el.on_click(cx.listener(move |this, _, w, cx| click(this, w, cx)))
        .on_a11y_action(AccessibleAction::Click, on_press(cx, press))
}

/// A press from assistive technology, run on the workspace as a click is.
pub(crate) fn on_press(
    cx: &Context<Workspace>,
    press: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> impl FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static {
    let workspace = cx.weak_entity();
    move |_, w, cx| {
        let _ = workspace.update(cx, |this, cx| press(this, w, cx));
    }
}

impl Workspace {
    /// Animated equalizer bars shown in a tab's label while its audio plays;
    /// the repeated animation proves liveness (a static glyph would not).
    fn render_playing_bars(cx: &App) -> AnyElement {
        let accent = cx.theme().accent;
        div()
            .debug_selector(|| "audio-playing-bars".into())
            .flex()
            .items_end()
            .h(px(12.))
            .w(px(9.))
            .gap(px(1.))
            .with_animation(
                "audio-playing-bars",
                Animation::new(Duration::from_millis(900)).repeat(),
                move |el, delta| {
                    let bar = |offset: f32| {
                        let bounce =
                            0.5 + 0.5 * (2.0 * std::f32::consts::PI * (delta + offset)).sin();
                        div()
                            .w(px(2.))
                            .h(px(3. + 8.0 * bounce))
                            .rounded_full()
                            .bg(accent)
                    };
                    el.child(bar(0.0)).child(bar(0.33)).child(bar(0.66))
                },
            )
            .into_any_element()
    }

    /// Tab label: the plain title. Dirty state is never spelled into the
    /// title (#286) — it lives in the fixed right-edge close slot; pinned
    /// state is likewise a dedicated button, not a `● ` prefix (#253).
    #[cfg(test)]
    fn tab_label(title: &str) -> String {
        title.to_string()
    }

    fn tab_visual(&self, id: Id, cx: &App) -> (IconName, String, bool, bool) {
        let title = self.title(id, cx);
        let dirty = self.dirty(id, cx);
        let pinned = self.state.tabs()[&id].pinned;
        let icon = match &self.state.tabs()[&id].resource {
            _ if let Some(icon) = self.views.get(&id).and_then(|v| v.tab_icon_override()) => icon,
            // Books keep the frame icon, loaded or not (#475).
            Resource::Media {
                state: omni_core::MediaState::Epub {},
                ..
            } => IconName::Frame,
            Resource::Media { .. } => IconName::Eye,
            Resource::Terminal(_) => IconName::SquareTerminal,
            Resource::Browser(_) => IconName::Globe,
            Resource::Directory(_) => IconName::Folder,
            Resource::Editor(doc) if self.state.docs()[doc].path.is_none() => IconName::BookOpen,
            Resource::Editor(_) => IconName::File,
            Resource::File(_) => IconName::Frame,
        };
        (icon, title, pinned, dirty)
    }

    fn render_pane(&self, pane: &Pane, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let dragging_tab = self.drag_target.map(|(id, _)| id);
        let reduce_motion = drag::reduce_motion();
        let gap_slot = self.tab_gap_slot(pane.id, &pane.tabs, cx);
        let scroll = self.tab_scroll_handle(pane.id, cx);
        // Whenever this pane's active tab changed since the last frame (click,
        // ⌃N jump, ⌘⇧T, palette, preview replacement, session restore), scroll
        // the strip minimally so the activated tab is fully in view.
        self.tick_tab_strip_reveal(pane, &scroll, w, cx);
        let probe_scroll = scroll.clone();
        let drag_border = cx.theme().drag_border;
        let drop_target = cx.theme().drop_target;
        let make_gap = |slot: usize| {
            let bar = div().w(px(2.)).h(px(18.)).rounded_full().bg(drag_border);
            let base = div()
                .id(SharedString::from(format!("tab-gap-{}-{}", pane.id, slot)))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(drop_target.opacity(0.35))
                .child(bar);
            if reduce_motion {
                base.w(px(24.)).into_any_element()
            } else {
                base.with_animation(
                    SharedString::from(format!("tab-gap-anim-{}-{}", pane.id, slot)),
                    Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint()),
                    |d, delta| d.w(px(24. * delta)),
                )
                .into_any_element()
            }
        };
        // #288: each tab's live bounds, captured at paint time so the
        // right-click targeting rule resolves the tab under the pointer
        // from fresh strip geometry even after scrolling or re-layout.
        let tab_rect_cells: Rc<RefCell<Vec<(Id, Rc<Cell<Bounds<Pixels>>>)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let mut tabs = Vec::with_capacity(pane.tabs.len() + usize::from(gap_slot.is_some()));
        for (ix, &id) in pane.tabs.iter().enumerate() {
            if gap_slot == Some(ix) {
                tabs.push(make_gap(ix));
            }
            let active = pane.active == id;
            let (icon, title, pinned, dirty) = self.tab_visual(id, cx);
            let is_preview = self.state.tab(id).is_some_and(|t| t.preview);
            // #230/#287: bounded two-layer truncation applies to every tab
            // kind — the display label is derived, the underlying title
            // stays authoritative for rename, Inspector and persistence.
            let formatted_title = omni_core::tab_title::format_tab_title(&title);
            let display_title = formatted_title.display;
            let _title_truncated = formatted_title.truncated;
            let title_tooltip = omni_core::tab_title::tab_title_tooltip(&title).map(|t| {
                let t = t.to_string();
                move |window: &mut Window, cx: &mut App| {
                    Tooltip::new(crate::tooltip::format_tooltip(&t, None)).build(window, cx)
                }
            });
            let is_source = dragging_tab == Some(id);
            let audio_playing = self.is_tab_playing(id, cx);
            let tab_path = active.then(|| self.path(id).cloned()).flatten();
            let editing_tab = self
                .inline_rename
                .as_ref()
                .filter(|r| r.target == crate::RenameTarget::Tab(id))
                .map(|r| r.input.clone());
            let pin_label =
                crate::pane_menu::lifecycle_label(&Command::Pin, Some(&self.state.tabs()[&id]))
                    .unwrap_or("Pin Tab");
            // Paint-time bounds capture for this tab's targeting rect (#288).
            let tab_bounds: Rc<Cell<Bounds<Pixels>>> =
                Rc::new(Cell::new(Bounds::new(Point::default(), Size::default())));
            tab_rect_cells.borrow_mut().push((id, tab_bounds.clone()));
            let bounds_capture = {
                let tab_bounds = tab_bounds.clone();
                canvas(move |bounds, _, _| tab_bounds.set(bounds), |_, _, _, _| {})
            };
            let activate =
                move |this: &mut Workspace, w: &mut Window, cx: &mut Context<Workspace>| {
                    this.activate(id, w, cx)
                };
            let pin = move |this: &mut Workspace, w: &mut Window, cx: &mut Context<Workspace>| {
                this.activate(id, w, cx);
                this.run(Command::Pin, w, cx);
            };
            let close = move |this: &mut Workspace, w: &mut Window, cx: &mut Context<Workspace>| {
                this.activate(id, w, cx);
                this.run(Command::Close, w, cx);
            };
            let tab = div()
                .id(("tab", id))
                .role(Role::Tab)
                .aria_label(omni_core::tab_title::accessible_tab_name(
                    &title,
                    dirty,
                    pinned,
                    is_preview,
                    audio_playing,
                ))
                .aria_selected(active)
                .aria_position_in_set(ix + 1)
                .aria_size_of_set(pane.tabs.len())
                .on_a11y_action(AccessibleAction::Click, on_press(cx, activate))
                .h(px(30.))
                .group("tab")
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .border_r_1()
                .border_color(cx.theme().border)
                // Skip the hover tint on a playing audio tab: the accent
                // background would hide its accent playing indicator.
                .when(dragging_tab.is_none() && !audio_playing, |d| {
                    d.hover(|d| d.bg(cx.theme().accent))
                })
                .when(active, |d| {
                    d.bg(cx.theme().background)
                        .border_b_2()
                        .border_color(cx.theme().border)
                })
                .when(is_source, |d| d.opacity(0.35))
                // #288: paint-only overlay recording this tab's live bounds
                // for the right-click targeting rule (never intercepts input).
                .child(bounds_capture.absolute().inset_0())
                // #287: the read-only preview Eye badge is an isolated
                // non-shrinking span with its own tooltip.
                .child(if matches!(icon, IconName::Eye) {
                    div()
                        .id(("eye-badge", id))
                        .child(Icon::new(icon.clone()).size(px(14.)))
                        .tooltip(|window, cx| {
                            Tooltip::new(crate::tooltip::format_tooltip("Read-only preview", None))
                                .build(window, cx)
                        })
                        .into_any_element()
                } else {
                    Icon::new(icon.clone()).size(px(14.)).into_any_element()
                })
                .child(if let Some(input) = editing_tab {
                    div()
                        .w(px(140.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, w, cx| {
                            if e.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.finish_inline_rename(
                                    crate::files::rename::InlineEditEvent::CancelEsc,
                                    w,
                                    cx,
                                );
                            }
                        }))
                        .child(gpui_component::Sizable::xsmall(
                            gpui_component::input::Input::new(&input).aria_label("Rename"),
                        ))
                        .into_any_element()
                } else {
                    div()
                        .id(("tab-label", id))
                        // #230/#287: 180 px pixel-cap guard for every tab
                        // kind — wide glyphs (CJK, capitals) and scaled
                        // displays can exceed the 28-scalar budget; badges
                        // and slots stay separate non-shrinking siblings.
                        .max_w(px(omni_core::tab_title::TAB_TITLE_MAX_W_PX))
                        .truncate()
                        .when(is_preview, |d| d.italic())
                        .when_some(
                            // #231: eligibility is decided by the pure
                            // seam (truncated or >16 scalars); suppressed
                            // while the tab is in inline rename mode.
                            title_tooltip.clone().filter(|_| editing_tab.is_none()),
                            |d, f| d.tooltip(f),
                        )
                        .child(display_title.clone())
                        .into_any_element()
                })
                .when(audio_playing, |d| d.child(Self::render_playing_bars(cx)))
                .when_some(tab_path, |d, rename_path| {
                    let rename =
                        move |this: &mut Workspace, w: &mut Window, cx: &mut Context<Workspace>| {
                            this.start_inline_rename(
                                crate::RenameTarget::Tab(id),
                                rename_path.clone(),
                                w,
                                cx,
                            );
                        };
                    d.child(
                        div()
                            .id(("rename-tab", id))
                            .role(Role::Button)
                            .aria_label("Rename")
                            .on_a11y_action(AccessibleAction::Click, on_press(cx, rename.clone()))
                            .px_1()
                            // Transparent, not hidden: a hidden element
                            // takes no press from assistive technology.
                            .opacity(0.)
                            .when(dragging_tab.is_none(), |d| {
                                d.group_hover("tab", |d| d.opacity(1.))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child("✎")
                            .tooltip(move |window, cx| {
                                Tooltip::new(crate::tooltip::format_tooltip("Rename", None))
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, w, cx| {
                                cx.stop_propagation();
                                rename(this, w, cx);
                            })),
                    )
                })
                .child(
                    // Right-edge Lucide pin slot (#253): unpinned tabs reveal
                    // the button on tab hover (suppressed during an active
                    // drag, like ✎/×); pinned tabs keep it persistently
                    // visible with subtle accent styling. Dispatch activates
                    // the clicked tab before the unified Pin command so
                    // `state.current()` targets that specific tab.
                    div()
                        .id(("pin", id))
                        .role(Role::Button)
                        .aria_label(commands::tooltip_text(pin_label, Command::Pin, w))
                        .on_a11y_action(AccessibleAction::Click, on_press(cx, pin))
                        .px_1()
                        .when(!pinned, |d| d.opacity(0.))
                        .when(pinned, |d| d.text_color(cx.theme().accent))
                        .when(dragging_tab.is_none(), |d| {
                            d.group_hover("tab", |d| d.opacity(1.))
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(svg().path("icons/pin.svg").size(px(12.)))
                        .tooltip(move |window, cx| {
                            Tooltip::new(crate::tooltip::format_tooltip(
                                pin_label,
                                super::commands::resolved_shortcut(Command::Pin, window).as_deref(),
                            ))
                            .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            pin(this, w, cx);
                        })),
                )
                .child(
                    // Fixed right-edge close slot (#286), Sublime-style. The
                    // pure `close_slot_state` machine decides what shows: a
                    // dirty tab keeps a persistent muted `•` that morphs into
                    // the `×` on tab hover; a clean tab reveals `×` only on
                    // hover (suppressed during an active drag). The glyphs
                    // overlap in one slot via absolute positioning, and hover
                    // toggling is declarative — GPUI group-hover classes, not
                    // stored hover state. Clicking the slot still closes.
                    div()
                        .id(("close", id))
                        .role(Role::Button)
                        .aria_label(commands::tooltip_text("Close Tab", Command::Close, w))
                        .on_a11y_action(AccessibleAction::Click, on_press(cx, close))
                        .relative()
                        .w(px(16.))
                        .flex()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when(dirty, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .flex()
                                    .justify_center()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("•")
                                    .when(dragging_tab.is_none(), |d| {
                                        d.group_hover("tab", |d| d.hidden())
                                    }),
                            )
                        })
                        .child(
                            div()
                                .absolute()
                                .flex()
                                .justify_center()
                                .invisible()
                                .when(dragging_tab.is_none(), |d| {
                                    d.group_hover("tab", |d| d.visible())
                                })
                                .child("×"),
                        )
                        .tooltip(move |window, cx| {
                            Tooltip::new(crate::tooltip::format_tooltip(
                                "Close Tab",
                                super::commands::resolved_shortcut(Command::Close, window)
                                    .as_deref(),
                            ))
                            .build(window, cx)
                        })
                        .on_click(cx.listener(move |this, _, w, cx| {
                            cx.stop_propagation();
                            close(this, w, cx);
                        })),
                )
                // #288: right-click targets the clicked tab — even an
                // inactive one — and presents its context menu through the
                // layered popup presenter without changing pane/tab selection.
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener({
                        let tab_rect_cells = tab_rect_cells.clone();
                        move |this, event: &gpui::MouseDownEvent, w, cx| {
                            cx.stop_propagation();
                            let rects: Vec<crate::tab_menu::TabRect> = tab_rect_cells
                                .borrow()
                                .iter()
                                .map(|(tab_id, cell)| {
                                    let bounds = cell.get();
                                    crate::tab_menu::TabRect {
                                        id: *tab_id,
                                        x: bounds.origin.x.to_f64(),
                                        width: bounds.size.width.to_f64(),
                                    }
                                })
                                .collect();
                            let point_x = event.position.x.to_f64();
                            let Some(target) = crate::tab_menu::resolve_tab_at(&rects, point_x)
                            else {
                                return;
                            };
                            let tab = this.state.tabs()[&target].clone();
                            let file_backed = this.copyable_active_path(target).is_some();
                            let descriptor = crate::tab_menu::build_tab_menu(
                                &tab,
                                target,
                                file_backed,
                                &mut |command, label| {
                                    Some(commands::shortcut_label(label, *command, w))
                                },
                            );
                            let point = omni_core::pane_menu::PointerPoint {
                                x: point_x,
                                y: event.position.y.to_f64(),
                            };
                            present_tab_menu(this, descriptor, point, w, cx);
                        }
                    }),
                )
                // #215: middle-click closes this exact tab through the
                // unified close command — confirmation prompts for unsaved
                // edits and busy terminals, closed-tab stack recording and
                // cascading pane cleanup all live in that path. Isolated so
                // the strip's empty-space handlers never see it.
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.activate(id, w, cx);
                        this.run(Command::CloseTab(id), w, cx);
                    }),
                )
                // #215: double-click promotes a preview tab to permanent in
                // place (`promote_preview` no-ops on permanent and pinned
                // tabs). Stopping propagation keeps the strip's
                // double-click-new-tab gesture from also firing.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, w, cx| {
                        if event.click_count >= 2 {
                            cx.stop_propagation();
                            this.run(Command::PromoteTab(id), w, cx);
                        }
                    }),
                )
                .on_click(cx.listener(move |this, _, w, cx| activate(this, w, cx)));
            tabs.push(self.tab_drag(id, pane.id, display_title, icon, pinned, dirty, tab, cx));
        }
        // Publish this frame's tab bounds for the strip-reveal pass (the same
        // paint-capture cells the right-click targeting rule consumes).
        self.register_tab_frame(pane.id, tab_rect_cells.clone());
        if gap_slot == Some(pane.tabs.len()) {
            tabs.push(make_gap(pane.tabs.len()));
        }
        let content: AnyElement = self
            .views
            .get(&pane.active)
            .map(|view| {
                let source = if let Some(input) = view.as_editor() {
                    // The component's own text size would override the
                    // saved editor font size, so it is set on the input.
                    let size = f32::from(self.settings.font_size);
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .key_context(crate::command_registry::KEY_CTX_EDITOR)
                        .capture_key_down({
                            let tab = pane.active;
                            cx.listener(move |this, event: &KeyDownEvent, w, cx| {
                                if this.auto_pair(tab, &event.keystroke, w, cx) {
                                    cx.stop_propagation();
                                }
                            })
                        })
                        .children(self.find_bar(pane.active, cx))
                        .child(
                            div().flex_1().min_h_0().child(crate::text_input::frame(
                                input,
                                self.editor_indent(pane.active),
                                crate::text_input::editor(
                                    input,
                                    self.settings.line_numbers,
                                    px(size),
                                    cx,
                                )
                                .aria_label(self.title(pane.active, cx))
                                .line_height(px((size * 1.5).round())),
                            )),
                        )
                        // After the editor, so its scroll has settled.
                        .child(
                            gpui::canvas(
                                {
                                    let (tab, workspace) = (pane.active, cx.entity());
                                    move |_, _, cx: &mut App| {
                                        if workspace.read(cx).editor_moved(tab, cx) {
                                            cx.defer(move |cx| {
                                                workspace.update(cx, |this, cx| {
                                                    this.editor_drawn(tab, cx)
                                                });
                                            });
                                        }
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute(),
                        )
                        .into_any_element()
                } else {
                    view.render()
                };
                self.with_preview(pane.active, source, cx)
            })
            .unwrap_or_else(|| div().into_any_element());
        let content = self.with_reading(pane.active, content, cx);
        let pane_id = pane.id;
        let active_tab = pane.active;
        let drop_overlay = self.pane_drop_preview(pane_id, cx).map(|split| {
            let preview = div()
                .absolute()
                .bg(cx.theme().drop_target)
                .border_2()
                .border_color(cx.theme().drag_border)
                .rounded_sm();
            let positioned = match split {
                Some((true, true)) => preview.left_0().top_0().bottom_0().w(relative(0.5)),
                Some((true, false)) => preview.right_0().top_0().bottom_0().w(relative(0.5)),
                Some((false, true)) => preview.top_0().left_0().right_0().h(relative(0.5)),
                Some((false, false)) => preview.bottom_0().left_0().right_0().h(relative(0.5)),
                None => preview.inset_0(),
            };
            if reduce_motion {
                positioned.into_any_element()
            } else {
                let zone = match split {
                    Some((v, b)) => usize::from(v) * 2 + usize::from(b),
                    None => 4,
                };
                let anim_id = SharedString::from(format!("split-preview-{pane_id}-{zone}"));
                positioned
                    .with_animation(
                        anim_id,
                        Animation::new(Duration::from_millis(120)).with_easing(ease_out_quint()),
                        |d, delta| d.opacity(0.35 + 0.65 * delta),
                    )
                    .into_any_element()
            }
        });
        let body = div()
            .id(("pane-content", pane_id))
            .flex_1()
            .min_h_0()
            .text_size(px(self.settings.font_size as f32))
            .child(content)
            .when_some(drop_overlay, |d, overlay| d.child(overlay))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, w, cx| {
                    // A deeper view can consume the click (sheet double-click
                    // preserve-edit, #418): its prevent_default means the
                    // activation — and the tab refocus that rides with it —
                    // must not steal focus back from the view's own editor.
                    if w.default_prevented() {
                        return;
                    }
                    this.activate(active_tab, w, cx)
                }),
            );
        let body = self.pane_drop(pane_id, body, cx);
        // Contextual 28px tab toolbar (issue #254): descriptor built from the
        // active tab's multi-view state; left-aligned tool buttons and the
        // right-aligned neutral segmented Views group dispatch through the
        // unified runner with activation-before-dispatch (per-pane toolbars
        // must activate their own pane's tab first). Hidden entirely for
        // single-view/plain tabs and single-tab Zen, matching the strip rule.
        let toolbar_el = if !self.toolbar_hidden_for_zen(pane.tabs.len()) {
            self.render_tab_toolbar(pane.active, w, cx)
        } else {
            None
        };
        // Both pane-header menus render from shared GPUI-free descriptors
        // (`pane_menu`): the tab-lifecycle `⋯` overflow and the `+ ▾` New
        // Tab dropdown. Each trigger captures its live window-relative
        // bounds at paint time and presents its descriptor through the
        // native AppKit popup presenter on macOS, which layers above
        // embedded browser/terminal child views. On non-macOS platforms the
        // same descriptors are presented as GPU-rendered controlled
        // popovers (`pane_popover`) whose lifecycle notifies the workspace
        // shell's open-popover guard, keeping browser views hidden beneath
        // them. Every selection still dispatches through the unified
        // command runner with the shared activation-before-dispatch rule.
        let trigger_bounds: Rc<Cell<Bounds<Pixels>>> =
            Rc::new(Cell::new(Bounds::new(Point::default(), Size::default())));
        let show_overflow = cx.listener({
            let trigger_bounds = trigger_bounds.clone();
            move |this, _, w, cx| {
                let bounds = trigger_bounds.get();
                let trigger = TriggerRect {
                    x: bounds.origin.x.to_f64(),
                    y: bounds.origin.y.to_f64(),
                    width: bounds.size.width.to_f64(),
                    height: bounds.size.height.to_f64(),
                };
                let active = this.state.tab(active_tab);
                let descriptor =
                    crate::pane_menu::build_pane_menu(active, &mut |command, _label| {
                        commands::resolved_shortcut(*command, w)
                    });
                present_pane_header_menu(this, descriptor, trigger, active_tab, w, cx);
            }
        });
        let new_tab_trigger_bounds: Rc<Cell<Bounds<Pixels>>> =
            Rc::new(Cell::new(Bounds::new(Point::default(), Size::default())));
        let show_new_tab_menu = cx.listener({
            let new_tab_trigger_bounds = new_tab_trigger_bounds.clone();
            move |this, _, w, cx| {
                let bounds = new_tab_trigger_bounds.get();
                let trigger = TriggerRect {
                    x: bounds.origin.x.to_f64(),
                    y: bounds.origin.y.to_f64(),
                    width: bounds.size.width.to_f64(),
                    height: bounds.size.height.to_f64(),
                };
                let descriptor = crate::pane_menu::build_new_tab_menu(&mut |command, _label| {
                    commands::resolved_shortcut(*command, w)
                });
                present_pane_header_menu(this, descriptor, trigger, active_tab, w, cx);
            }
        });
        let strip = self.tab_strip_drop(
            pane.id,
            scroll,
            div()
                .id(("tabs", pane.id))
                .role(Role::TabList)
                .aria_label("Tabs")
                .flex()
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                // #215: double-clicking (or middle-clicking) empty tab-strip
                // space activates this pane and opens a new tab, matching
                // the `+` button and ⌘T. Tab items stop propagation on
                // these gestures, so this fires only on genuinely empty
                // strip space; drag-and-drop and horizontal scrolling are
                // untouched (they never dispatch on these handlers).
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, w, cx| {
                        if event.click_count >= 2 {
                            cx.stop_propagation();
                            this.activate(active_tab, w, cx);
                            this.run(Command::NewTab, w, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.activate(active_tab, w, cx);
                        this.run(Command::NewTab, w, cx);
                    }),
                )
                .children(tabs),
            cx,
        );
        // In Zen a pane holding exactly one tab hides its header row: the
        // single document fills the pane edge to edge. Several tabs keep
        // the header for switching.
        let zen_single_tab = self.zen.is_on() && pane.tabs.len() == 1;
        let mut pane_el = div()
            .id(("pane", pane_id))
            .role(Role::Region)
            .aria_label(self.pane_name(pane_id))
            // A tab with nothing to focus, such as a failed one, leaves the
            // keyboard on the window, which has no node of its own.
            .when(
                pane.active == self.state.current() && !self.preview_only(pane.active),
                |el| el.track_focus(&self.focus),
            )
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0();
        if !zen_single_tab {
            pane_el = pane_el.child(
                div()
                    .flex()
                    .h(px(30.))
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(self.strip_with_viewport_probe(pane.id, probe_scroll, strip, cx))
                    .child(
                        crate::ui::labeled_button(
                            ("new-tab", pane.id),
                            gpui_component::Size::Medium,
                        )
                        .label("+")
                        .accessibility_label(commands::tooltip_text("New Tab", Command::NewTab, w))
                        .tooltip(commands::tooltip_text("New Tab", Command::NewTab, w))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.activate(active_tab, w, cx);
                            this.run(Command::NewTab, w, cx);
                        })),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .child(
                                // Capture the trigger button's live
                                // window-relative bounds at paint time so the
                                // New Tab menu anchors beneath it even after
                                // window resizes or moves.
                                canvas(
                                    {
                                        let new_tab_trigger_bounds = new_tab_trigger_bounds.clone();
                                        move |bounds, _, _| new_tab_trigger_bounds.set(bounds)
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .child(
                                crate::ui::labeled_button(
                                    ("new-tab-menu", pane.id),
                                    gpui_component::Size::Medium,
                                )
                                .label("▾")
                                .accessibility_label("New Tab Menu")
                                .tooltip(crate::tooltip::format_tooltip("New Tab Menu", None))
                                .on_click(show_new_tab_menu),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .child(
                                // Capture the trigger button's live
                                // window-relative bounds at paint time so the
                                // native popup anchors beneath it even after
                                // window resizes or moves.
                                canvas(
                                    {
                                        let trigger_bounds = trigger_bounds.clone();
                                        move |bounds, _, _| trigger_bounds.set(bounds)
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .child(
                                crate::ui::labeled_button(
                                    ("more", pane.id),
                                    gpui_component::Size::Medium,
                                )
                                .label("⋯")
                                .accessibility_label("Tab Actions")
                                .tooltip(crate::tooltip::format_tooltip("Tab Actions", None))
                                .on_click(show_overflow),
                            ),
                    ),
            );
        }
        if let Some(toolbar) = toolbar_el {
            pane_el = pane_el.child(toolbar);
        }
        pane_el = pane_el.child(body);
        if !zen_single_tab && let Some(view) = self.views.get(&pane.active) {
            let active_path = self.path(pane.active).map(|p| p.as_path());
            let buffer = match &self.state.tabs()[&pane.active].resource {
                Resource::Editor(doc) => self.buffers.get(*doc),
                _ => None,
            };
            let info = self
                .previews
                .get(&pane.active)
                .and_then(|p| p.footer(self.dirty(pane.active, cx)));
            // A score document's pages carry their own footer, and in Split
            // their problem button beside the editor's.
            let pages = self.score_view(pane.active).cloned();
            let pages = pages.as_ref().map(|p| p as &dyn TabCapabilities);
            let info = match pages.filter(|_| self.preview_only(pane.active)) {
                Some(pages) => {
                    let mut info = crate::tab_view::viewer_footer(pages, active_path, cx);
                    if self.dirty(pane.active, cx) {
                        info.prepend("Draft");
                    }
                    info
                }
                None => info.unwrap_or_else(|| view.footer_info(active_path, buffer, w, cx)),
            };
            let action = pages
                .unwrap_or_else(|| view.capabilities())
                .footer_action(cx)
                .map(|(label, command)| {
                    let run = crate::tab_view::command_callback(cx.weak_entity(), pane.active);
                    div()
                        .id(("footer-action", pane.id))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .debug_selector(|| "footer-action".into())
                        .flex_none()
                        .cursor_pointer()
                        .text_color(cx.theme().warning)
                        .hover(|s| s.underline())
                        .on_click(move |_, w, cx| run(command, w, cx))
                        .child(label)
                });
            pane_el = pane_el.child(
                div()
                    .id(("footer", pane_id))
                    .role(Role::Region)
                    .aria_label("Footer")
                    .h(px(22.))
                    .flex_shrink_0()
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .bg(cx.theme().muted)
                    .border_t_1()
                    .border_color(cx.theme().border)
                    // Both sides shrink: a long selected filename truncates
                    // instead of pushing the directory path to zero width,
                    // while the path side keeps shrinking first so the
                    // selection details win the space they need.
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(gpui::Text::new("footer-left".into(), info.left.into())),
                            )
                            .children(action),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(gpui::Text::new("footer-right".into(), info.right.into())),
                    ),
            );
        }
        if self.settling_pane(pane_id, cx) && !reduce_motion {
            pane_el
                .with_animation(
                    ("pane-settle", pane_id),
                    Animation::new(Duration::from_millis(drag::TAB_GAP_SETTLE_MS))
                        .with_easing(ease_out_quint()),
                    |d, delta| d.opacity(0.45 + 0.55 * delta),
                )
                .into_any_element()
        } else {
            pane_el.into_any_element()
        }
    }

    /// Reveal the pane's active tab when it changed since the last frame:
    /// scroll the strip minimally (Sublime-style) so the tab is fully in
    /// view — no centering, no movement when it is already visible. A tab
    /// with no painted bounds yet (fresh tab) retries once after the next
    /// paint, then waits for the next activation.
    fn tick_tab_strip_reveal(
        &self,
        pane: &Pane,
        scroll: &gpui::ScrollHandle,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.reveal_pending(pane.id, pane.active) {
            return;
        }
        if self.apply_tab_reveal(pane.id, pane.active, scroll) {
            self.mark_revealed(pane.id, pane.active);
            return;
        }
        if self.reveal_scheduled(pane.id) {
            return;
        }
        self.set_reveal_scheduled(pane.id, true);
        let pane_id = pane.id;
        let tab = pane.active;
        let scroll = scroll.clone();
        let weak = cx.weak_entity();
        w.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.set_reveal_scheduled(pane_id, false);
                if this.apply_tab_reveal(pane_id, tab, &scroll) {
                    this.mark_revealed(pane_id, tab);
                    cx.notify();
                }
            });
        });
    }

    /// Wrap the scrollable strip in a viewport probe that records the strip's
    /// bounds and the scroll offset at the same paint, giving the reveal pass
    /// the geometry it needs. Paint-only; never intercepts input.
    fn strip_with_viewport_probe(
        &self,
        pane: Id,
        scroll: gpui::ScrollHandle,
        strip: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (viewport, paint_x) = self.strip_frame_cells(pane, cx);
        let probe = canvas(
            move |_, _, _| {},
            move |bounds, _, _, _| {
                viewport.set(bounds);
                paint_x.set(scroll.offset().x);
            },
        );
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .child(probe.absolute().inset_0())
            .child(strip)
            .into_any_element()
    }
}

/// Present one pane-header menu descriptor (`⋯` tab-lifecycle overflow or
/// the `+ ▾` New Tab dropdown) through the layered popup presenter: native
/// AppKit popup on macOS, controlled popover elsewhere, then dispatch the
/// selected command through the unified runner with
/// activation-before-dispatch on the triggering pane.
fn present_pane_header_menu(
    _this: &mut Workspace,
    descriptor: MenuDescriptor<crate::commands::Command>,
    trigger: TriggerRect,
    active_tab: Id,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    #[cfg(target_os = "macos")]
    {
        let Some(ns_view) = native_window_view(w) else {
            return;
        };
        let Some(window_ns) = ns_view.window() else {
            return;
        };
        // The popup tracks with no App borrow held (see
        // `native_menu::present_deferred`); the selection forwards through
        // the unified runner with the activation-before-dispatch rule, and
        // dismissals stay clean no-ops with the web page interactive
        // underneath.
        crate::native_menu::present_deferred(
            descriptor,
            omni_core::pane_menu::PopupOrigin::Trigger(trigger),
            window_ns,
            w,
            cx,
            move |this, command, w, cx| {
                if let Some(command) = command {
                    if crate::pane_menu::pane_menu_activates(&command) {
                        this.activate(active_tab, w, cx);
                    }
                    this.run(command, w, cx);
                }
            },
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Open the controlled popover: the shell's open-popover guard hides
        // browser views for the popover's whole lifecycle (open, close,
        // dismissal, teardown).
        let size = w.viewport_size();
        this.pane_menu_popover = Some(crate::pane_popover::PaneMenuPopover::open(
            &descriptor,
            trigger,
            (size.width.to_f64(), size.height.to_f64()),
            |command| command,
        ));
        this.popover_opened(w, cx);
    }
}

/// Present one per-tab context-menu descriptor (#288) at the pointer
/// through the layered popup presenter: native AppKit popup on macOS,
/// controlled popover elsewhere. Unlike pane-header menus, dispatch never
/// activates anything — the entries carry their target tab in the command
/// payload, so pane/tab selection stays untouched.
fn present_tab_menu(
    _this: &mut Workspace,
    descriptor: MenuDescriptor<crate::commands::Command>,
    point: omni_core::pane_menu::PointerPoint,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    #[cfg(target_os = "macos")]
    {
        let Some(ns_view) = native_window_view(w) else {
            return;
        };
        let Some(window_ns) = ns_view.window() else {
            return;
        };
        // The popup must track with no App borrow held (see
        // `native_menu::present_deferred`): a pending PTY pump poll during
        // the tracking loop aborts on `AsyncApp::update_entity` otherwise —
        // the proven tab-menu crash. Dispatch never activates anything; the
        // unified runner takes the selection, or nothing on dismissal.
        crate::native_menu::present_deferred(
            descriptor,
            omni_core::pane_menu::PopupOrigin::Pointer(point),
            window_ns,
            w,
            cx,
            move |this, command, w, cx| {
                if let Some(command) = command {
                    this.run(command, w, cx);
                }
            },
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        let size = w.viewport_size();
        _this.pane_menu_popover = Some(crate::pane_popover::PaneMenuPopover::open_at(
            &descriptor,
            omni_core::pane_menu::PopupOrigin::Pointer(point),
            (size.width.to_f64(), size.height.to_f64()),
            |command| command,
        ));
        _this.popover_opened(w, cx);
    }
}

impl Workspace {
    /// The window is named after its active tab, so windows can be told apart
    /// in the Window menu and by assistive technology.
    fn sync_window_title(&mut self, w: &mut Window, cx: &App) {
        let title = format!("{} — Omni Pane", self.title(self.state.current(), cx));
        if self.window_title != title {
            w.set_window_title(&title);
            self.window_title = title;
        }
    }

    fn is_modal(&self) -> bool {
        self.overlay.is_some() || self.slideshow.active()
    }

    /// Panes have no visible name, so several are numbered in reading order.
    fn pane_name(&self, id: Id) -> String {
        let panes = self.state.layout().panes();
        match panes.iter().position(|pane| pane.id == id) {
            Some(at) if panes.len() > 1 => format!("Pane {} of {}", at + 1, panes.len()),
            _ => "Pane".into(),
        }
    }

    fn render_layout(&self, layout: &Layout, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match layout {
            Layout::Leaf(pane) => self.render_pane(pane, w, cx),
            Layout::Split {
                id,
                vertical,
                ratio,
                first,
                second,
                ..
            } => {
                let first = self.render_layout(first, w, cx);
                let second = self.render_layout(second, w, cx);
                let a = div()
                    .min_w_0()
                    .min_h_0()
                    .when(*vertical, |d| d.w(relative(*ratio)))
                    .when(!*vertical, |d| d.h(relative(*ratio)))
                    .child(first);
                let b = div().flex_1().min_w_0().min_h_0().child(second);
                div()
                    .size_full()
                    .flex()
                    .when(!*vertical, |d| d.flex_col())
                    .child(a)
                    .child(self.divider(*id, *vertical, cx))
                    .child(b)
                    .into_any_element()
            }
        }
    }
}

fn inspector_value_column(
    i: usize,
    role: crate::inspector::MetadataRowRole,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("inspector-meta-value", i))
        .flex_1()
        .min_w_0()
        .when(
            role == crate::inspector::MetadataRowRole::Standard,
            |column| {
                // GPUI's truncate() sets nowrap, which can reuse the unconstrained
                // measurement after flex sizing. Keep width-sensitive layout so the
                // final column width determines the ellipsis.
                column.whitespace_normal().line_clamp(1).text_ellipsis()
            },
        )
}

impl Render for Workspace {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.publish_file_facts(cx);
        self.sync_window_title(w, cx);
        if self.overlay.is_none() && w.is_a11y_active() {
            let tab = self.state.current();
            self.focus_before_overlay = w.focused(cx).map(|focus| (focus, tab));
        }
        self.sync_drag_frame(w, cx);
        self.refresh_previews(cx);
        self.sync_html_surfaces(w, cx);
        self.sync_score_views(w, cx);
        // #658: Mounted Volumes follows the system only while the sidebar shows.
        let explorer_visible = self.state.explorer();
        self.explorer.update(cx, |files, cx| {
            files.set_sidebar_visible(explorer_visible, cx)
        });
        // #325: refresh the native File menu's Open With section only when
        // the resolved target file changed — the planner dedups on the
        // resolved file key, so typing or unrelated updates never rebuild
        // the bar. Empty rows render the submenu disabled.
        let targets_changed = crate::menu_refresh::refresh(&self.resolve_file_targets(w, cx));
        // Only the active window feeds Open Recent, so two windows never
        // take turns rebuilding the bar.
        let recents_changed =
            w.is_window_active() && crate::menu_refresh::refresh_recents(self.state.recents());
        // #459: File > Print follows the active window's active tab.
        let print_changed = w.is_window_active()
            && crate::menu_refresh::refresh_printable(
                crate::print::print_target(self.state.tab(self.state.current())).is_some(),
            );
        // #657: File > Export follows the active window's active tab.
        let exports_changed =
            w.is_window_active() && crate::menu_refresh::refresh_exports(&self.export_rows(w, cx));
        if targets_changed || recents_changed || print_changed || exports_changed {
            crate::commands::refresh_native_menus(cx);
        }
        let layout = if self.zen.is_on() {
            self.render_pane(self.state.active_pane(), w, cx)
        } else {
            self.render_layout(self.state.layout(), w, cx)
        };
        let current = self.state.current();
        // #309: the ephemeral Get Info override binds the Inspector's
        // metadata to the selected item instead of the active tab, without
        // opening it as a tab. Runtime-only; never persisted.
        let inspected = self.inspected.current().map(std::path::Path::to_path_buf);
        // #331: multi-selection summary. The Get Info override wins while
        // it holds two or more paths; otherwise the live selection
        // of the active directory tab (or the Explorer sidebar) drives the
        // card directly.
        let mut selection_rows = Vec::new();
        let summary = if self.state.inspector() && inspected.is_none() {
            let paths = Some(self.multi_selection(cx)).filter(|p| p.len() >= 2);
            paths
                .map(|p| {
                    let (entries, rows) = crate::inspector::summary_entries(&p);
                    selection_rows = rows;
                    entries
                })
                .and_then(|entries| crate::inspector::inspector_multi_summary(&entries))
        } else {
            None
        };
        let mut metadata = Vec::new();
        let mut outline_data = omni_core::source_info::OutlineData::default();
        let mut outline_editor_target: Option<(Id, Id, u64)> = None;
        let mut outline_doc_target: Option<Id> = None;
        let mut folder_stats_card: Option<(crate::files::FolderStats, Option<String>)> = None;
        let mut media = None;
        let mut folder_stats_loading = false;
        if self.state.inspector() && inspected.is_none() && summary.is_none() {
            if let Some(tab) = self.state.tab(current) {
                match &tab.resource {
                    Resource::Editor(id)
                        if self.score_view(current).is_none()
                            && self
                                .views
                                .get(&current)
                                .is_some_and(|v| v.as_editor().is_some()) =>
                    {
                        if let Some(buffer) = self.buffers.get(*id) {
                            let language = self.editor_language(*id);
                            let data = self.source_info.outline(&language, buffer.text());
                            if !data.entries.is_empty() {
                                outline_data = data;
                                outline_editor_target = Some((current, *id, buffer.revision()));
                            }
                        }
                    }
                    _ => {
                        if let Some(crate::tab_view::TabView::Doc(doc_view)) =
                            self.views.get(&current)
                        {
                            let data = doc_view.read(cx).inspector_outline();
                            if !data.entries.is_empty() {
                                outline_data = data;
                                outline_doc_target = Some(current);
                            }
                        }
                        if let Some(score) = self.score_view(current) {
                            outline_data = score.read(cx).inspector_outline();
                        }
                    }
                }
            }
        }
        if self.state.inspector() && self.inspector_sections.metadata {
            if let Some(summary) = &summary {
                metadata = crate::inspector::summary_rows(summary);
                metadata.extend(selection_rows);
            } else {
                let path = inspected.as_ref().or_else(|| self.path(current)).cloned();
                if let Some(path) = &path {
                    metadata = crate::inspector::inspector_file_metadata(path);
                    let git_rows = self.inspector_git_rows(path, cx);
                    if !git_rows.is_empty() {
                        metadata.extend(git_rows);
                    }
                    metadata.extend(self.inspector_kind.detect(path));
                    if let Some(checksum_row) = self.inspector_checksum_row(path, cx) {
                        metadata.push(checksum_row);
                    }
                    if std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
                        if let Some(stats) = self.inspector_folder_stats(path, cx) {
                            folder_stats_card = Some(stats);
                        } else {
                            folder_stats_loading = true;
                        }
                    }
                }
                let view = self.views.get(&current);
                if inspected.is_none()
                    && let Some(view) = view
                {
                    let extra: Vec<_> = view
                        .inspector_metadata(cx)
                        .into_iter()
                        .filter(|(key, _)| key != "Path" && !(path.is_some() && key == "Size"))
                        .collect();
                    metadata.retain(|(key, _)| !extra.iter().any(|(k, _)| k == key));
                    metadata.extend(extra);
                    media = view.inspector_media(w, cx);
                    if let Some(preview) = self.previews.get(&current) {
                        metadata.extend(preview.metadata());
                    }
                    if view.as_editor().is_some()
                        && let Some(pages) = self.score_view(current).cloned()
                    {
                        metadata.extend(pages.inspector_metadata(cx));
                        media = pages.inspector_media(w, cx);
                    }
                    if let Some(files) = view.as_directory() {
                        let files = files.read(cx);
                        let (count, hidden) = files.directory_counts();
                        metadata.push((
                            "Listed".into(),
                            format!("{count} items · {hidden} hidden entries shown"),
                        ));
                        if count > 0 {
                            metadata.push(("Visible kinds".into(), files.visible_kinds()));
                        }
                    }
                    if let Resource::Editor(id) = &self.state.tabs()[&current].resource
                        && let Some(input) = view.as_editor()
                        && let Some(buffer) = self.buffers.get(*id)
                    {
                        use gpui::EntityInputHandler;
                        let pos = input.read(cx).cursor_position();
                        metadata.push((
                            "Cursor".into(),
                            format!("Line {}, column {}", pos.line + 1, pos.character + 1),
                        ));
                        if let Some(range) = input
                            .update(cx, |input, cx| input.selected_text_range(true, w, cx))
                            .map(|s| s.range)
                            .filter(|r| !r.is_empty())
                        {
                            metadata.push((
                                "Selection".into(),
                                format!("{} UTF-16 units", range.len()),
                            ));
                        }
                        let text = buffer.text();
                        let language = self.editor_language(*id);
                        metadata.push(("Language".into(), language.clone()));
                        metadata.push(("Draft size".into(), format!("{} bytes", text.len())));
                        if path.is_some() {
                            metadata.push((
                                "Loaded baseline".into(),
                                format!(
                                    "Revision {} · {} bytes",
                                    buffer.baseline_revision(),
                                    buffer.saved().len()
                                ),
                            ));
                        } else {
                            metadata.push((
                                "Recovery".into(),
                                if text.is_empty() {
                                    "Empty scratch"
                                } else {
                                    "Local session draft"
                                }
                                .into(),
                            ));
                            if omni_core::buffers::json_content_sniffs(
                                &text[..text.floor_char_boundary(text.len().min(4096))],
                            ) {
                                metadata.push(("Possible type".into(), "JSON".into()));
                            }
                        }
                        metadata.extend(self.source_info.rows(&language, text));
                    }
                }
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_size(px(13.))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus)
            .capture_action(cx.listener(|this, _: &gpui_component::input::Undo, w, cx| {
                this.route_editor_history(false, w, cx);
            }))
            .capture_action(cx.listener(|this, _: &gpui_component::input::Redo, w, cx| {
                this.route_editor_history(true, w, cx);
            }))
            .on_action(cx.listener(Self::on_run))
            .on_action(cx.listener(Self::on_run_explicit))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                // Toasts sit at the bottom of the Esc order: they dismiss
                // only when no overlay is open and no editor input holds
                // focus — an editor keeps Esc for its completion popup.
                if event.keystroke.key != "escape" || this.has_overlay() {
                    return;
                }
                let editor_focused = this.views.values().any(|view| {
                    view.as_editor()
                        .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(w))
                });
                if editor_focused {
                    return;
                }
                if this.toasts.dismiss_newest() {
                    cx.notify();
                } else {
                    this.jobs.update(cx, |jobs, cx| jobs.dismiss_newest(cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| {
                    if this.drag_target.is_some() {
                        this.cancel_tab_drag(w, cx);
                    }
                }),
            )
            .child(self.drag_threshold_capture(cx))
            // Everything a dialog covers is one group, hidden from assistive
            // technology while the dialog is open.
            .child(
                div()
                    .id("workspace-content")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(self.is_modal(), |d| {
                        d.role(Role::Group)
                            .aria_label("Behind Dialog")
                            .a11y_synthetic_children(|builder| builder.parent_node().set_hidden())
                    })
            .child(self.title_strip(w, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.state.explorer(), |d| {
                        d.child(
                            div()
                                .id("explorer")
                                .role(Role::Region)
                                .aria_label("Explorer")
                                .w(px(self.state.left()))
                                .child(self.explorer.clone()),
                        )
                        .child(self.sidebar_grip(true, cx))
                    })
                    .child(div().flex_1().min_w_0().child(layout))
                    .when(self.state.inspector(), |d| {
                        let current_id = self.state.current();
                        let active_path_owned = self.path(current_id).cloned();
                        let active_path = active_path_owned.as_deref();
                        // #523: PDF first-page thumbnail (computed via worker
                        // at thumbnail scale and cached in Inspector runtime
                        // state, never touching the tab's page cache).
                        let pdf_entity = match self.views.get(&current_id) {
                            Some(crate::tab_view::TabView::Pdf(pdf)) => Some(pdf.clone()),
                            _ => None,
                        };
                        let pdf_thumb = if self.inspector_sections.preview
                            && inspected.is_none()
                            && summary.is_none()
                            && let Some(path) = active_path_owned.as_deref()
                            && let Some(pdf) = pdf_entity
                        {
                            self.inspector_pdf_thumbnail(path, &pdf, cx)
                        } else {
                            None
                        };
                        let preview = if pdf_thumb.is_some() {
                            pdf_thumb
                        } else {
                            self.views
                                .get(&current_id)
                                .filter(|_| {
                                    self.inspector_sections.preview
                                        && inspected.is_none()
                                        && summary.is_none()
                                })
                                .map(|view| {
                                    // #524: Editor text excerpt card (including
                                    // over-64-KiB buffers, which keep their
                                    // size note inside the excerpt card).
                                    if let Resource::Editor(doc) =
                                        &self.state.tabs()[&current_id].resource
                                        && view.as_editor().is_some()
                                        && let Some(text) = self.buffers.text(*doc)
                                    {
                                        let badge = self.editor_language(*doc);
                                        let excerpt = omni_core::source_info::text_excerpt(
                                            text, 8, 400,
                                        );
                                        let subtitle = if text.len() > 64 * 1024 {
                                            format!(
                                                "{} · > 64 KiB",
                                                omni_core::tab_footer::format_bytes(
                                                    text.len() as u64
                                                )
                                            )
                                        } else {
                                            let lines = text
                                                .lines()
                                                .count()
                                                .max(usize::from(!text.is_empty()));
                                            format!(
                                                "{lines} line{} · {}",
                                                if lines == 1 { "" } else { "s" },
                                                omni_core::tab_footer::format_bytes(
                                                    text.len() as u64
                                                )
                                            )
                                        };
                                        return crate::tab_view::InspectorPreview::TextExcerpt {
                                            badge,
                                            excerpt,
                                            subtitle,
                                        };
                                    }
                                    view.inspector_preview(active_path, cx)
                                })
                        };
                        let preview_el = preview.map(|p| match p {
                            crate::tab_view::InspectorPreview::Image { path, subtitle } => div()
                                .mt_2()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(120.))
                                        .rounded_md()
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().muted)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(gpui::StyledImage::object_fit(
                                            gpui::img(path).w_full().h_full(),
                                            gpui::ObjectFit::Contain,
                                        )),
                                )
                                .when(!subtitle.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(subtitle),
                                    )
                                })
                                .into_any_element(),
                            // Same thumbnail surface as the path variant, but
                            // drawing an already-rasterized image (#378 SVGs).
                            crate::tab_view::InspectorPreview::RenderImage { image, subtitle } => {
                                div()
                                    .mt_2()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(120.))
                                            .rounded_md()
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .bg(cx.theme().muted)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(gpui::StyledImage::object_fit(
                                                gpui::img(image).w_full().h_full(),
                                                gpui::ObjectFit::Contain,
                                            )),
                                    )
                                    .when(!subtitle.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(subtitle),
                                        )
                                    })
                                    .into_any_element()
                            }
                            crate::tab_view::InspectorPreview::TextExcerpt {
                                badge,
                                excerpt,
                                subtitle,
                            } => div()
                                .mt_2()
                                .w_full()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().muted)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(
                                            div()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(cx.theme().popover)
                                                .text_size(px(10.))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .child(badge),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                )
                                .child(
                                    div()
                                        .max_h(px(110.))
                                        .overflow_hidden()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(10.5))
                                        .text_color(if excerpt.is_empty() {
                                            cx.theme().muted_foreground
                                        } else {
                                            cx.theme().foreground
                                        })
                                        .child(if excerpt.is_empty() {
                                            "(empty)".to_owned()
                                        } else {
                                            excerpt
                                        }),
                                )
                                .into_any_element(),
                            crate::tab_view::InspectorPreview::Card {
                                icon,
                                badge,
                                subtitle,
                            } => div()
                                .mt_2()
                                .w_full()
                                .h(px(88.))
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().muted)
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .child(Icon::new(icon).size(px(22.)))
                                .child(div().text_size(px(12.)).child(badge))
                                .when(!subtitle.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(cx.theme().muted_foreground)
                                            .max_w_full()
                                            .truncate()
                                            .child(subtitle),
                                    )
                                })
                                .into_any_element(),
                        });
                        let inspector_path = self.path(current_id).cloned();
                        let editing_inspector = self
                            .inline_rename
                            .as_ref()
                            .filter(|r| r.target == crate::RenameTarget::Inspector(current_id))
                            .map(|r| r.input.clone());
                        // Tab-aware transforms descriptor: the same registry
                        // guards the palette uses, so Inspector buttons and
                        // ⌘K always offer the same verbs for this tab.
                        let tab = self.state.tab(current_id);
                        // #309/#331: while a Get Info override (or a live
                        // multi-selection summary) binds the Inspector,
                        // transform verbs (active-tab scoped) hide;
                        // metadata-only display.
                        let transforms_tab = if inspected.is_some()
                            || summary.is_some()
                            || self.views.get(&current_id).is_some_and(|v| v.is_large())
                        {
                            None
                        } else {
                            tab
                        };
                        let (sniffed_json_language, pathed_json_language) =
                            match tab.map(|t| &t.resource) {
                                Some(Resource::Editor(doc)) => self.json_gate_languages(*doc),
                                _ => (String::new(), String::new()),
                            };
                        let image = match self.views.get(&current_id) {
                            Some(crate::tab_view::TabView::Image(view))
                                if transforms_tab.is_some() =>
                            {
                                Some(view.read(cx))
                            }
                            _ => None,
                        };
                        let transforms = crate::inspector::inspector_rows(
                            transforms_tab,
                            Some(sniffed_json_language.as_str()),
                            Some(pathed_json_language.as_str()),
                            active_path,
                            image,
                        );
                        let transforms = self.inspector_actions(transforms, w, cx);
                        // #624: a multi-selection replaces single-target
                        // transforms with the batch verbs that apply to it.
                        let transforms = match &summary {
                            Some(_) => self.batch_transforms(cx),
                            None => {
                                // #641: a row picked in a directory tab.
                                let picked = inspected.is_none()
                                    && self
                                        .views
                                        .get(&current)
                                        .and_then(|v| v.as_directory())
                                        .is_some_and(|f| !f.read(cx).selected_paths().is_empty());
                                let mut rows = transforms;
                                rows.extend(picked.then_some((
                                    "Create Archive…",
                                    crate::commands::Command::CreateArchive,
                                )));
                                rows
                            }
                        };
                        // #626: presets follow their own subject, hidden
                        // while Get Info binds the card to another file.
                        let preset_rows = if inspected.is_some() {
                            Vec::new()
                        } else {
                            self.preset_rows(cx)
                        };
                        let sections = self.inspector_sections;
                        let title_el = if let Some(current_summary) = &summary {
                            // #331: the dedicated summary card replaces the
                            // title and its inline rename control while a
                            // multi-selection drives the Inspector.
                            div()
                                .mt_2()
                                .w_full()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().muted)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .child(current_summary.heading()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(cx.theme().muted_foreground)
                                        .child(current_summary.breakdown()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(cx.theme().muted_foreground)
                                        .child(current_summary.total_label()),
                                )
                                .into_any_element()
                        } else if let Some(target) = &inspected {
                            div()
                                .mt_2()
                                .child(
                                    target
                                        .file_name()
                                        .unwrap_or(target.as_os_str())
                                        .to_string_lossy()
                                        .into_owned(),
                                )
                                .into_any_element()
                        } else if let Some(input) = editing_inspector {
                            div()
                                .mt_2()
                                .on_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, w, cx| {
                                    if e.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.finish_inline_rename(
                                            crate::files::rename::InlineEditEvent::CancelEsc,
                                            w,
                                            cx,
                                        );
                                    }
                                }))
                                .child(gpui_component::Sizable::xsmall(
                                    gpui_component::input::Input::new(&input).aria_label("Rename"),
                                ))
                                .into_any_element()
                        } else {
                            div()
                                .mt_2()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(self.title(current_id, cx)),
                                )
                                .when_some(inspector_path, |d, rename_path| {
                                    d.child(
                                        div()
                                            .id("rename-inspector")
                                            .role(Role::Button)
                                            .aria_label("Rename")
                                            .px_1()
                                            .cursor_pointer()
                                            .child("✎")
                                            .tooltip(move |window, cx| {
                                                Tooltip::new(crate::tooltip::format_tooltip(
                                                    "Rename", None,
                                                ))
                                                .build(window, cx)
                                            })
                                            .on_press(cx.listener(move |this, _, w, cx| {
                                                this.start_inline_rename(
                                                    crate::RenameTarget::Inspector(current_id),
                                                    rename_path.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .into_any_element()
                        };
                        let quick_actions = crate::inspector::quick_actions_state(
                            inspected.as_deref(),
                            active_path,
                            summary.is_some(),
                        );
                        let target_strip =
                            (self.inspected.has_chrome() && summary.is_none()).then(|| {
                                let pinned = self.inspected.is_pinned();
                                let current_target = inspected.clone();
                                let history = self.inspected.history().to_vec();
                                div()
                                    .mt_2()
                                    .p_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().muted)
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .when_some(current_target.clone(), |d, target| {
                                        let label = target
                                            .file_name()
                                            .unwrap_or(target.as_os_str())
                                            .to_string_lossy()
                                            .into_owned();
                                        d.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(px(12.))
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .id("inspector-target-pin")
                                                        .role(Role::Button)
                                                        .aria_label(if pinned {
                                                            "Pinned"
                                                        } else {
                                                            "Pin"
                                                        })
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(cx.theme().border)
                                                        .bg(if pinned {
                                                            cx.theme().primary
                                                        } else {
                                                            cx.theme().popover
                                                        })
                                                        .text_color(if pinned {
                                                            cx.theme().primary_foreground
                                                        } else {
                                                            cx.theme().foreground
                                                        })
                                                        .text_size(px(11.))
                                                        .cursor_pointer()
                                                        .child(if pinned {
                                                            "Pinned"
                                                        } else {
                                                            "Pin"
                                                        })
                                                        .on_press(cx.listener(|this, _, _, cx| {
                                                            this.toggle_inspected_pin(cx);
                                                        })),
                                                )
                                                .child(
                                                    div()
                                                        .id("inspector-target-clear")
                                                        .role(Role::Button)
                                                        .aria_label("Clear")
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(cx.theme().border)
                                                        .bg(cx.theme().popover)
                                                        .text_size(px(11.))
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(cx.theme().muted))
                                                        .child("Clear")
                                                        .on_press(cx.listener(|this, _, _, cx| {
                                                            this.clear_inspected(cx);
                                                        })),
                                                ),
                                        )
                                    })
                                    .when(!history.is_empty(), |d| {
                                        d.child(div().flex().flex_wrap().gap_1().children(
                                            history.into_iter().enumerate().map(|(i, path)| {
                                                let active = current_target.as_ref() == Some(&path);
                                                let label = path
                                                    .file_name()
                                                    .unwrap_or(path.as_os_str())
                                                    .to_string_lossy()
                                                    .into_owned();
                                                div()
                                                    .id(("inspector-history", i))
                                                    .role(Role::Button)
                                                    .aria_label(label.clone())
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .border_1()
                                                    .border_color(cx.theme().border)
                                                    .bg(if active {
                                                        cx.theme().accent
                                                    } else {
                                                        cx.theme().popover
                                                    })
                                                    .text_size(px(11.))
                                                    .max_w(px(120.))
                                                    .truncate()
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(cx.theme().accent))
                                                    .child(label)
                                                    .on_press(cx.listener(move |this, _, _, cx| {
                                                        this.bind_inspected(path.clone(), cx);
                                                    }))
                                            }),
                                        ))
                                    })
                            });
                        let quick_actions_el = quick_actions.map(|qa| {
                            let target = qa.target;
                            let enabled = qa.enabled;
                            let button =
                                |id: &'static str,
                                 label: &'static str,
                                 cmd: Command,
                                 target: PathBuf| {
                                    let mut el = div()
                                        .id(id)
                                        .role(Role::Button)
                                        .aria_label(label)
                                        .flex_1()
                                        .px_0p5()
                                        .py_1()
                                        .rounded_sm()
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .bg(cx.theme().popover)
                                        .text_size(px(11.))
                                        .text_center()
                                        .truncate()
                                        .child(label);
                                    if enabled {
                                        el = el
                                            .cursor_pointer()
                                            .hover(|s| s.bg(cx.theme().muted))
                                            .on_press(cx.listener(move |this, _, w, cx| {
                                                this.run_with_targets(
                                                    cmd,
                                                    Some(vec![target.clone()]),
                                                    w,
                                                    cx,
                                                );
                                            }));
                                    } else {
                                        el = el.opacity(0.45);
                                    }
                                    el.a11y_disabled(!enabled)
                                };
                            div()
                                .mt_2()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(button(
                                    "inspector-action-finder",
                                    "Finder",
                                    Command::ShowInFinder,
                                    target.clone(),
                                ))
                                .child(button(
                                    "inspector-action-quick-look",
                                    "Quick Look",
                                    Command::QuickLook,
                                    target.clone(),
                                ))
                                .child(button(
                                    "inspector-action-trash",
                                    "Trash",
                                    Command::DeleteFile,
                                    target,
                                ))
                        });
                        d.child(self.sidebar_grip(false, cx)).child(
                            div()
                                .id("inspector-scroll")
                                .role(Role::Region)
                                .aria_label("Inspector")
                                .h_full()
                                .overflow_y_scroll()
                                .w(px(self.state.right()))
                                .p_3()
                                .child(
                                    div()
                                        .id("inspector-title")
                                        .role(Role::Heading)
                                        .aria_label("Inspector")
                                        .aria_level(1)
                                        .child("Inspector"),
                                )
                                .children(target_strip)
                                .children(quick_actions_el)
                                // Preview section: typed preview card plus the
                                // inline-renamable tab title.
                                .child(self.inspector_section_header(
                                    "preview",
                                    "Preview",
                                    sections.preview,
                                    crate::inspector::InspectorSection::Preview,
                                    cx,
                                ))
                                .when(sections.preview, |d| d.children(preview_el).child(title_el))
                                // #520/#521/#522: Outline section — hidden
                                // completely when the active tab has no
                                // outline entries.
                                .when(!outline_data.entries.is_empty(), |d| {
                                    let truncated = outline_data.truncated;
                                    d.child(self.inspector_section_header(
                                        "outline",
                                        "Outline",
                                        sections.outline,
                                        crate::inspector::InspectorSection::Outline,
                                        cx,
                                    ))
                                    .when(sections.outline, |d| {
                                        d.children(outline_data.entries.into_iter().enumerate().map(
                                            |(i, entry)| {
                                                let indent =
                                                    f32::from(entry.level.saturating_sub(1)) * 10.0;
                                                let editor_target = outline_editor_target;
                                                let doc_target = outline_doc_target;
                                                let byte_offset = entry.byte_offset;
                                                let line = entry.line;
                                                div()
                                                    .id(("inspector-outline", i))
                                                    .role(Role::Button)
                                                    .aria_label(entry.label.clone())
                                                    .mt_0p5()
                                                    .pl(px(4.0 + indent))
                                                    .pr_1()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_size(px(12.))
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(cx.theme().muted))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(entry.label),
                                                    )
                                                    .when(editor_target.is_some(), |d| {
                                                        d.child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .text_size(px(10.))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child(line.to_string()),
                                                        )
                                                    })
                                                    .on_press(cx.listener(
                                                        move |this, _, w, cx| {
                                                            if let Some((tab, doc, rev)) =
                                                                editor_target
                                                            {
                                                                this.jump_to_editor_outline(
                                                                    tab,
                                                                    doc,
                                                                    rev,
                                                                    byte_offset,
                                                                    w,
                                                                    cx,
                                                                );
                                                            } else if let Some(tab) = doc_target {
                                                                this.jump_to_doc_outline(
                                                                    tab,
                                                                    byte_offset,
                                                                    w,
                                                                    cx,
                                                                );
                                                            } else {
                                                                // A score's entries hold measures.
                                                                this.run(
                                                                    crate::score::show_measure(
                                                                        byte_offset,
                                                                    ),
                                                                    w,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                            },
                                        ))
                                        .when(truncated, |d| {
                                            d.child(
                                                div()
                                                    .mt_1()
                                                    .px_1()
                                                    .text_size(px(11.))
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(
                                                        omni_core::source_info::OUTLINE_LIMIT_MARKER,
                                                    ),
                                            )
                                        })
                                    })
                                })
                                // Transforms section: rendered only when the
                                // descriptor offers at least one verb; buttons
                                // dispatch through the unified command runner.
                                .when(!transforms.is_empty() || !preset_rows.is_empty(), |d| {
                                    d.child(self.inspector_section_header(
                                        "transforms",
                                        "Transforms",
                                        sections.transforms,
                                        crate::inspector::InspectorSection::Transforms,
                                        cx,
                                    ))
                                    .when(
                                        sections.transforms,
                                        |d| {
                                            d.children(
                                                transforms
                                                    .into_iter()
                                                    .map(|(label, command)| {
                                                        (label.to_owned(), command)
                                                    })
                                                    .chain(preset_rows)
                                                    .map(|(label, command)| {
                                                        div()
                                                        .id(SharedString::from(format!(
                                                            "inspector-transform-{label}"
                                                        )))
                                                        .debug_selector({
                                                                let label = label.clone();
                                                                move || format!("inspector-transform-{label}")
                                                            })
                                                            .role(Role::Button)
                                                            .aria_label(label.clone())
                                                            .mt_1()
                                                        .px_2()
                                                        .py_1()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(cx.theme().border)
                                                        .bg(cx.theme().popover)
                                                        .text_size(px(12.))
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(cx.theme().muted))
                                                        .child(label)
                                                        .map(|el| {
 pressable(el, cx, move |this, w, cx| {
 this.run(command, w, cx)
 })
 })
                                                }),
                                            )
                                        },
                                    )
                                })
                                // Metadata section: existing key-value rows.
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .items_end()
                                        .child(self.inspector_section_header(
                                            "metadata",
                                            "Metadata",
                                            sections.metadata,
                                            crate::inspector::InspectorSection::Metadata,
                                            cx,
                                        ))
                                        // #650: edit the metadata of the file shown.
                                        .children(
                                            inspected
                                                .as_ref()
                                                .or_else(|| self.path(current))
                                                .filter(|p| {
                                                    summary.is_none()
                                                        && p.is_file()
                                                        && omni_core::metadata_io::EditTarget::of(p)
                                                            .is_some()
                                                })
                                                .cloned()
                                                .map(|path| {
                                                    div()
                                                        .id("inspector-edit-metadata")
                                                    .role(Role::Button)
                                                    .aria_label("Edit…")
                                                        .text_size(px(11.))
                                                        .cursor_pointer()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("Edit…")
                                                        .on_press(cx.listener(
                                                            move |this, _, w, cx| {
                                                                this.run_with_targets(
                                                                    crate::commands::Command::EditMetadata,
                                                                    Some(vec![path.clone()]),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                }),
                                        )
                                        // #644: the report of the file shown.
                                        .children(
                                            inspected
                                                .as_ref()
                                                .or_else(|| self.path(current))
                                                .filter(|p| summary.is_none() && p.is_file())
                                                .cloned()
                                                .map(|path| {
                                                    div()
                                                        .id("inspector-export-metadata")
                                                    .role(Role::Button)
                                                    .aria_label("Export JSON…")
                                                        .text_size(px(11.))
                                                        .cursor_pointer()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("Export JSON…")
                                                        .on_press(cx.listener(
                                                            move |this, _, w, cx| {
                                                                this.run_with_targets(
                                                                    crate::commands::Command::ExportMetadata,
                                                                    Some(vec![path.clone()]),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                }),
                                        ),
                                )
                                .when(sections.metadata, |d| {
                                    let folder_card = if let Some((stats, count)) =
                                        folder_stats_card
                                    {
                                        let total_str = stats.total.format();
                                        let items_str =
                                            count.unwrap_or_else(|| "0".to_owned());
                                        Some(
                                            div()
                                                .mt_2()
                                                .p_2()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .bg(cx.theme().muted)
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child("Folder Statistics"),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .justify_between()
                                                        .text_size(px(12.))
                                                        .child("Total size")
                                                        .child(total_str),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .justify_between()
                                                        .text_size(px(12.))
                                                        .child("Items")
                                                        .child(items_str),
                                                )
                                                .when(!stats.largest_children.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .mt_1()
                                                            .text_size(px(11.))
                                                            .text_color(
                                                                cx.theme().muted_foreground,
                                                            )
                                                            .child("Largest children"),
                                                    )
                                                    .children(
                                                        stats.largest_children.into_iter().map(
                                                            |(name, sz)| {
                                                                div()
                                                                    .flex()
                                                                    .justify_between()
                                                                    .gap_2()
                                                                    .text_size(px(11.))
                                                                    .child(
                                                                        div()
                                                                            .flex_1()
                                                                            .min_w_0()
                                                                            .truncate()
                                                                            .child(name),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .flex_shrink_0()
                                                                            .text_color(
                                                                                cx.theme()
                                                                                    .muted_foreground,
                                                                            )
                                                                            .child(sz.format()),
                                                                    )
                                                            },
                                                        ),
                                                    )
                                                })
                                                .into_any_element(),
                                        )
                                    } else if folder_stats_loading {
                                        Some(
                                            div()
                                                .mt_2()
                                                .p_2()
                                                .rounded_md()
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .bg(cx.theme().muted)
                                                .text_size(px(11.))
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Folder Statistics · Calculating…")
                                                .into_any_element(),
                                        )
                                    } else {
                                        None
                                    };
                                    // #399: every row resolves its anatomy
                                    // through the pure descriptor at this
                                    // single builder site, so no Inspector
                                    // surface can drift. Heading rows keep
                                    // their pre-#399 stacked style.
                                    let workspace = cx.weak_entity();
                                    let media = media.map(|media| {
                                        crate::media_inspector::render(
                                            media,
                                            move |command, window, cx| {
                                                let _ = workspace.update(cx, |this, cx| {
                                                    this.run(command, window, cx)
                                                });
                                            },
                                            cx,
                                        )
                                    });
                                    d.children(folder_card).children(media).children(metadata.into_iter().enumerate().map(
                                        |(i, (label, value))| {
                                            let style = crate::inspector::metadata_row_style(
                                                &label, &value,
                                            );
                                            if style.role
                                                == crate::inspector::MetadataRowRole::Heading
                                            {
                                                return div()
                                                    .id(("inspector-meta-heading", i))
                                                    .role(Role::Heading)
                                                    .aria_label(format!("{label}: {value}"))
                                                    .aria_level(3)
                                                    .mt_2()
                                                    .flex()
                                                    .flex_col()
                                                    .child(label)
                                                    .child(value)
                                                    .into_any_element();
                                            }
                                            let mut label_el = div();
                                            if style.label_truncates {
                                                label_el = label_el
                                                    .w(px(
                                                        crate::inspector::METADATA_LABEL_COLUMN_PX,
                                                    ))
                                                    .flex_shrink_0()
                                                    .truncate();
                                            }
                                            if style.label_class
                                                == crate::inspector::MetadataTextClass::QuietMeta
                                            {
                                                label_el = label_el
                                                    .text_size(px(11.))
                                                    .text_color(cx.theme().muted_foreground);
                                            }
                                            let mut value_el = inspector_value_column(i, style.role);
                                            if style.copyable {
                                                let click_label = label.clone();
                                                let click_value = value.clone();
                                                value_el = value_el
                                                    .role(Role::Button)
                                                    .aria_label(format!(
                                                        "{label}: {value}, copyable"
                                                    ))
                                                    .cursor_pointer()
                                                    .hover(|s| s.text_color(cx.theme().primary))
                                                    .map(|el| {
                                                        pressable(el, cx, move |this, _, cx| {
                                                            this.copy_inspector_metadata(
                                                                &click_label,
                                                                &click_value,
                                                                cx,
                                                            );
                                                        })
                                                    });
                                            } else {
                                                value_el = value_el
                                                    .role(Role::Label)
                                                    .aria_value(format!("{label}: {value}"));
                                            }
                                            if style.role == crate::inspector::MetadataRowRole::Standard {
                                                // GPUI stores the post-ellipsis text in the layout.
                                                // Read it on hover, after flex sizing and font shaping.
                                                let full = SharedString::from(value);
                                                let text = gpui::StyledText::new(full.clone());
                                                let layout = text.layout().clone();
                                                value_el = value_el.child(
                                                    gpui::InteractiveText::new(("inspector-meta-text", i), text)
                                                        .tooltip(move |_, w, cx| {
                                                            style.value_tooltip(&full, &layout.text())
                                                                .map(|tip| Tooltip::new(tip.to_owned()).build(w, cx))
                                                        }),
                                                );
                                            } else {
                                                value_el = value_el.child(value);
                                            }
                                            div()
                                                .mt_2()
                                                .flex()
                                                .min_w_0()
                                                .gap_2()
                                                .child(label_el.child(label))
                                                .child(value_el)
                                                .into_any_element()
                                        },
                                    ))
                                }),
                        )
                    }),
            )
            )
            .child(self.toast_pills(cx))
            .children(self.job_announcements(w, cx))
            // #462: the slideshow sits above the panes and beneath the
            // palette, so ⌘K still works mid-show.
            .children(self.slideshow_overlay(w, cx))
            .child(self.render_overlay(w, cx))
            // The controlled pane-menu popover (non-macOS) renders last, above
            // every overlay sibling; its guard keeps browsers hidden beneath it.
            .child(crate::pane_popover::render_if_open(self, cx))
    }
}

impl Workspace {
    /// Whether the toolbar is hidden in Zen mode: only a pane holding
    /// exactly one tab hides it (same rule as the tab strip), multi-tab
    /// Zen keeps it.
    pub(super) fn toolbar_hidden_for_zen(&self, tab_count: usize) -> bool {
        self.zen.is_on() && tab_count == 1
    }

    /// The GPUI-free toolbar descriptor for a tab: `None` on single-view /
    /// plain tabs. Markdown source mode is an Editor tab with markdown
    /// identity, classified here from the tab path.
    pub(super) fn tab_toolbar_descriptor(
        &self,
        tab: Id,
        cx: &App,
    ) -> Option<omni_core::tab_toolbar::TabToolbar> {
        use omni_core::tab_toolbar::{ToolbarViewKind, build_tab_toolbar};
        if self
            .views
            .get(&tab)
            .is_some_and(|view| view.is_large() || view.is_error())
        {
            return None;
        }
        let (kind, edit_mode, dirty) =
            match self.views.get(&tab).and_then(|view| view.toolbar_state(cx)) {
                Some(state) => state,
                None => {
                    let is_editor = matches!(
                        self.state.tab(tab).map(|t| &t.resource),
                        Some(Resource::Editor(_))
                    );
                    let path = self.path(tab);
                    let markdown_source = is_editor
                        && path.is_some_and(|p| {
                            omni_core::viewer::markdown_format_from_extension(p).is_some()
                        });
                    // Other editor tabs: Python scripts (`.py`) derive the
                    // Run item directly from the current path — untitled
                    // scratchpads gain it on Save As, `.pyi` stubs and plain
                    // editors stay chrome-free (issue #340).
                    let html_source =
                        is_editor && path.is_some_and(|p| omni_core::viewer::is_html_path(p));
                    if let Some((preview, split)) = self.score_mode(tab) {
                        let dirty = self.dirty(tab, cx);
                        return Some(
                            build_tab_toolbar(ToolbarViewKind::Score, dirty || !preview, dirty)
                                .view_mode(preview, split),
                        );
                    }
                    if is_editor && !markdown_source && !html_source {
                        if let Some(toolbar) = omni_core::tab_toolbar::python_editor_run_toolbar(
                            path.map(|p| p.as_path()),
                        ) {
                            return Some(toolbar);
                        }
                        // JSON editors (issue #256): a `.json` path is the
                        // truth for file-backed tabs; an untitled scratchpad
                        // qualifies when its buffer content sniffs as JSON.
                        // Re-derived every render, so Save As to a `.json`
                        // name (or retyping a scratchpad) updates live.
                        let sniffs_json = path.is_none()
                            && self.state.tab(tab).and_then(|t| match &t.resource {
                                omni_core::Resource::Editor(doc) => self
                                    .buffers
                                    .text(*doc)
                                    .map(omni_core::buffers::json_content_sniffs),
                                _ => None,
                            }) == Some(true);
                        return omni_core::tab_toolbar::json_editor_toolbar(
                            path.map(|p| p.as_path()),
                            sniffs_json || self.json_split(tab),
                        )
                        .map(|toolbar| toolbar.json_split(self.json_split(tab)));
                    }
                    (markdown_source || html_source).then(|| {
                        let dirty = self.dirty(tab, cx);
                        (
                            if html_source {
                                ToolbarViewKind::Html
                            } else {
                                ToolbarViewKind::Markdown
                            },
                            dirty || !self.preview_only(tab),
                            dirty,
                        )
                    })?
                }
            };
        let mut toolbar = build_tab_toolbar(kind, edit_mode, dirty);
        if kind == ToolbarViewKind::Markdown {
            let md_state = self.markdown_toolbar_state(tab);
            toolbar = toolbar
                .view_mode(self.preview_only(tab) || !edit_mode, md_state.split)
                .markdown_controls(md_state);
        }
        if let Some(crate::tab_view::TabView::Doc(view)) = self.views.get(&tab) {
            let view = view.read(cx);
            if view.saves_in_place() {
                toolbar = toolbar.document_structure(view.has_tables());
            } else {
                // #405: a copy-only save would drop formatting, so its
                // toolbar group hides with the structural verbs.
                toolbar = toolbar.document_formatting(false);
            }
        }
        if kind == ToolbarViewKind::Html {
            let (has_outline, open) = self.html_outline_state(tab);
            toolbar = toolbar
                .view_mode(self.preview_only(tab) || !edit_mode, self.html_split(tab))
                .html_outline(has_outline, open);
        }
        (!toolbar.is_empty()).then_some(toolbar)
    }

    /// Contextual 28px tab toolbar for the pane's active tab (issue #254),
    /// rendered below the tab strip when the GPUI-free descriptor
    /// (`omni_core::tab_toolbar`) is non-empty — the four multi-view formats
    /// only. Left tool buttons and the neutral segmented Views group
    /// dispatch through the unified command runner with
    /// activation-before-dispatch, so every click preserves unsaved-content
    /// protection, undo history and Markdown tab/buffer identity.
    fn render_tab_toolbar(
        &self,
        tab: Id,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use omni_core::tab_toolbar::ToolbarIcon;
        let Some(toolbar) = self.tab_toolbar_descriptor(tab, cx) else {
            return None;
        };
        let icon = |semantic| match semantic {
            ToolbarIcon::Eye => Some(IconName::Eye),
            // JSON tool glyphs (#256) — the closest matches in the bundled
            // Lucide set; unmapped segments (pencil/play/table/save) still
            // render label-only.
            ToolbarIcon::Format => Some(IconName::SortAscending),
            ToolbarIcon::Minify => Some(IconName::Minimize),
            ToolbarIcon::Validate => Some(IconName::CircleCheck),
            ToolbarIcon::Tree => Some(IconName::Frame),
            ToolbarIcon::Outline => Some(IconName::BookOpen),
            // Follow/Unlink renders label-only to stay visually quiet beside
            // the Preview eye icon.
            ToolbarIcon::Follow => None,
            _ => None,
        };
        let left: Vec<AnyElement> = toolbar
            .left_buttons()
            .iter()
            .map(|button| {
                let button = *button;
                let command = crate::tab_view::TabView::toolbar_command(button.action);
                div()
                    .id(SharedString::from(format!(
                        "toolbar-left-{}-{tab}",
                        button.label.to_lowercase()
                    )))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_size(px(12.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .overflow_hidden()
                    // Narrow-pane collapse (#256): the icon stays fixed and
                    // the label shrinks/truncates first, so a tight split
                    // pane degrades toward icon-only without clipping or
                    // wrapping; the tooltip always carries the full label.
                    .when_some(icon(button.icon), |d, i| {
                        d.child(Icon::new(i).size(px(13.)).flex_shrink_0())
                    })
                    .child(div().min_w_0().truncate().child(button.label))
                    .role(Role::Button)
                    .aria_label(button.label)
                    .aria_description(commands::tooltip_text(button.tooltip, command, w))
                    .when(button.enabled, |d| {
                        let text = commands::tooltip_text(button.tooltip, command, w);
                        d.cursor_pointer()
                            .hover(|s| s.bg(cx.theme().background))
                            .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    })
                    .when(!button.enabled, |d| {
                        d.text_color(cx.theme().muted_foreground).opacity(0.6)
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if !button.enabled {
                            return;
                        }
                        cx.stop_propagation();
                        this.activate(tab, w, cx);
                        this.run(command, w, cx);
                    }))
                    .a11y_disabled(!button.enabled)
                    .into_any_element()
            })
            .collect();
        let views: Vec<AnyElement> = toolbar
            .views()
            .into_iter()
            .flatten()
            .map(|option| {
                let option = *option;
                let command = crate::tab_view::TabView::toolbar_command(option.action);
                div()
                    .id(SharedString::from(format!(
                        "toolbar-view-{}-{tab}",
                        option.label.to_lowercase()
                    )))
                    .px_2()
                    .py_0p5()
                    .text_size(px(12.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .when_some(icon(option.icon), |d, i| {
                        d.child(Icon::new(i).size(px(13.)))
                    })
                    .child(option.label)
                    .role(Role::RadioButton)
                    .aria_label(option.label)
                    .aria_toggled(option.active.into())
                    // Neutral emphasis: background + border on the active
                    // segment — never the primary accent CTA.
                    .when(option.active, |d| {
                        d.bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded_sm()
                    })
                    .when(!option.active, |d| {
                        d.cursor_pointer()
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.bg(cx.theme().background))
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if option.active {
                            return;
                        }
                        cx.stop_propagation();
                        this.activate(tab, w, cx);
                        this.run(command, w, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .id(("tab-toolbar", tab))
                .role(Role::Toolbar)
                .h(px(28.))
                .flex_shrink_0()
                .px_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(12.))
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .child(div().flex().items_center().gap_1().children(left))
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(cx.theme().border)
                        .p_0p5()
                        .children(views),
                )
                .into_any_element(),
        )
    }

    /// A collapsible Inspector section header: chevron plus label, clicking
    /// anywhere on it toggles the section. Collapse state lives on the
    /// window's Workspace (runtime-only) — it never reaches the session
    /// store.
    fn inspector_section_header(
        &self,
        id: &'static str,
        label: &'static str,
        expanded: bool,
        section: crate::inspector::InspectorSection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("inspector-header-{id}")))
            .role(Role::Heading)
            .aria_label(label)
            .aria_level(2)
            .aria_expanded(expanded)
            .mt_3()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .text_color(cx.theme().muted_foreground)
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.)),
            )
            .child(div().text_size(px(11.)).child(label))
            .on_press(cx.listener(move |this, _, _, cx| {
                this.inspector_sections.toggle(section);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The floating toast pill stack at the bottom edge of the window:
    /// oldest to newest, one calm pill style, clicking dismisses. Fades in
    /// unless reduced motion is on.
    fn toast_pills(&self, cx: &Context<Self>) -> AnyElement {
        let reduce_motion = drag::reduce_motion();
        let pills = self.toasts.toasts().iter().map(|toast| {
            let id = toast.id;
            let pill = div()
                .id(("toast", id))
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .bg(cx.theme().popover)
                .border_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().foreground)
                .shadow_md()
                .max_w(relative(0.7))
                .truncate()
                .child(toast.text.clone())
                .child(said(("toast-said", id), toast.text.clone(), toast.urgent))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toasts.dismiss(id);
                    cx.notify();
                }));
            // Actionable pill (Trash undo): a button inside the pill; the
            // button runs the action and dismisses, clicking elsewhere on
            // the pill still just dismisses.
            let pill = if let Some(label) = toast.action_label.clone() {
                pill.child(
                    div()
                        .id(("toast-action", id))
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .ml_2()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .text_sm()
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_color(cx.theme().accent)
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.run_toast_action(id, cx);
                        })),
                )
            } else {
                pill
            };
            if reduce_motion {
                pill.into_any_element()
            } else {
                pill.with_animation(
                    SharedString::from(format!("toast-fade-{id}")),
                    Animation::new(Duration::from_millis(200)),
                    |pill, delta| pill.opacity(delta),
                )
                .into_any_element()
            }
        });
        div()
            .absolute()
            .bottom_2()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .children(pills)
            .children(self.activity_pills(cx))
            .into_any_element()
    }

    /// Window-scope title strip: a drag region with a persistent Explorer
    /// toggle at the left edge (inset clear of the macOS traffic lights) and
    /// an Inspector toggle at the right edge. Buttons are children of the
    /// drag-marked strip, so their hitboxes sit above the drag region and
    /// receive the click while the rest of the strip still drags the window.
    ///
    /// Double-clicking empty strip space routes through the GPUI-free
    /// `window_chrome` helper: macOS performs the native titlebar
    /// double-click action (honoring the user's System Settings preference),
    /// other platforms toggle maximize, fullscreen windows ignore the
    /// gesture.
    fn title_strip(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("title-strip")
            .role(Role::Region)
            .aria_label("Title Strip")
            .h(px(30.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .window_control_area(WindowControlArea::Drag)
            // 78px clears the macOS traffic lights (three 12px buttons plus
            // their spacing in the default title-bar inset).
            .pl(px(78.))
            .pr(px(6.))
            .on_click(cx.listener(Self::on_title_strip_click))
            // Buttons isolate their mouse-down from the drag-marked strip so
            // pressing or double-clicking a toggle never drags, zooms or
            // minimizes the window.
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.sidebar_toggle_button("title-strip-explorer", true, w, cx)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.sidebar_toggle_button("title-strip-inspector", false, w, cx)),
            )
            .into_any_element()
    }

    /// The title strip's own click handler: only double-clicks matter, and
    /// the gesture decision lives in omni-core's `window_chrome` so it stays
    /// testable without GPUI.
    fn on_title_strip_click(
        &mut self,
        event: &gpui::ClickEvent,
        w: &mut Window,
        _: &mut Context<Self>,
    ) {
        use omni_core::window_chrome::TitlebarDoubleClick;
        match omni_core::window_chrome::titlebar_double_click(
            event.click_count(),
            w.is_fullscreen(),
            cfg!(target_os = "macos"),
        ) {
            TitlebarDoubleClick::None => {}
            TitlebarDoubleClick::NativeTitlebarAction => w.titlebar_double_click(),
            TitlebarDoubleClick::ToggleMaximize => w.zoom_window(),
        }
    }

    /// Icon button that dispatches the same command the keyboard shortcut,
    /// palette entry and per-pane context-menu entry dispatch. The icon
    /// shows the action the click performs: close glyph while the sidebar is
    /// open, open glyph while it is hidden.
    fn sidebar_toggle_button(
        &self,
        id: &'static str,
        explorer: bool,
        w: &Window,
        cx: &Context<Self>,
    ) -> Button {
        let open = if explorer {
            self.state.explorer()
        } else {
            self.state.inspector()
        };
        let icon = match (explorer, open) {
            (true, true) => IconName::PanelLeftClose,
            (true, false) => IconName::PanelLeftOpen,
            (false, true) => IconName::PanelRightClose,
            (false, false) => IconName::PanelRightOpen,
        };
        let command = if explorer {
            Command::Explorer
        } else {
            Command::Inspector
        };
        // The tooltip names the action, formatted through the shared
        // formatter with the shortcut resolved live from the keymap.
        let action = if explorer {
            "Toggle Explorer"
        } else {
            "Toggle Inspector"
        };
        crate::ui::button(id)
            .compact()
            .icon(Icon::new(icon).size(px(14.)))
            .tooltip(commands::tooltip_text(action, command, w))
            .on_click(cx.listener(move |this, _, w, cx| {
                // Isolate the toggle's click: without this, a double-click-speed
                // toggle bubbles to the title strip's click handler and zooms
                // or minimizes the window.
                cx.stop_propagation();
                this.run(command, w, cx);
            }))
    }
}

#[cfg(test)]
mod pin_button_tests {
    use super::Workspace;

    /// Neither pinned state (#253) nor dirtiness (#286) is spelled into the
    /// label: the title is clean text, and both affordances live in the
    /// dedicated right-edge slot buttons.
    #[test]
    fn tab_label_is_clean_text_without_pinned_or_dirty_markers() {
        assert_eq!(Workspace::tab_label("Notes"), "Notes");
        assert!(!Workspace::tab_label("Notes").contains('●'));
        assert!(!Workspace::tab_label("Notes").contains('•'));
    }

    /// The pin button's tooltip matches the `⋯` overflow's dynamic label:
    /// pinned tabs offer Unpin Tab, unpinned tabs Pin Tab.
    #[test]
    fn lifecycle_label_tracks_pin_state() {
        use crate::commands::Command;
        use crate::pane_menu::lifecycle_label;
        let tab = |pinned| omni_core::Tab {
            resource: omni_core::Resource::Editor(1),
            pinned,
            preview: false,
        };
        let plain = tab(false);
        assert_eq!(
            lifecycle_label(&Command::Pin, Some(&plain)),
            Some("Pin Tab")
        );
        let pinned = tab(true);
        assert_eq!(
            lifecycle_label(&Command::Pin, Some(&pinned)),
            Some("Unpin Tab")
        );
    }
}

#[cfg(test)]
#[gpui::test]
fn inspector_tooltip_follows_the_rendered_value_column(cx: &mut gpui::TestAppContext) {
    const VALUE: &str = "Folder";
    struct Columns(Vec<gpui::TextLayout>);
    impl Render for Columns {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.clear();
            div().children([120., 24.].into_iter().enumerate().map(|(i, width)| {
                let text = gpui::StyledText::new(VALUE);
                self.0.push(text.layout().clone());
                div().flex().w(px(width)).child(
                    inspector_value_column(i, crate::inspector::MetadataRowRole::Standard).child(
                        gpui::InteractiveText::new(("inspector-test-value", i), text),
                    ),
                )
            }))
        }
    }
    let (columns, window) = cx.add_window_view(|_, _| Columns(Vec::new()));
    window.update(|window, cx| {
        window.draw(cx).clear(cx);
        let layouts = &columns.read(cx).0;
        let style = crate::inspector::metadata_row_style("Kind", VALUE);
        assert_eq!(style.value_tooltip(VALUE, &layouts[0].text()), None);
        assert_eq!(style.value_tooltip(VALUE, &layouts[1].text()), Some(VALUE));
    });
}
