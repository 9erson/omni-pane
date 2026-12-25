//! Full-screen Slideshow (#462): one per-window presentation over the open
//! media tabs — images (multipage TIFF pages included) and PDF pages —
//! with folder stepping for a lone image tab (#558's behaviour, kept).
//!
//! The show renders its own slides from the files, so tab zoom, edit
//! sessions and dirty state are never touched, and leaving by any route
//! (Esc, another command, a tab or the window closing, a file disappearing)
//! restores the previous window layout, full-screen state and focus. The
//! session itself is ephemeral; nothing is persisted.

use crate::{Preferences, Workspace};
use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, IntoElement, Task, Window, div, img,
    prelude::*, px,
};
use gpui_component::ActiveTheme as _;
use omni_core::presentation::{
    self, DisplayMetrics, SlidePosition, SlideSize, image_points_per_pixel, slide_rect,
};
use omni_core::{Id, Resource};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One slideshow verb.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum SlideshowCommand {
    /// Enter full-screen over the open media tabs.
    Start,
    /// Leave and restore the window.
    Stop,
    /// Space: pause or resume the auto-advance.
    TogglePlayPause,
    /// →: the next slide, wrapping.
    Next,
    /// ←: the previous slide, wrapping.
    Previous,
    /// F: Fit (fill the screen) vs Actual (100% under the scale definition).
    ToggleFitActual,
    /// I: cycle the auto-advance interval (1, 3, 5, 10 s).
    CycleInterval,
}

/// What Zoom All applies (#462).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum ZoomAll {
    In,
    Out,
    Fit,
    /// 100% under the scale definition.
    Actual,
}

/// Where a slide comes from. `File` covers the lone-image-tab folder mode:
/// the show steps the folder instead of one static slide.
#[derive(Clone, Debug)]
enum SlideItem {
    /// An open image tab; `pages` is the page count once the tab has probed
    /// (multipage TIFF), else `None`.
    Image {
        tab: Id,
        path: PathBuf,
        pages: Option<usize>,
    },
    /// An open PDF tab; `pages` once probed.
    Pdf {
        tab: Id,
        path: PathBuf,
        pages: Option<u32>,
    },
    /// A file with no open tab (the folder mode's neighbors).
    File(PathBuf),
}

impl SlideItem {
    fn path(&self) -> &Path {
        match self {
            Self::Image { path, .. } | Self::Pdf { path, .. } | Self::File(path) => path,
        }
    }

    fn tab(&self) -> Option<Id> {
        match self {
            Self::Image { tab, .. } | Self::Pdf { tab, .. } => Some(*tab),
            Self::File(_) => None,
        }
    }
}

/// A decoded slide, held only while it is on screen.
struct SlideFrame {
    image: Arc<gpui::RenderImage>,
    /// Natural size in source pixels (PDF pages: points).
    natural: (f64, f64),
    /// The file's recorded resolution, feeding the printout scale definition.
    dpi: Option<f64>,
}

/// The per-window slideshow session. A live session is `items` non-empty.
pub(crate) struct SlideShow {
    items: Vec<SlideItem>,
    position: SlidePosition,
    playing: bool,
    seconds: u64,
    size: SlideSize,
    pan: (f64, f64),
    /// Whether entering the show took the window full-screen.
    entered_fullscreen: bool,
    /// Whether entering the show collapsed a Zen layout, restored on exit.
    entered_zen: bool,
    /// The tab the show started on. Closing it ends the show, folder mode
    /// included.
    anchor: Option<Id>,
    slide: Option<SlideFrame>,
    /// Positions that failed to decode or load so the heartbeat never retries
    /// a corrupt slide every 250 ms.
    failed: std::collections::BTreeSet<(usize, usize)>,
    load: Option<Task<()>>,
    tick: Option<gpui::Task<()>>,
    /// When the current slide was shown; auto-advance measures from here.
    shown_at: Option<Instant>,
    focus: FocusHandle,
}

impl SlideShow {
    /// An idle session.
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            items: Vec::new(),
            position: SlidePosition { item: 0, page: 0 },
            playing: true,
            seconds: omni_core::image_view::SLIDESHOW_INTERVALS[0],
            size: SlideSize::default(),
            pan: (0.0, 0.0),
            entered_fullscreen: false,
            entered_zen: false,
            anchor: None,
            slide: None,
            failed: std::collections::BTreeSet::new(),
            load: None,
            tick: None,
            shown_at: None,
            focus: cx.focus_handle(),
        }
    }

    fn drop_slide(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if let Some(frame) = self.slide.take() {
            cx.drop_image(frame.image, window);
        }
    }
}

