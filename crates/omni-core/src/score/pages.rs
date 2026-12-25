//! Which measure is where on the engraved pages.
//!
//! [`tag_measures`] gives every measure an id the engraver carries into its
//! SVG, and [`measure_boxes`] reads the ids and positions back. Counting
//! measures instead would drift: the engraver prints a multi-measure rest as
//! one measure.

use roxmltree::Node;

const ID: &str = "omni-measure-";

/// The measure an id made by [`tag_measures`] names.
pub(super) fn measure_index(id: &str) -> Option<usize> {
    id.strip_prefix(ID)?.parse().ok()
}

/// The document from [`super::Reading::engravable`] with each measure's index
/// into [`super::Score::measures`] as its `id`.
pub fn tag_measures(engravable: &str) -> String {
    let Ok(doc) = super::read::parse(engravable) else {
        return engravable.to_owned();
    };
    let mut out = String::with_capacity(engravable.len() + engravable.len() / 16);
    let mut copied = 0;
    let parts = doc.root_element().children();
    for part in parts.filter(|n| n.has_tag_name("part")) {
        let measures = part.children().filter(|n| n.has_tag_name("measure"));
        for (index, measure) in measures.enumerate() {
            // The name as written may carry a prefix.
            let start = measure.range().start;
            let name_end = start + super::read::name_len(&engravable[start..]);
            out.push_str(&engravable[copied..name_end]);
            out.push_str(&format!(" id=\"{ID}{index}\""));
            copied = name_end;
            // An id of the file's own would be a second one.
            if let Some(old) = measure.attribute_node("id") {
                out.push_str(&engravable[copied..old.range().start]);
                copied = old.range().end;
            }
        }
    }
    out.push_str(&engravable[copied..]);
    out
}

/// A measure's place on its page, as fractions of the page's width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureBox {
    /// Index into [`super::Score::measures`].
    pub measure: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// A notehead's place on its page, as fractions like [`MeasureBox`].
#[derive(Clone, Debug, PartialEq)]
pub struct NoteSpot {
    /// The engraver's id for the note, which the
    /// [`Performance`](super::Performance) knows too.
    pub id: String,
    /// The engraved measure holding it.
    pub measure: usize,
    /// The middle of the notehead.
    pub x: f64,
    pub y: f64,
}

/// What is where on one engraved page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngravedPage {
    /// In order, each spanning its staves.
    pub measures: Vec<MeasureBox>,
    pub notes: Vec<NoteSpot>,
}

/// The measures on one engraved page, in order, each spanning its staves.
pub fn measure_boxes(svg: &str) -> Vec<MeasureBox> {
    engraved_page(svg).measures
}

/// Half the width of a notehead in the units of a glyph at full scale.
const HALF_NOTEHEAD: f64 = 157.;

