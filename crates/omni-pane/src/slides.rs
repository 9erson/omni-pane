//! Read-only presentation viewer (#634): a slide rail beside the selected
//! slide's text and speaker notes, parsed by `omni_core::slides`. `.ppt` and
//! `.key` show only a preview; LibreOffice converts them.

use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::announce;
use crate::surface_a11y::option_row;
use crate::{
    commands::Command,
    file_watch,
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture},
    viewer_commands::{SlidesCommand, ViewerCommand},
    viewer_shell::{ViewerMenuEntry, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, RenderImage, UniformListScrollHandle, Window,
    div, img, prelude::*, px, uniform_list,
};
use gpui_component::{ActiveTheme, menu::ContextMenuExt};
use omni_core::{
    Resource,
    slides::{self, Deck},
    tab_footer::{TabFooterInfo, TabSummary},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const RAIL_WIDTH: f32 = 200.;

pub(crate) struct SlidesView {
    shell: ViewerShell,
    /// `None` for legacy formats, which have no built-in reader.
    deck: Option<Arc<Deck>>,
    current: usize,
    notes: bool,
    preview: Option<Arc<RenderImage>>,
    rail: UniformListScrollHandle,
}

fn render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut image = image::load_from_memory(bytes).ok()?.into_rgba8();
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

/// The system Quick Look thumbnail, as Finder draws it.
#[cfg(all(target_os = "macos", not(test)))]
fn quick_look(path: &Path) -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let out = omni_core::jobs::JobStage::new_in(&std::env::temp_dir()).ok()?;
    let mut child = Command::new("/usr/bin/qlmanage")
        .args(["-t", "-s", "1024", "-o"])
        .arg(out.path())
        .arg(std::path::absolute(path).ok()?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut name = path.file_name()?.to_owned();
    name.push(".png");
    std::fs::read(out.path().join(name)).ok()
}

/// Tests, and other platforms, use only the picture stored in the package.
#[cfg(not(all(target_os = "macos", not(test))))]
fn quick_look(_: &Path) -> Option<Vec<u8>> {
    None
}

impl SlidesView {
    pub(crate) fn new(
        path: PathBuf,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            if let Some(image) = this.preview.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut this = Self {
            shell: ViewerShell::new(&path, run, cx),
            deck: None,
            current: 0,
            notes: true,
            preview: None,
            rail: UniformListScrollHandle::new(),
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

    pub(crate) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        self.shell.load = Default::default();
        self.deck = None;
        if let Some(image) = self.preview.take() {
            cx.drop_image(image, Some(window));
        }
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        cx.notify();
        let read = path.clone();
        let work = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&read);
            let deck = if slides::is_package_path(&read) {
                Some(slides::read_deck(&read))
            } else if stamp.len > 0 {
                None
            } else {
                Some(Err("The file is empty or missing".into()))
            };
            (stamp, deck)
        });
        // Quick Look can take seconds; the text never waits for it.
        let picture = cx.background_executor().spawn(async move {
            quick_look(&path)
                .or_else(|| slides::embedded_thumbnail(&path))
                .and_then(|bytes| render_image(&bytes))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, deck) = work.await;
            let fresh = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return false;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.probed = true;
                this.shell.load.file_size = stamp.len;
                match deck {
                    Some(Ok(deck)) => {
                        this.current = this.current.min(deck.slides.len().saturating_sub(1));
                        this.deck = Some(Arc::new(deck));
                    }
                    Some(Err(error)) => this.shell.load.error = Some(error),
                    None => {}
                }
                cx.notify();
                true
            });
            if !matches!(fresh, Ok(true)) {
                return;
            }
            let picture = picture.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if this.shell.watch.fresh(generation) {
                    this.preview = picture;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn count(&self) -> usize {
        self.deck.as_ref().map_or(0, |deck| deck.slides.len())
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.count() {
            self.current = index;
            self.rail
                .scroll_to_item(index, gpui::ScrollStrategy::Center);
            cx.notify();
        }
    }

    fn apply(&mut self, command: SlidesCommand, cx: &mut Context<Self>) {
        match command {
            SlidesCommand::NextSlide => self.select(self.current + 1, cx),
            SlidesCommand::PreviousSlide => self.select(self.current.saturating_sub(1), cx),
            SlidesCommand::ToggleNotes => {
                self.notes = !self.notes;
                cx.notify();
            }
        }
    }

    /// What the view can run right now: notes and the built-in exports need
    /// a package, stepping a second slide.
    fn offers_command(&self, command: &Command) -> bool {
        let package = || slides::is_package_path(self.shell.watch.path());
        match command {
            Command::Viewer(ViewerCommand::Slides(SlidesCommand::ToggleNotes)) => package(),
            Command::Viewer(ViewerCommand::Slides(_)) => self.count() > 1,
            _ => true,
        }
    }

    fn menu_rows(&self) -> Vec<ViewerMenuEntry> {
        crate::offer::menu(
            self.shell.watch.path(),
            omni_core::ViewerKind::Slides,
            Default::default(),
            &self.shell.facts,
            |command| {
                matches!(
                    command,
                    Command::Viewer(ViewerCommand::Slides(_))
                        | Command::ExportSlidesMarkdown
                        | Command::ExportSlidesText
                        | Command::ExportSlidesMedia
                        | Command::ExportSlidesPdf
                        | Command::ExportSlidesImages
                        // #643.
                        | Command::GenerateThumbnail
                        | Command::CreateContactSheet
                )
            },
            |command| self.offers_command(command),
        )
        .build()
    }

    #[cfg(test)]
    pub(crate) fn state_for_test(&self) -> (Option<&Deck>, usize, bool, bool) {
        (
            self.deck.as_deref(),
            self.current,
            self.notes,
            self.preview.is_some(),
        )
    }

    #[cfg(test)]
    pub(crate) fn menu_for_test(&self) -> Vec<ViewerMenuEntry> {
        self.menu_rows()
    }

    fn render_rail(&self, deck: &Arc<Deck>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, active) = (theme.muted_foreground, theme.border, theme.list_active);
        let (deck, current, view) = (deck.clone(), self.current, cx.entity());
        uniform_list("slide-rail", deck.slides.len(), move |range, _, _| {
            range
                .map(|index| {
                    let slide = &deck.slides[index];
                    let view = view.clone();
                    let title = if slide.title.is_empty() {
                        "Untitled slide"
                    } else {
                        &slide.title
                    };
                    let first = slide.body.first().map_or("", String::as_str);
                    option_row(
                        div().id(index),
                        format!("Slide {}: {}", index + 1, title.replace('\n', " ")),
                        index == current,
                        index,
                        deck.slides.len(),
                    )
                    .h(px(64.))
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(border)
                    .when(index == current, |row| row.bg(active))
                    .cursor_pointer()
                    .on_press(move |_, _, cx| {
                        view.update(cx, |this, cx| this.select(index, cx));
                    })
                    .child(div().text_color(muted).child(if slide.hidden {
                        format!("{} · hidden", index + 1)
                    } else {
                        format!("{}", index + 1)
                    }))
                    .child(div().truncate().child(title.replace('\n', " ")))
                    .child(
                        div()
                            .truncate()
                            .text_color(muted)
                            .child(first.replace('\n', " ")),
                    )
                })
                .collect()
        })
        .track_scroll(&self.rail)
        .w(px(RAIL_WIDTH))
        .h_full()
        .flex_none()
        .border_r_1()
        .border_color(border)
    }

    fn render_detail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let mut column = div()
            .id("slide-detail")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3();
        // The preview pictures the first slide.
        if self.current == 0
            && let Some(image) = &self.preview
        {
            column = column.child(
                img(image.clone())
                    .flex_none()
                    .max_w(px(480.))
                    .max_h(px(270.))
                    .rounded_md(),
            );
        }
        let Some(deck) = &self.deck else {
            return column.child(div().text_color(muted).child(
                "Slide text is read from PPTX and ODP only. Use Export as PDF or Convert… with a local LibreOffice.",
            ));
        };
        let Some(slide) = deck.slides.get(self.current) else {
            return column.child(
                div()
                    .text_color(muted)
                    .child("This presentation has no slides."),
            );
        };
        let paragraphs = |lines: &[String]| {
            lines
                .iter()
                .map(|line| div().child(line.clone()))
                .collect::<Vec<_>>()
        };
        column = column.child(
            div()
                .flex_none()
                .border_1()
                .border_color(border)
                .rounded_md()
                .p_4()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(slide.title.clone()),
                )
                .children(paragraphs(&slide.body)),
        );
        let mut facts = format!("Embedded media on this slide: {}", slide.media);
        if deck.truncated {
            facts.push_str(&format!(" · only the first {} slides", slides::MAX_SLIDES));
        }
        column = column.child(div().text_color(muted).child(facts));
        if self.notes {
            column = column
                .child(div().text_color(muted).child(if slide.notes.is_empty() {
                    "No speaker notes"
                } else {
                    "Speaker notes"
                }))
                .children(paragraphs(&slide.notes));
        }
        column
    }
}

