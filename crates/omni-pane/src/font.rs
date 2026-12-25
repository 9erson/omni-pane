//! Read-only font viewer (#636): a specimen waterfall and character set drawn
//! from the file's own outlines. The font is never registered with the system.

use crate::text_input::SetText as _;
use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture},
    viewer_commands::{FontCommand, ViewerCommand},
    viewer_shell::{ViewerMenuEntry, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, RenderImage, Subscription, Window, div, img,
    prelude::*, px,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    ActiveTheme,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt,
};
use omni_core::{
    Resource, ViewerKind,
    fonts::{self, FontInfo},
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Logical width of the specimen sheets.
const SHEET_WIDTH: u32 = 720;

struct Loaded {
    info: FontInfo,
    sfnt: Vec<u8>,
}

pub(crate) struct FontView {
    shell: ViewerShell,
    font: Option<Arc<Loaded>>,
    face: u32,
    page: usize,
    preview: Entity<InputState>,
    waterfall: Option<Arc<RenderImage>>,
    charset: Option<Arc<RenderImage>>,
    /// Bumped per redraw so a slow older drawing never replaces a newer one.
    drawing: u64,
    _preview_changed: Subscription,
}

fn render_image(mut image: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(image)]))
}

fn load(path: &Path, face: u32) -> Result<Loaded, String> {
    let bytes = fonts::read(path)?;
    let info = fonts::inspect(&bytes, face)?;
    let sfnt = fonts::to_sfnt(&bytes)?.into_owned();
    Ok(Loaded { info, sfnt })
}

impl FontView {
    pub(crate) fn new(
        path: PathBuf,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            for image in [this.waterfall.take(), this.charset.take()]
                .into_iter()
                .flatten()
            {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let preview = cx.new(|cx| InputState::new(window, cx).placeholder(fonts::DEFAULT_PREVIEW));
        let changed = cx.subscribe_in(&preview, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.redraw(window, cx);
            }
        });
        let mut this = Self {
            shell: ViewerShell::new(&path, run, cx),
            font: None,
            face: 0,
            page: 0,
            preview,
            waterfall: None,
            charset: None,
            drawing: 0,
            _preview_changed: changed,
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
        self.shell.load = Default::default();
        self.font = None;
        self.drawing += 1;
        for image in [self.waterfall.take(), self.charset.take()]
            .into_iter()
            .flatten()
        {
            cx.drop_image(image, Some(window));
        }
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        let face = self.face;
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&path);
            (stamp, load(&path, face))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, result) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.probed = true;
                this.shell.load.file_size = stamp.len;
                match result {
                    Ok(font) => {
                        this.page = this
                            .page
                            .min(fonts::charset_pages(&font.info.characters) - 1);
                        this.font = Some(Arc::new(font));
                        this.redraw(window, cx);
                    }
                    // A face index the changed file no longer has.
                    Err(_) if this.face > 0 => {
                        this.face = 0;
                        this.reload(window, cx);
                    }
                    Err(error) => this.shell.load.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn redraw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(font) = self.font.clone() else {
            return;
        };
        self.drawing += 1;
        let drawing = self.drawing;
        let text = self.preview.read(cx).value().to_string();
        let (face, page) = (self.face, self.page);
        let work = cx.background_executor().spawn(async move {
            let waterfall = fonts::render_waterfall(&font.sfnt, face, &text, SHEET_WIDTH);
            let charset =
                fonts::render_charset(&font.sfnt, face, &font.info.characters, page, SHEET_WIDTH);
            (
                waterfall.ok().map(render_image),
                charset.ok().map(render_image),
            )
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (waterfall, charset) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.drawing != drawing {
                    return;
                }
                for old in [
                    std::mem::replace(&mut this.waterfall, waterfall),
                    std::mem::replace(&mut this.charset, charset),
                ]
                .into_iter()
                .flatten()
                {
                    cx.drop_image(old, Some(window));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pages(&self) -> usize {
        self.font
            .as_ref()
            .map_or(1, |f| fonts::charset_pages(&f.info.characters))
    }

    fn faces(&self) -> u32 {
        self.font.as_ref().map_or(1, |f| f.info.faces)
    }

    fn apply(&mut self, command: FontCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            FontCommand::NextCharacters if self.page + 1 < self.pages() => self.page += 1,
            FontCommand::PreviousCharacters if self.page > 0 => self.page -= 1,
            FontCommand::NextFace | FontCommand::PreviousFace if self.faces() > 1 => {
                let step = if command == FontCommand::NextFace {
                    1
                } else {
                    self.faces() - 1
                };
                self.face = (self.face + step) % self.faces();
                self.page = 0;
                self.reload(window, cx);
                return;
            }
            FontCommand::ResetPreview => {
                self.preview
                    .update(cx, |input, cx| input.set_text("", window, cx));
            }
            _ => return,
        }
        self.redraw(window, cx);
    }

    /// What the view can run right now: stepping needs a second face or
    /// character page, and a collection converts by neither route.
    fn offers_command(&self, command: &Command) -> bool {
        match command {
            Command::Viewer(ViewerCommand::Font(
                FontCommand::NextFace | FontCommand::PreviousFace,
            )) => self.faces() > 1,
            Command::Viewer(ViewerCommand::Font(
                FontCommand::NextCharacters | FontCommand::PreviousCharacters,
            )) => self.pages() > 1,
            _ => true,
        }
    }

    fn menu_rows(&self) -> Vec<ViewerMenuEntry> {
        crate::offer::menu(
            self.shell.watch.path(),
            ViewerKind::Font,
            Default::default(),
            &self.shell.facts,
            |command| {
                matches!(
                    command,
                    Command::Viewer(ViewerCommand::Font(_))
                        | Command::ExportFont
                        | Command::SubsetFont
                )
            },
            |command| self.offers_command(command),
        )
        .build()
    }

    #[cfg(test)]
    pub(crate) fn state_for_test(&self) -> (Option<&FontInfo>, u32, usize, bool) {
        (
            self.font.as_ref().map(|f| &f.info),
            self.face,
            self.page,
            self.waterfall.is_some() && self.charset.is_some(),
        )
    }

    #[cfg(test)]
    pub(crate) fn menu_for_test(&self) -> Vec<ViewerMenuEntry> {
        self.menu_rows()
    }
}

impl Focusable for FontView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for FontView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = crate::name(self.shell.watch.path());
        let theme = cx.theme();
        let (foreground, muted, border) = (theme.foreground, theme.muted_foreground, theme.border);
        let surface = self
            .shell
            .surface("font-surface", crate::command_registry::KEY_CTX_FONT)
            .bg(theme.background)
            .text_color(foreground)
            .text_size(px(13.))
            .overflow_hidden();
        let content = if let Some(error) = self.shell.load.error.as_deref() {
            render_error_card(
                &title,
                &["Font".into()],
                None,
                None,
                error,
                Self::reload,
                &self.shell,
                cx,
            )
        } else if let Some(font) = &self.font {
            let info = &font.info;
            let heading = format!("{} {}", info.family, info.style);
            let mut facts = format!("{} · {} glyphs", info.container.label(), info.glyphs);
            if info.faces > 1 {
                facts.push_str(&format!(" · face {} of {}", self.face + 1, info.faces));
            }
            let set = format!(
                "Character set · {} characters · page {} of {}",
                info.characters.len(),
                self.page + 1,
                self.pages()
            );
            let sheet = |image: &Arc<RenderImage>| {
                let size = image.size(0);
                img(image.clone())
                    .flex_none()
                    .w(px(SHEET_WIDTH as f32))
                    .h(px(size.height.0 as f32 / 2.))
                    .rounded_md()
            };
            div()
                .id("font-scroll")
                .size_full()
                .overflow_scroll()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(gpui::text!(heading)),
                )
                .child(div().text_color(muted).child(gpui::text!(facts)))
                .child(
                    div()
                        .flex_none()
                        .w(px(SHEET_WIDTH as f32))
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .child(
                            Input::new(&self.preview)
                                .aria_label("Preview text")
                                .appearance(false),
                        ),
                )
                .children(self.waterfall.as_ref().map(sheet))
                .child(
                    div()
                        .text_color(muted)
                        .child(LiveRegion::new("font-character-set", set)),
                )
                .children(self.charset.as_ref().map(sheet))
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(gpui::Text::new(
                    "font-loading".into(),
                    "Reading font…".into(),
                ))
                .into_any_element()
        };
        let rows = self.menu_rows();
        let run = self.shell.workspace_run.clone();
        surface
            .child(content)
            .context_menu(move |menu, window, _| fill_popup_menu(menu, &rows, &run, window))
    }
}

