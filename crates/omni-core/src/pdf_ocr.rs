//! Searchable-PDF text layer (#584): recognized text drawn invisibly (`3 Tr`)
//! over a scan in an embedded Unicode `Type0` font. Boxes are given as the
//! reader sees the page, so `/Rotate` and `/CropBox` are handled once, by
//! [`PageFrame`](crate::pdf_stamp::PageFrame).

use lopdf::Document;

use crate::pdf_stamp::{FontChoice, font::Fonts, write};

/// Recognized text and where it sits: fractions of the page as displayed,
/// origin bottom-left (Vision's convention).
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// `bytes` with an invisible text layer on each `(zero-based page, spans)`.
pub fn add_text_layer(bytes: &[u8], pages: &[(usize, Vec<Span>)]) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(bytes).map_err(|_| "Cannot safely rewrite this PDF")?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Protected PDF · it can't be changed".into());
    }
    let ids: Vec<_> = doc.get_pages().into_values().collect();
    let mut fonts = Fonts::default();
    let mut drawn = Vec::new();
    for (index, spans) in pages {
        let &page = ids.get(*index).ok_or("No such page")?;
        let (width, height) = write::frame(&doc, page).visual_size();
        let mut ops = String::from("3 Tr\n");
        for span in spans {
            let (w, h) = (span.width * width, span.height * height);
            if span.text.trim().is_empty() || w <= 0. || h <= 0. {
                continue;
            }
            let run = fonts.shape(&mut doc, FontChoice::default(), &span.text)?;
            // Size the run to the box height, then stretch it to the width.
            let size = h / run.height(1.);
            let advance = run.width(size);
            if advance <= 0. {
                continue;
            }
            ops.push_str(&format!(
                "q {:.5} 0 0 1 {:.3} {:.3} cm\n{}Q\n",
                w / advance,
                span.x * width,
                span.y * height,
                run.draw_joined(&fonts, size),
            ));
        }
        drawn.push((page, ops));
    }
    let resources = [("Font", fonts.resources())];
    for (page, ops) in drawn {
        write::attach(&mut doc, page, &ops, false, &resources)?;
    }
    fonts.embed(&mut doc)?;
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the searchable PDF")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Object, dictionary};

    /// A blank page, 700×900, cropped to 400×600 at (50, 60).
    fn page(turn: i64) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let tree = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => tree,
            "MediaBox" => vec![0.into(), 0.into(), 700.into(), 900.into()],
            "CropBox" => vec![50.into(), 60.into(), 450.into(), 660.into()],
            "Rotate" => turn,
        });
        doc.objects.insert(
            tree,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    /// Where the layer's origin and its x axis's direction land in user space.
    fn placement(bytes: &[u8]) -> ((f64, f64), (f64, f64)) {
        let doc = Document::load_mem(bytes).unwrap();
        let id = doc.get_pages()[&1];
        let content = lopdf::content::Content::decode(&doc.get_page_content(id)).unwrap();
        let matrices: Vec<Vec<f64>> = content
            .operations
            .iter()
            .filter(|op| op.operator == "cm")
            .map(|op| {
                op.operands
                    .iter()
                    .map(|v| f64::from(v.as_float().unwrap()))
                    .collect()
            })
            .collect();
        let [frame, line] = &matrices[..] else {
            panic!("{matrices:?}")
        };
        let origin = (
            frame[0] * line[4] + frame[2] * line[5] + frame[4],
            frame[1] * line[4] + frame[3] * line[5] + frame[5],
        );
        (origin, (frame[0], frame[1]))
    }

    #[test]
    fn a_box_on_the_displayed_page_maps_through_rotate_and_cropbox() {
        // Box origin at 10% across and 80% up the page as displayed.
        let span = Span {
            text: "x".into(),
            x: 0.1,
            y: 0.8,
            width: 0.5,
            height: 0.05,
        };
        // Worked by hand: origin in user space, and which way text runs.
        for (turn, origin, along) in [
            (0, (90., 540.), (1., 0.)),
            (90, (130., 120.), (0., 1.)),
            (180, (410., 180.), (-1., 0.)),
            (270, (370., 600.), (0., -1.)),
        ] {
            let bytes = add_text_layer(&page(turn), &[(0, vec![span.clone()])]).unwrap();
            assert_eq!(placement(&bytes), (origin, along), "turn {turn}");
        }
    }
}