impl Focusable for SlidesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for SlidesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = crate::name(self.shell.watch.path());
        let theme = cx.theme();
        let surface = self
            .shell
            .surface("slides-surface", crate::command_registry::KEY_CTX_SLIDES)
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden();
        let muted = theme.muted_foreground;
        let content = if let Some(error) = self.shell.load.error.as_deref() {
            render_error_card(
                &title,
                &["Presentation".into()],
                None,
                None,
                error,
                Self::reload,
                &self.shell,
                cx,
            )
        } else if self.shell.load.probed {
            let rail = self
                .deck
                .clone()
                .map(|deck| self.render_rail(&deck, cx).into_any_element());
            div()
                .size_full()
                .flex()
                .children(rail)
                .child(self.render_detail(cx))
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(gpui::Text::new(
                    "slides-loading".into(),
                    "Reading presentation…".into(),
                ))
                .into_any_element()
        };
        let rows = self.menu_rows();
        let run = self.shell.workspace_run.clone();
        surface
            .child(content)
            .children(self.deck.as_ref().map(|deck| {
                announce(
                    "slide-announcement",
                    format!("Slide {} of {}", self.current + 1, deck.slides.len()),
                )
            }))
            .context_menu(move |menu, window, _| fill_popup_menu(menu, &rows, &run, window))
    }
}

