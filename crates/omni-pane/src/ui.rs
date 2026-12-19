use super::*;
use gpui_component::{
    Icon, IconName,
    button::Button,
    menu::{DropdownMenu, PopupMenuItem},
};

impl Workspace {
    fn render_pane(&self, pane: &Pane, cx: &mut Context<Self>) -> AnyElement {
        let tabs = pane
            .tabs
            .iter()
            .map(|&id| {
                let active = pane.active == id;
                let title = self.title(id, cx);
                let dirty = self.dirty(id);
                let pinned = self.state.tabs[&id].pinned;
                let icon = match &self.state.tabs[&id].resource {
                    _ if matches!(self.views.get(&id), Some(View::Large(_))) => IconName::Frame,
                    Resource::Terminal(_) => IconName::SquareTerminal,
                    Resource::Browser(_) => IconName::Globe,
                    Resource::Directory(_) => IconName::Folder,
                    Resource::Editor(doc) if self.state.docs[doc].path.is_none() => {
                        IconName::BookOpen
                    }
                    Resource::Editor(_) => IconName::File,
                    Resource::File(_) => IconName::Frame,
                };
                let tab = div()
                    .id(("tab", id))
                    .h(px(30.))
                    .group("tab")
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .hover(|d| d.bg(cx.theme().accent))
                    .when(active, |d| {
                        d.bg(cx.theme().background)
                            .border_b_2()
                            .border_color(cx.theme().border)
                    })
                    .child(Icon::new(icon).size(px(14.)))
                    .child(format!(
                        "{}{}{}",
                        if pinned { "● " } else { "" },
                        title,
                        if dirty { " •" } else { "" }
                    ))
                    .child(
                        div()
                            .id(("close", id))
                            .px_1()
                            .invisible()
                            .group_hover("tab", |d| d.visible())
                            .child("×")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                cx.stop_propagation();
                                this.activate(id, w, cx);
                                this.run(Command::Close, w, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| this.activate(id, w, cx)));
                self.tab_drag(id, tab, cx)
            })
            .collect::<Vec<_>>();
        let content: AnyElement = match self.views.get(&pane.active) {
            Some(View::Editor(input)) => Input::new(input)
                .h_full()
                .appearance(false)
                .bordered(false)
                .into_any_element(),
            Some(View::Directory(view)) => view.clone().into_any_element(),
            Some(View::Terminal(view)) => view.clone().into_any_element(),
            Some(View::Browser(view)) => view.clone().into_any_element(),
            Some(View::Large(view)) => view.clone().into_any_element(),
            Some(View::Error(error)) => div().p_4().child(error.clone()).into_any_element(),
            None => div().into_any_element(),
        };
        let pane_id = pane.id;
        let active_tab = pane.active;
        let body = div()
            .id(("pane-content", pane_id))
            .flex_1()
            .min_h_0()
            .text_size(px(self.settings.font_size as f32))
            .child(content)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, w, cx| this.activate(active_tab, w, cx)),
            );
        let body = self.pane_drop(pane_id, body, cx);
        let weak = cx.weak_entity();
        let menu = move |mut menu: gpui_component::menu::PopupMenu,
                         _: &mut Window,
                         _: &mut Context<gpui_component::menu::PopupMenu>| {
            for (label, command) in [
                ("Split Right", Command::SplitRight),
                ("Split Down", Command::SplitDown),
                ("New Terminal", Command::Terminal),
                ("New Browser", Command::Browser),
                ("Toggle Explorer", Command::Explorer),
                ("Toggle Inspector", Command::Inspector),
                ("Pin Tab", Command::Pin),
            ] {
                let weak = weak.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.activate(active_tab, w, cx);
                        this.run(command, w, cx);
                    });
                }));
            }
            menu
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .h(px(30.))
                    .bg(cx.theme().muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .id(("tabs", pane.id))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_x_scroll()
                            .children(tabs),
                    )
                    .child(
                        Button::new(("new-tab", pane.id))
                            .label("+")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.activate(active_tab, w, cx);
                                this.run(Command::NewTab, w, cx);
                            })),
                    )
                    .child(
                        Button::new(("more", pane.id))
                            .label("⋯")
                            .dropdown_menu(menu),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    fn render_layout(&self, layout: &Layout, cx: &mut Context<Self>) -> AnyElement {
        match layout {
            Layout::Leaf(pane) => self.render_pane(pane, cx),
            Layout::Split {
                id,
                vertical,
                ratio,
                first,
                second,
                ..
            } => {
                let first = self.render_layout(first, cx);
                let second = self.render_layout(second, cx);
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

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = if self.maximized {
            self.render_pane(self.state.layout.pane(self.state.active), cx)
        } else {
            self.render_layout(&self.state.layout, cx)
        };
        let current = self.state.current();
        let mut metadata = if self.state.inspector {
            match self.views.get(&current) {
                Some(View::Browser(view)) => view.read(cx).metadata(),
                Some(View::Terminal(view)) => view.read(cx).metadata(),
                Some(View::Large(view)) => view.read(cx).metadata(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if self.state.inspector {
            match &self.state.tabs[&current].resource {
                Resource::Editor(id)
                    if !matches!(self.views.get(&current), Some(View::Large(_))) =>
                {
                    let doc = &self.state.docs[id];
                    metadata.push((
                        "Path".into(),
                        doc.path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "Untitled".into()),
                    ));
                    if let Some(View::Editor(input)) = self.views.get(&current) {
                        let text = input.read(cx).value();
                        metadata.push(("Size".into(), format!("{} bytes", text.len())));
                        metadata.push(("Lines".into(), format!("{}", text.lines().count().max(1))));
                        metadata.push(("Encoding".into(), "UTF-8".into()));
                    }
                    if let Some(modified) = doc
                        .path
                        .as_ref()
                        .and_then(|p| fs::metadata(p).ok())
                        .and_then(|m| m.modified().ok())
                    {
                        let seconds = modified
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs() as libc::time_t;
                        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
                        let mut buf = [0u8; 64];
                        unsafe {
                            if !libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() {
                                let len = libc::strftime(
                                    buf.as_mut_ptr().cast(),
                                    buf.len(),
                                    c"%Y-%m-%d %H:%M".as_ptr(),
                                    tm.as_ptr(),
                                );
                                metadata.push((
                                    "Modified".into(),
                                    String::from_utf8_lossy(&buf[..len]).into_owned(),
                                ));
                            }
                        }
                    }
                }
                Resource::Directory(path) | Resource::File(path) => {
                    metadata.push(("Path".into(), path.display().to_string()))
                }
                _ => {}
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
            .child(
                div()
                    .h(px(30.))
                    .flex_shrink_0()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(self.state.explorer, |d| {
                        d.child(div().w(px(self.state.left)).child(self.explorer.clone()))
                            .child(self.sidebar_grip(true, cx))
                    })
                    .child(div().flex_1().min_w_0().child(layout))
                    .when(self.state.inspector, |d| {
                        d.child(self.sidebar_grip(false, cx)).child(
                            div()
                                .w(px(self.state.right))
                                .p_3()
                                .child("Inspector")
                                .child(div().mt_2().child(self.title(self.state.current(), cx)))
                                .children(metadata.into_iter().map(|(label, value)| {
                                    div().mt_2().flex().flex_col().child(label).child(value)
                                })),
                        )
                    }),
            )
            .when_some(self.message.clone(), |d, message| {
                d.child(div().p_2().child(message))
            })
            .child(self.render_overlay(cx))
    }
}
