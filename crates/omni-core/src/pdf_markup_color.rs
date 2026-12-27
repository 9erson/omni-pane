//! The colour of markup annotations, read and changed in the serialized PDF.
//!
//! PDFium answers neither once an annotation has an appearance stream, and
//! pdfium-render then hands it the wrong kind of object, which crashes.

use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::pdf_markup::MarkupColor;

/// PDFium's own mark on an annotation whose appearance it made from the
/// annotation's colour and shape. Showing a page is enough for that.
const GENERATED: &[u8] = b"PDFIUM_HasGeneratedAP";

/// A parsed document to look colours up in.
pub struct Colors {
    doc: Document,
    pages: Vec<ObjectId>,
}

impl Colors {
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let doc = Document::load_mem(bytes).ok()?;
        let pages = doc.get_pages().into_values().collect();
        Some(Self { doc, pages })
    }

    /// The colour stored for annotation `index` of the zero-based `page`, if
    /// it has one.
    pub fn get(&self, page: usize, index: usize) -> Option<MarkupColor> {
        let entry = annotations(&self.doc, *self.pages.get(page)?)?
            .1
            .get(index)?;
        let values = self
            .doc
            .dereference(entry)
            .ok()?
            .1
            .as_dict()
            .ok()?
            .get(b"C")
            .ok()?;
        let values = self.doc.dereference(values).ok()?.1.as_array().ok()?;
        let byte = |i: usize| {
            let value = self.doc.dereference(values.get(i)?).ok()?.1;
            Some((value.as_float().ok()?.clamp(0., 1.) * 255.).round() as u8)
        };
        match values.len() {
            1 => byte(0).map(|v| MarkupColor { r: v, g: v, b: v }),
            3 => Some(MarkupColor {
                r: byte(0)?,
                g: byte(1)?,
                b: byte(2)?,
            }),
            4 => {
                let black = byte(3)?;
                let light = |ink: u8| 255 - ink.saturating_add(black);
                Some(MarkupColor {
                    r: light(byte(0)?),
                    g: light(byte(1)?),
                    b: light(byte(2)?),
                })
            }
            _ => None,
        }
    }
}

/// A page's annotation list, and its object when it has one of its own.
fn annotations(doc: &Document, page: ObjectId) -> Option<(Option<ObjectId>, &Vec<Object>)> {
    let list = doc.get_dictionary(page).ok()?.get(b"Annots").ok()?;
    let (id, list) = doc.dereference(list).ok()?;
    Some((id, list.as_array().ok()?))
}

/// `bytes` with annotation `index` of the zero-based `page` in `color`.
///
/// An appearance PDFium made goes with it, to be made again in the new colour.
/// One another program drew is not ours to redraw, so that is refused.
pub fn recolor(
    bytes: &[u8],
    page: usize,
    index: usize,
    color: MarkupColor,
) -> Result<Vec<u8>, String> {
    const GONE: &str = "The annotation is gone — reopen the document";
    let mut doc = Document::load_mem(bytes).map_err(|_| "Cannot safely rewrite this PDF")?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Protected PDF · it can't be changed".into());
    }
    let page = doc.get_pages().into_values().nth(page).ok_or(GONE)?;
    let (list, entries) = annotations(&doc, page).ok_or(GONE)?;
    let annotation = match entries.get(index).ok_or(GONE)? {
        Object::Reference(id) => doc.get_dictionary_mut(*id),
        // Written into the list itself.
        _ => match list {
            Some(id) => doc.get_object_mut(id),
            None => doc
                .get_dictionary_mut(page)
                .and_then(|page| page.get_mut(b"Annots")),
        }
        .and_then(Object::as_array_mut)
        .and_then(|entries| entries[index].as_dict_mut()),
    }
    .map_err(|_| GONE)?;
    paint(annotation, color)?;
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot recolor the annotation")?;
    Ok(out)
}

fn paint(annotation: &mut Dictionary, color: MarkupColor) -> Result<(), String> {
    let generated = annotation
        .get(GENERATED)
        .and_then(Object::as_bool)
        .unwrap_or(false);
    if annotation.has(b"AP") && !generated {
        return Err("Another program drew this annotation, so its color cannot be changed".into());
    }
    annotation.remove(b"AP");
    annotation.remove(GENERATED);
    let values = [color.r, color.g, color.b];
    annotation.set(
        "C",
        Object::Array(values.map(|v| (f32::from(v) / 255.).into()).to_vec()),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    const BLUE: MarkupColor = MarkupColor {
        r: 0,
        g: 51,
        b: 255,
    };

    /// One page whose list holds `annotations`; `inline` puts them, and the
    /// list, straight into the page.
    fn pdf(annotations: Vec<Dictionary>, inline: bool) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let entries: Vec<Object> = annotations
            .into_iter()
            .map(|a| match inline {
                true => a.into(),
                false => doc.add_object(a).into(),
            })
            .collect();
        let list = match inline {
            true => entries.into(),
            false => Object::Reference(doc.add_object(entries)),
        };
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Annots" => list,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into(),
        );
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    fn highlight() -> Dictionary {
        dictionary! {
            "Type" => "Annot", "Subtype" => "Highlight",
            "C" => vec![1.into(), 0.into(), 0.into()],
        }
    }

    fn drawn(generated: bool) -> Dictionary {
        let mut annotation = highlight();
        annotation.set("AP", dictionary! { "N" => Dictionary::new() });
        if generated {
            annotation.set("PDFIUM_HasGeneratedAP", true);
        }
        annotation
    }

    #[test]
    fn a_plain_or_generated_annotation_takes_the_color_and_its_neighbor_does_not() {
        for inline in [false, true] {
            let bytes = pdf(vec![highlight(), drawn(true)], inline);
            let out = recolor(&bytes, 0, 1, BLUE).unwrap();
            let colors = Colors::read(&out).unwrap();
            assert_eq!(colors.get(0, 1), Some(BLUE));
            assert_eq!(colors.get(0, 0), Some(MarkupColor { r: 255, g: 0, b: 0 }));
            let (_, list) = annotations(&colors.doc, colors.pages[0]).unwrap();
            let (_, changed) = colors.doc.dereference(&list[1]).unwrap();
            assert!(!changed.as_dict().unwrap().has(b"AP"), "made again");
        }
    }

    #[test]
    fn every_color_space_reads_as_rgb_and_no_color_as_none() {
        let read = |values: Option<Vec<Object>>| {
            let mut annotation = highlight();
            annotation.remove(b"C");
            if let Some(values) = values {
                annotation.set("C", values);
            }
            let colors = Colors::read(&pdf(vec![annotation], false)).unwrap();
            colors.get(0, 0).map(|c| (c.r, c.g, c.b))
        };
        let of = |values: &[i64]| read(Some(values.iter().map(|&v| v.into()).collect()));
        assert_eq!(of(&[0, 1, 1, 0]), Some((255, 0, 0)));
        assert_eq!(of(&[1, 0, 0, 1]), Some((0, 0, 0)));
        assert_eq!(of(&[0, 0, 1]), Some((0, 0, 255)));
        assert_eq!(of(&[1]), Some((255, 255, 255)));
        assert_eq!(of(&[]), None);
        assert_eq!(read(None), None);
    }

    #[test]
    fn an_appearance_from_another_program_is_kept() {
        let bytes = pdf(vec![drawn(false)], false);
        assert!(recolor(&bytes, 0, 0, BLUE).is_err());
        assert!(recolor(&bytes, 0, 1, BLUE).is_err(), "no such annotation");
        assert!(recolor(&bytes, 1, 0, BLUE).is_err(), "no such page");
    }
}