impl ViewerVerbs for Entity<SlidesView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, _: ZoomGesture) -> Option<ViewerCommand> {
        None
    }

    fn dispatch(&self, command: ViewerCommand, _: &mut Window, cx: &mut App) -> bool {
        let ViewerCommand::Slides(command) = command else {
            return false;
        };
        self.update(cx, |this, cx| this.apply(command, cx));
        true
    }
}

impl TabCapabilities for Entity<SlidesView> {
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
        TabSummary::Slides {
            format: view.deck.as_ref().map_or_else(
                || {
                    omni_core::convert::FormatId::from_path(view.shell.watch.path())
                        .map_or("Presentation", |f| f.label())
                        .into()
                },
                |deck| deck.format.label().into(),
            ),
            slides: view.deck.as_ref().map(|deck| deck.slides.len()),
            current: view.current,
            file_size: view.shell.load.file_size,
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let size = (
            "Size".into(),
            format!("{} bytes", view.shell.load.file_size),
        );
        let Some(deck) = &view.deck else {
            return vec![size];
        };
        let count = |keep: fn(&slides::Slide) -> bool| {
            deck.slides.iter().filter(|s| keep(s)).count().to_string()
        };
        vec![
            ("Format".into(), deck.format.label().into()),
            ("Slides".into(), deck.slides.len().to_string()),
            ("Hidden Slides".into(), count(|s| s.hidden)),
            ("Slides with Notes".into(), count(|s| !s.notes.is_empty())),
            ("Embedded Media".into(), deck.media.len().to_string()),
            size,
        ]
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