impl Focusable for SlideShow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SlideShow {
    pub(crate) fn active(&self) -> bool {
        !self.items.is_empty()
    }

    /// Whether closing `id` ends the show: it anchors the deck, or the
    /// deck presents its pages directly.
    pub(crate) fn note_tab_closed(&self, id: Id) -> bool {
        self.anchor == Some(id) || self.items.iter().any(|item| item.tab() == Some(id))
    }
}

/// The settings a viewer render reads (#462). Tests build bare views
/// without the global installed, so it falls back to defaults instead of
/// panicking.
pub(crate) fn viewer_settings(cx: &App) -> &omni_core::Settings {
    static DEFAULT: std::sync::OnceLock<omni_core::Settings> = std::sync::OnceLock::new();
    cx.try_global::<Preferences>()
        .map(|preferences| &preferences.0)
        .unwrap_or_else(|| DEFAULT.get_or_init(omni_core::Settings::default))
}

/// Display metrics of the window's current screen, for the scale definitions.
pub(crate) fn display_metrics(window: &Window, cx: &App) -> DisplayMetrics {
    let backing = f64::from(window.scale_factor());
    let points_per_inch = window
        .display(cx)
        .and_then(|display| {
            presentation::screen_points_per_inch(
                u64::from(display.id()) as u32,
                f64::from(display.bounds().size.width),
            )
        })
        .unwrap_or(presentation::DEFAULT_SCREEN_PPI);
    DisplayMetrics {
        backing_scale: if backing.is_finite() && backing > 0.0 {
            backing
        } else {
            1.0
        },
        points_per_inch,
    }
}

/// The canvas colour behind images, PDF pages and slides: the chosen
/// neutral tone, or the theme's own surface.
pub(crate) fn canvas_color(settings: &omni_core::Settings, cx: &App) -> gpui::Hsla {
    settings
        .canvas_background
        .rgb()
        .map(|color| gpui::rgb(color).into())
        .unwrap_or_else(|| cx.theme().background)
}

impl Workspace {
    /// Every media tab a slideshow can present, active-tab first.
    fn slideshow_candidates(&self, cx: &App) -> Vec<SlideItem> {
        let mut items = Vec::new();
        let active = self.state.current();
        for (id, tab) in self.state.tabs() {
            if let Resource::Media { path, state } = &tab.resource {
                let item = match state {
                    omni_core::MediaState::Image { .. } => {
                        let pages = self.views.get(id).and_then(|view| match view {
                            crate::tab_view::TabView::Image(image) => image.read(cx).page_count(),
                            _ => None,
                        });
                        SlideItem::Image {
                            tab: *id,
                            path: path.clone(),
                            pages,
                        }
                    }
                    omni_core::MediaState::Pdf { .. } => {
                        let pages = self.views.get(id).and_then(|view| match view {
                            crate::tab_view::TabView::Pdf(pdf) => pdf.read(cx).page_total(),
                            _ => None,
                        });
                        SlideItem::Pdf {
                            tab: *id,
                            path: path.clone(),
                            pages,
                        }
                    }
                    _ => continue,
                };
                items.push(item);
            }
        }
        // Active tab leads so the show starts where the user is looking.
        items.sort_by_key(|item| item.tab() != Some(active));
        // A lone static image presents its whole folder, Preview-style:
        // #558's stepping behaviour, now without touching the tab.
        if let [
            SlideItem::Image {
                path,
                pages: Some(1),
                ..
            },
        ] = items.as_slice()
            && let Some(folder) = folder_images(path)
        {
            return folder;
        }
        items
    }

    /// Whether any open tab carries zoomable media state (#462).
    pub(crate) fn has_media_tabs(&self) -> bool {
        self.state.tabs().values().any(|tab| {
            matches!(
                tab.resource,
                Resource::Media {
                    state: omni_core::MediaState::Image { .. }
                        | omni_core::MediaState::Pdf { .. }
                        | omni_core::MediaState::Sheet { .. }
                        | omni_core::MediaState::Doc { .. },
                    ..
                }
            )
        })
    }

