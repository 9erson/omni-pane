//! The pages of a document being edited (#671). The workspace owns the text and
//! hands over each finished engraving; the place on the pages stays.

use super::{track::Track, *};

/// A place on the pages, with the geometry it was measured in: docked bars
/// and paper sizes may differ by the time it is returned to.
struct Place {
    page: usize,
    scroll: (f64, f64),
    track: Track,
}

/// Where the reader was before a draft lost those pages.
pub(super) struct Resume {
    place: Place,
    /// The page shown meanwhile. Once the reader leaves it, they have moved
    /// on.
    meanwhile: usize,
}

impl ScoreView {
    /// A view for a document that is already open, blank until
    /// [`Self::show_draft`].
    pub(crate) fn for_document(
        path: PathBuf,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let layout = PdfLayoutMode::default();
        let mut this = Self::build(path, ZoomState::default(), 0, layout, run, window, cx);
        this.hosted = true;
        this
    }

    /// Stop following the file: from here on the pages show a document.
    pub(crate) fn host(&mut self) {
        self.hosted = true;
        // Drops what is being read from disk.
        self.shell.watch.bump();
        self.shell.load.error = None;
    }

    /// Whether the text can be edited: plain MusicXML under a name for text.
    pub(crate) fn has_source(&self) -> bool {
        let plain = self.shell.load.error.is_none() && self.format == ScoreFormat::MusicXml;
        self.hosted || plain && score::has_source_name(self.path())
    }

    /// Whether the text sits in a package, to be extracted before editing.
    pub(crate) fn is_packed(&self) -> bool {
        let load = &self.shell.load;
        load.probed && load.error.is_none() && !self.has_source()
    }

    pub(crate) fn path(&self) -> &Path {
        self.shell.watch.path()
    }

    /// The measure of the problem reported on this line of the source.
    pub(crate) fn problem_measure(&self, line: usize) -> Option<usize> {
        let mut at_line = self.problems.iter().filter(|p| p.line == Some(line));
        at_line.find_map(|p| p.measure)
    }

    /// Show the document at `path`, now `bytes` long. When it cannot be
    /// engraved the pages stay, marked as older than the text.
    pub(crate) fn show_draft(
        &mut self,
        path: &Path,
        bytes: u64,
        engraved: Engraved,
        cx: &mut Context<Self>,
    ) {
        self.shell.watch.set_path(path.to_owned());
        self.shell.load.probed = true;
        self.shell.load.file_size = bytes;
        self.format = ScoreFormat::MusicXml;
        if let (Some(_), Err(error)) = (&self.engraver, &engraved.engraver) {
            self.stale = Some(error.clone());
            self.problems = problems(&engraved.score, &[]);
            self.problems_open &= !self.problems.is_empty();
            cx.notify();
            return;
        }
        self.stale = None;
        let place = (self.is_laid_out() && self.goal.is_none()).then(|| {
            let earlier = self.resume.take();
            match earlier.filter(|r| r.meanwhile == self.page) {
                Some(resume) => resume.place,
                None => Place {
                    page: self.page,
                    scroll: self.scroll_position(),
                    track: self.track(),
                },
            }
        });
        self.show(engraved, cx);
        let Some(place) = place else {
            return;
        };
        if place.page < self.pages() {
            self.page = place.page;
            self.scroll_to(self.track().carry(&place.track, place.scroll, 0.));
        } else {
            self.resume = Some(Resume {
                place,
                meanwhile: self.page,
            });
        }
    }

    pub(super) fn render_stale(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let reason = self.stale.as_ref()?;
        Some(
            div()
                .debug_selector(|| "score-stale".into())
                .flex_none()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .text_size(px(12.))
                .text_color(cx.theme().warning)
                .child(format!("These pages are older than the text. {reason}")),
        )
    }
}