impl ViewerVerbs for Entity<FontView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, _: ZoomGesture) -> Option<ViewerCommand> {
        None
    }

    fn dispatch(&self, command: ViewerCommand, window: &mut Window, cx: &mut App) -> bool {
        let ViewerCommand::Font(command) = command else {
            return false;
        };
        self.update(cx, |this, cx| this.apply(command, window, cx));
        true
    }
}

impl TabCapabilities for Entity<FontView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }
    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn activity(&self, _: &App) -> Activity {
        Activity::Idle
    }
    fn is_oversized(&self) -> bool {
        false
    }
    fn summary(&self, _: Option<&Path>, cx: &App) -> TabSummary {
        let view = self.read(cx);
        let info = view.font.as_ref().map(|f| &f.info);
        TabSummary::Font {
            family: info.map_or_else(String::new, |i| format!("{} {}", i.family, i.style)),
            format: info.map_or("Font", |i| i.container.label()).into(),
            glyphs: info.map(|i| i.glyphs),
            file_size: view.shell.load.file_size,
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let Some(font) = &view.font else {
            return Vec::new();
        };
        let mut rows = font.info.rows();
        rows.push((
            "Size".into(),
            format!("{} bytes", view.shell.load.file_size),
        ));
        rows
    }
    fn footer_detail(&self, _: &TabSummary, _: &mut TabFooterInfo, cx: &App) -> Option<String> {
        self.read(cx).shell.load.error.clone()
    }
    fn live_resource(&self, _: &App) -> Option<Resource> {
        None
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
    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        Some(crate::toolbar::ToolbarLive::new(
            &crate::toolbar::reader::DECL,
        ))
    }
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.read(cx).focus_handle(cx))
    }
    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}