    /// Whether anything can be presented: a palette/menu gate.
    /// Zero-I/O: any Image or PDF tab guarantees at least one slide without
    /// scanning the folder of a lone static image.
    pub(crate) fn slideshow_available(&self, _cx: &App) -> bool {
        self.slideshow.active()
            || self.state.tabs().values().any(|tab| {
                matches!(
                    tab.resource,
                    Resource::Media {
                        state: omni_core::MediaState::Image { .. }
                            | omni_core::MediaState::Pdf { .. },
                        ..
                    }
                )
            })
    }

    /// Run a slideshow verb. `false` when the show is not live (or Start
    /// found nothing to present).
    pub(super) fn run_slideshow(
        &mut self,
        command: SlideshowCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command == SlideshowCommand::Start {
            return self.start_slideshow(w, cx);
        }
        if !self.slideshow.active() {
            return false;
        }
        let show = &mut self.slideshow;
        let items_snapshot = show.items.clone();
        match command {
            SlideshowCommand::Start => unreachable!(),
            SlideshowCommand::Stop => return self.stop_slideshow(w, cx),
            SlideshowCommand::TogglePlayPause => show.playing = !show.playing,
            SlideshowCommand::ToggleFitActual => {
                show.size = show.size.toggled();
                show.pan = (0.0, 0.0);
                show.shown_at = Some(Instant::now());
            }
            SlideshowCommand::CycleInterval => {
                show.seconds = omni_core::image_view::next_slideshow_interval(show.seconds);
                show.shown_at = Some(Instant::now());
                let seconds = show.seconds;
                self.report_toast(format!("Slideshow interval: {seconds} s"), cx);
            }
            SlideshowCommand::Next | SlideshowCommand::Previous => {
                let forward = command == SlideshowCommand::Next;
                let items = show.items.len();
                // Page counts are known only for probed tabs; `None` sends
                // a backward step to the item's last page once it loads.
                let known_pages = |item: usize| -> Option<usize> {
                    match items_snapshot.get(item) {
                        Some(SlideItem::Image { tab, .. }) => {
                            self.views.get(tab).and_then(|view| match view {
                                crate::tab_view::TabView::Image(image) => {
                                    image.read(cx).page_count()
                                }
                                _ => None,
                            })
                        }
                        Some(SlideItem::Pdf { tab, .. }) => self
                            .views
                            .get(tab)
                            .and_then(|view| match view {
                                crate::tab_view::TabView::Pdf(pdf) => pdf.read(cx).page_total(),
                                _ => None,
                            })
                            .map(|pages| pages as usize),
                        Some(SlideItem::File(_)) => Some(1),
                        None => Some(1),
                    }
                };
                show.position = if forward {
                    show.position
                        .next(items, known_pages(show.position.item).unwrap_or(1))
                } else {
                    show.position.previous(items, known_pages)
                };
                show.drop_slide(Some(w), cx);
                show.load = None;
                show.pan = (0.0, 0.0);
                show.shown_at = Some(Instant::now());
            }
        }
        cx.notify();
        true
    }

    /// Enter the slideshow. `false` when there is nothing to present.
    fn start_slideshow(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let items = self.slideshow_candidates(cx);
        if items.is_empty() {
            self.report_toast("Nothing to present: open an image or PDF", cx);
            return false;
        }
        self.dismiss_overlay();
        // A show the user can leave: remember whether full-screen (and a
        // Zen collapse) were ours to take, so any exit route restores
        // exactly what was there.
        let entered_fullscreen = !w.is_fullscreen();
        if entered_fullscreen {
            w.toggle_fullscreen();
        }
        let entered_zen = self.zen.is_on();
        if entered_zen {
            self.exit_zen();
        }
        let current = self.state.current();
        let current_path = self.path(current).cloned();
        let start = items
            .iter()
            .position(|item| item.tab() == Some(current))
            .or_else(|| {
                // Folder mode: begin at the file the tab is showing.
                current_path
                    .as_deref()
                    .and_then(|path| items.iter().position(|item| item.path() == path))
            })
            .unwrap_or(0);
        let seconds = self.slideshow.seconds;
        self.slideshow.drop_slide(Some(w), cx);
        let anchor = Some(self.state.current());
        self.slideshow = SlideShow {
            items,
            position: SlidePosition {
                item: start,
                page: 0,
            },
            playing: true,
            seconds,
            size: SlideSize::Fit,
            pan: (0.0, 0.0),
            entered_fullscreen,
            entered_zen,
            anchor,
            slide: None,
            failed: std::collections::BTreeSet::new(),
            load: None,
            tick: None,
            shown_at: None,
            focus: cx.focus_handle(),
        };
        self.slideshow.tick = Some(self.spawn_slideshow_tick(w, cx));
        w.focus(&self.slideshow.focus, cx);
        cx.notify();
        true
    }