/// Read the places of measures and notes from a page's SVG.
pub fn engraved_page(svg: &str) -> EngravedPage {
    let Ok(doc) = super::read::parse(svg) else {
        return EngravedPage::default();
    };
    let has_class = |node: &Node, class: &str| node.attribute("class") == Some(class);
    // The page is drawn inside a nested <svg> with its own units.
    let Some((canvas, view)) = doc.descendants().find_map(|node| {
        let view = numbers(node.attribute("viewBox")?);
        (view.len() == 4 && view[2] > 0. && view[3] > 0.).then_some((node, view))
    }) else {
        return EngravedPage::default();
    };
    let margin = canvas
        .children()
        .find(|n| has_class(n, "page-margin"))
        .and_then(|n| n.attribute("transform"))
        .map(numbers)
        .unwrap_or_default();
    let (left, top) = match margin[..] {
        [x, y, ..] => (x - view[0], y - view[1]),
        _ => (-view[0], -view[1]),
    };
    // The canvas keeps its proportions, centered on the paper. They differ
    // where the engraver shrank an overfull page.
    let side = |name| numbers(doc.root_element().attribute(name).unwrap_or_default());
    let (across, down) = match (&side("width")[..], &side("height")[..]) {
        (&[width], &[height]) if width > 0. && height > 0. => {
            let scale = (width / view[2]).min(height / view[3]);
            (scale * view[2] / width, scale * view[3] / height)
        }
        _ => (1., 1.),
    };
    let place = |x: f64, y: f64| {
        (
            (1. - across) / 2. + (x + left) / view[2] * across,
            (1. - down) / 2. + (y + top) / view[3] * down,
        )
    };
    let mut page = EngravedPage::default();
    for node in canvas.descendants().filter(|n| has_class(n, "measure")) {
        let Some(measure) = node.attribute("id").and_then(measure_index) else {
            continue;
        };
        let staves = node.children().filter(|n| has_class(n, "staff"));
        // Staff lines are the paths directly inside a staff.
        let lines = staves
            .flat_map(|staff| staff.children())
            .filter(|n| n.has_tag_name("path"))
            .filter_map(|line| Some(numbers(line.attribute("d")?)));
        let mut edges: Option<[f64; 4]> = None;
        for line in lines {
            let [x0, y0, x1, y1] = line[..] else { continue };
            let [l, t, r, b] = edges.unwrap_or([x0, y0, x1, y1]);
            edges = Some([
                l.min(x0).min(x1),
                t.min(y0).min(y1),
                r.max(x0).max(x1),
                b.max(y0).max(y1),
            ]);
        }
        if let Some([l, t, r, b]) = edges {
            let (x, y) = place(l, t);
            page.measures.push(MeasureBox {
                measure,
                x,
                y,
                width: (r - l) / view[2] * across,
                height: (b - t) / view[3] * down,
            });
        }
        let notes = node.descendants().filter(|n| has_class(n, "note"));
        page.notes.extend(notes.filter_map(|note| {
            let head = note.children().find(|n| has_class(n, "notehead"))?;
            let glyph = head.descendants().find(|n| n.has_tag_name("use"))?;
            let [x, y, scale, ..] = numbers(glyph.attribute("transform")?)[..] else {
                return None;
            };
            let (x, y) = place(x + HALF_NOTEHEAD * scale, y);
            Some(NoteSpot {
                id: note.attribute("id")?.to_owned(),
                measure,
                x,
                y,
            })
        }));
    }
    page
}

fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-')))
        .filter_map(|n| n.parse().ok())
        .collect()
}

/// The measures of every page, filled in as pages are read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageMap {
    pages: Vec<Option<Vec<MeasureBox>>>,
}

impl PageMap {
    pub fn new(pages: usize) -> Self {
        Self {
            pages: vec![None; pages],
        }
    }

    pub fn insert(&mut self, page: usize, boxes: Vec<MeasureBox>) {
        if let Some(slot) = self.pages.get_mut(page) {
            *slot = Some(boxes);
        }
    }

    pub fn is_complete(&self) -> bool {
        self.pages.iter().all(Option::is_some)
    }

    pub fn page(&self, page: usize) -> &[MeasureBox] {
        self.pages
            .get(page)
            .and_then(Option::as_deref)
            .unwrap_or_default()
    }

    /// The page and place of `measure`. One inside a multi-measure rest is
    /// where that rest begins. `None` while the pages read so far leave it
    /// open.
    pub fn locate(&self, measure: usize) -> Option<(usize, MeasureBox)> {
        let mut before = None;
        for (index, page) in self.pages.iter().enumerate() {
            // Pages past a gap could still hold something closer.
            let page = page.as_ref()?;
            for &found in page {
                if found.measure > measure {
                    return before.or(Some((index, found)));
                }
                before = Some((index, found));
                if found.measure == measure {
                    return before;
                }
            }
        }
        before
    }

    /// The first measure that is not wholly above `top`, a fraction of the
    /// height of `page`.
    pub fn first_visible(&self, page: usize, top: f64) -> Option<usize> {
        let here = self.page(page).iter().find(|m| m.y + m.height > top);
        here.or_else(|| self.page(page + 1).first())
            .or_else(|| self.page(page).last())
            .map(|m| m.measure)
    }
}