    /// Leave the slideshow, restoring full-screen state, Zen and focus.
    pub(super) fn stop_slideshow(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.slideshow.active() {
            return false;
        }
        let entered = std::mem::take(&mut self.slideshow.entered_fullscreen);
        if entered && w.is_fullscreen() {
            w.toggle_fullscreen();
        }
        if std::mem::take(&mut self.slideshow.entered_zen) {
            self.state.toggle_zen(&mut self.zen);
        }
        self.slideshow.drop_slide(Some(w), cx);
        self.slideshow = SlideShow::new(cx);
        self.focus_current(w, cx);
        cx.notify();
        true
    }

    /// The 250 ms heartbeat: load the slide at the current position,
    /// auto-advance while playing, and end the show if its current tab or
    /// file disappears.
    fn spawn_slideshow_tick(&self, w: &mut Window, cx: &mut Context<Self>) -> gpui::Task<()> {
        cx.spawn_in(w, async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let ended = weak.update_in(cx, |this, w, cx| {
                    if !this.slideshow.active() {
                        return true;
                    }
                    let item = &this.slideshow.items[this.slideshow.position.item];
                    // The current tab closed, or the file behind it is gone.
                    let gone = match item.tab() {
                        Some(tab) => this.state.tab(tab).is_none(),
                        None => !item.path().exists(),
                    };
                    if gone {
                        this.report_toast("Slideshow ended: the file is gone", cx);
                        this.stop_slideshow(w, cx);
                        return true;
                    }
                    let pos = this.slideshow.position;
                    if this.slideshow.slide.is_none()
                        && !this.slideshow.failed.contains(&(pos.item, pos.page))
                    {
                        this.load_slideshow_slide(w, cx);
                    }
                    let interval = this.slideshow.seconds;
                    let due = this.slideshow.playing
                        && this.slideshow.slide.is_some()
                        && this
                            .slideshow
                            .shown_at
                            .is_some_and(|at| at.elapsed() >= Duration::from_secs(interval));
                    if due {
                        this.run_slideshow(SlideshowCommand::Next, w, cx);
                    }
                    false
                });
                if !matches!(ended, Ok(false)) {
                    break;
                }
            }
        })
    }

    /// Record a failed slide position and skip past it (or stop if every
    /// slide in the deck has failed) so the heartbeat never spins.
    fn record_slide_failure(
        &mut self,
        position: SlidePosition,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.slideshow.failed.insert((position.item, position.page));
        self.slideshow.drop_slide(Some(w), cx);
        let item_count = self.slideshow.items.len();
        if item_count == 0 {
            self.stop_slideshow(w, cx);
            return;
        }
        // If every item's first page has failed (or the single item failed),
        // stop cleanly instead of looping forever.
        let all_items_failed = (0..item_count).all(|i| self.slideshow.failed.contains(&(i, 0)));
        if all_items_failed {
            self.report_toast("Slideshow ended: no readable slides", cx);
            self.stop_slideshow(w, cx);
            return;
        }
        self.report_toast("Skipped unreadable slide", cx);
        for _ in 0..item_count {
            self.run_slideshow(SlideshowCommand::Next, w, cx);
            let next = self.slideshow.position;
            if !self.slideshow.failed.contains(&(next.item, next.page)) {
                break;
            }
        }
    }

    /// Kick off the background decode of the slide at the current position.
    fn load_slideshow_slide(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.slideshow.load.is_some() {
            return;
        }
        let position = self.slideshow.position;
        if self
            .slideshow
            .failed
            .contains(&(position.item, position.page))
        {
            return;
        }
        enum Job {
            Pixels {
                path_for_dpi: PathBuf,
                decode: Box<dyn FnOnce() -> Result<image::RgbaImage, String> + Send>,
            },
            Pdf {
                rx: futures::channel::oneshot::Receiver<Result<crate::pdf::RasterBitmap, String>>,
                natural_pt: (f64, f64),
            },
        }
        let Some(item) = self.slideshow.items.get(position.item).cloned() else {
            return;
        };
        let job = match &item {
            SlideItem::Image { tab, path, .. } => {
                let page = position.page;
                let decode = match self.views.get(tab) {
                    Some(crate::tab_view::TabView::Image(view)) => {
                        view.read(cx).slide_job(page).map(|job| job.decode)
                    }
                    _ => None,
                }
                .unwrap_or_else(|| {
                    // The tab has no view yet (or not that page decoded):
                    // decode straight from disk on the background executor.
                    let path = path.clone();
                    Box::new(move || omni_core::media_transforms::decode_upright(&path))
                });
                Job::Pixels {
                    path_for_dpi: path.clone(),
                    decode,
                }
            }
            SlideItem::File(path) => {
                let path = path.clone();
                let path_for_dpi = path.clone();
                Job::Pixels {
                    path_for_dpi,
                    decode: Box::new(move || omni_core::media_transforms::decode_upright(&path)),
                }
            }
            SlideItem::Pdf { tab, .. } => {
                if !self.views.contains_key(tab)
                    && let Some(Resource::Media { path, state }) =
                        self.state.tab(*tab).map(|t| t.resource.clone())
                {
                    let view = crate::tab_view::TabView::media(path, state, *tab, w, cx);
                    self.views.insert(*tab, view);
                }
                let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(tab) else {
                    self.record_slide_failure(position, w, cx);
                    return;
                };
                if view.read(cx).slide_error().is_some() {
                    self.record_slide_failure(position, w, cx);
                    return;
                }
                let page = position.page as u32;
                let Some((rx, natural_pt)) = view.read(cx).spawn_slide_raster(page) else {
                    // Still probing on the PDF worker; retry on the next tick.
                    return;
                };
                Job::Pdf { rx, natural_pt }
            }
        };
        let definition = cx.global::<Preferences>().0.actual_size;
        let metrics = display_metrics(w, cx);
        self.slideshow.load = Some(cx.spawn_in(w, async move |weak, cx| {
            let frame = match job {
                Job::Pixels {
                    path_for_dpi,
                    decode,
                } => {
                    let work = cx.background_executor().spawn(async move {
                        let dpi = presentation::image_dpi(&path_for_dpi);
                        decode().map(|pixels| {
                            let dimensions = pixels.dimensions();
                            (
                                crate::viewer::rgba_to_render_image(cap_slide(pixels)),
                                dimensions,
                                dpi,
                            )
                        })
                    });
                    match work.await {
                        Ok((image, dimensions, dpi)) => {
                            let unit = image_points_per_pixel(definition, metrics, dpi);
                            Some(SlideFrame {
                                image,
                                natural: (
                                    f64::from(dimensions.0) * unit,
                                    f64::from(dimensions.1) * unit,
                                ),
                                dpi,
                            })
                        }
                        Err(_) => None,
                    }
                }
                Job::Pdf { rx, natural_pt } => match rx.await {
                    Ok(Ok(bitmap)) => bitmap.into_rgba_image().map(|pixels| SlideFrame {
                        image: crate::viewer::rgba_to_render_image(pixels),
                        natural: natural_pt,
                        dpi: None,
                    }),
                    _ => None,
                },
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                this.slideshow.load = None;
                if this.slideshow.active() && this.slideshow.position == position {
                    match frame {
                        Some(next) => {
                            this.slideshow.drop_slide(Some(w), cx);
                            this.slideshow.slide = Some(next);
                            this.slideshow.shown_at = Some(Instant::now());
                            cx.notify();
                        }
                        None => {
                            this.record_slide_failure(position, w, cx);
                        }
                    }
                } else if let Some(stale) = frame {
                    cx.drop_image(stale.image, Some(w));
                }
            });
        }));
    }

    /// The full-screen overlay element, drawn above every pane and below
    /// the command palette. It owns keyboard focus while showing, so the
    /// slideshow bindings win and the hidden tab's own keys stay quiet.
    pub(super) fn slideshow_overlay(&self, w: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.slideshow.active() {
            return None;
        }
        let settings = &cx.global::<Preferences>().0;
        let viewport = (
            f64::from(w.viewport_size().width),
            f64::from(w.viewport_size().height),
        );
        let slide = match &self.slideshow.slide {
            Some(frame) => {
                let (x, y, dw, dh) = slide_rect(
                    frame.natural,
                    viewport,
                    self.slideshow.size,
                    self.slideshow.pan,
                );
                div()
                    .absolute()
                    .left(px(x as f32))
                    .top(px(y as f32))
                    .child(
                        img(frame.image.clone())
                            .id("slideshow-slide")
                            .object_fit(gpui::ObjectFit::Fill)
                            .w(px(dw as f32))
                            .h(px(dh as f32)),
                    )
                    .into_any_element()
            }
            None => div().into_any_element(),
        };
        let ordinal = self.slideshow.ordinal();
        let state = match (self.slideshow.playing, self.slideshow.size) {
            (true, SlideSize::Fit) => format!("Playing · {} s · Fit", self.slideshow.seconds),
            (false, SlideSize::Fit) => format!("Paused · {} s · Fit", self.slideshow.seconds),
            (true, SlideSize::Actual) => format!("Playing · {} s · Actual", self.slideshow.seconds),
            (false, SlideSize::Actual) => format!("Paused · {} s · Actual", self.slideshow.seconds),
        };
        Some(
            div()
                .id("slideshow")
                .role(gpui::Role::Dialog)
                .aria_label("Slideshow")
                .a11y_synthetic_children(|builder| builder.parent_node().set_modal())
                .key_context("Slideshow")
                .track_focus(&self.slideshow.focus)
                .absolute()
                .inset_0()
                .bg(canvas_color_for_show(&settings))
                .child(slide)
                .child(
                    div()
                        .absolute()
                        .bottom_3()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().border.opacity(0.4))
                                .bg(gpui::black().opacity(0.55))
                                .text_color(gpui::white())
                                .text_size(px(12.))
                                .child(gpui::Text::new(
                                    "slideshow-state".into(),
                                    format!("{ordinal} · {state}").into(),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl SlideShow {
    /// 1-based position over the whole deck, for the HUD. Unprobed tabs
    /// count as one page until they load.
    fn ordinal(&self) -> String {
        let pages_of = |item: &SlideItem| match item {
            SlideItem::Image {
                pages: Some(pages), ..
            } => *pages,
            SlideItem::Pdf {
                pages: Some(pages), ..
            } => *pages as usize,
            _ => 1,
        };
        let before: usize = self.items[..self.position.item.min(self.items.len())]
            .iter()
            .map(pages_of)
            .sum();
        let total: usize = self.items.iter().map(pages_of).sum();
        let here = self
            .items
            .get(self.position.item)
            .map(pages_of)
            .unwrap_or(1);
        let index = before + self.position.page.min(here.saturating_sub(1));
        format!("{}/{}", index + 1, total.max(1))
    }
}

/// The slideshow canvas is always the darkest neutral, whatever the viewer
/// preference: a presentation wants its slides to carry the colour.
fn canvas_color_for_show(settings: &omni_core::Settings) -> gpui::Hsla {
    gpui::rgb(settings.canvas_background.rgb().unwrap_or(0x000000)).into()
}

/// Cap a decoded slide's memory to the shared image budget: oversized
/// slides show thumbnail-quality rather than refusing to present.
fn cap_slide(pixels: image::RgbaImage) -> image::RgbaImage {
    use omni_core::media_transforms::exceeds_pixel_cap;
    let (w, h) = pixels.dimensions();
    if !exceeds_pixel_cap(u64::from(w), u64::from(h)) {
        return pixels;
    }
    let shrink = (50_000_000.0 / f64::from(w) / f64::from(h))
        .sqrt()
        .max(0.01);
    image::imageops::resize(
        &pixels,
        ((f64::from(w) * shrink) as u32).max(1),
        ((f64::from(h) * shrink) as u32).max(1),
        image::imageops::FilterType::Triangle,
    )
}

/// Images of `path`'s folder in listing order, starting at `path`.
fn folder_images(path: &Path) -> Option<Vec<SlideItem>> {
    let entries = crate::files::folder_images_in_listing_order(path.parent()?, path);
    (!entries.is_empty()).then(|| entries.into_iter().map(SlideItem::File).collect())
}
