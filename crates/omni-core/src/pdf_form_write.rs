//! AcroForm value writes over the serialized document (#446).
//!
//! PDFium's setters store a field's value without regenerating its
//! appearance stream, so the value stays invisible, and pdfium-render has
//! no choice or radio write at all. `lopdf` writes the value *and* the
//! appearance here, so every renderer and the flattened copy show it.

use crate::pdf_forms::FormFieldValue;
use lopdf::{
    Dictionary, Document, Object, ObjectId, Stream, decode_text_string, dictionary, text_string,
};
use std::collections::BTreeSet;

const READ_ONLY: i64 = 1;
const MULTILINE: i64 = 1 << 12;
const RADIO: i64 = 1 << 15;
const PUSH_BUTTON: i64 = 1 << 16;
const GONE: &str = "The form field is gone — reopen the document";
const UNREADABLE: &str = "Cannot update the form field";

/// One terminal AcroForm field with its inherited attributes.
struct Field {
    id: ObjectId,
    name: String,
    kind: Vec<u8>,
    flags: i64,
    /// The widget annotations, in control order; a merged field/widget
    /// dictionary is its own only widget.
    widgets: Vec<ObjectId>,
}

/// Set the value of the widget `key` (`full field name#kid index`) and
/// return the new document bytes.
pub fn write_field(bytes: &[u8], key: &str, value: &FormFieldValue) -> Result<Vec<u8>, String> {
    let (name, kid) = key.rsplit_once('#').ok_or(GONE)?;
    let kid: usize = kid.parse().map_err(|_| GONE)?;
    let mut doc = load(bytes)?;
    let field = fields(&doc)
        .into_iter()
        .find(|field| field.name == name && kid < field.widgets.len())
        .ok_or(GONE)?;
    if field.flags & READ_ONLY != 0 {
        return Err("This form field is read-only".to_owned());
    }
    match (field.kind.as_slice(), value) {
        (b"Tx", FormFieldValue::Text(text)) => {
            require_encodable(text)?;
            dict_mut(&mut doc, field.id)?.set("V", text_string(text));
            // A rich value would outrank the plain one in some readers.
            dict_mut(&mut doc, field.id)?.remove(b"RV");
            set_text_appearances(&mut doc, &field, text)?;
        }
        (b"Btn", FormFieldValue::Checked(checked)) if field.flags & PUSH_BUTTON == 0 => {
            set_button(&mut doc, &field, kid, *checked)?;
        }
        (b"Ch", FormFieldValue::Selection(label)) => {
            set_choice(&mut doc, &field, label.as_deref())?
        }
        (b"Ch", FormFieldValue::Text(text)) => set_choice(
            &mut doc,
            &field,
            Some(text).filter(|t| !t.is_empty()).map(|t| &**t),
        )?,
        _ => return Err("That value does not fit this form field".to_owned()),
    }
    save(doc)
}

/// Give every filled field an appearance, so a flatten bakes its value.
pub fn ensure_appearances(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut doc = load(bytes)?;
    for field in fields(&doc) {
        if field
            .widgets
            .iter()
            .all(|&widget| dict(&doc, widget).is_some_and(|w| w.has(b"AP")))
        {
            continue;
        }
        let value = inherited(&doc, field.id, b"V").cloned();
        match field.kind.as_slice() {
            b"Tx" | b"Ch" => {
                let Some(value) = value else { continue };
                let mut text = decode_text_string(&value).unwrap_or_default();
                if field.kind == b"Ch" {
                    text = options(&doc, field.id)
                        .into_iter()
                        .find(|(export, _)| *export == text)
                        .map_or(text, |(_, label)| label);
                }
                if require_encodable(&text).is_ok() {
                    set_text_appearances(&mut doc, &field, &text)?;
                }
            }
            b"Btn" if field.flags & PUSH_BUTTON == 0 => {
                for (index, &widget) in field.widgets.iter().enumerate() {
                    let on = on_state(&doc, widget, index);
                    ensure_button_appearance(&mut doc, widget, &on)?;
                }
            }
            _ => {}
        }
    }
    save(doc)
}

fn load(bytes: &[u8]) -> Result<Document, String> {
    Document::load_mem(bytes).map_err(|_| UNREADABLE.to_owned())
}

fn save(mut doc: Document) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|_| UNREADABLE.to_owned())?;
    Ok(out)
}

fn dict(doc: &Document, id: ObjectId) -> Option<&Dictionary> {
    doc.get_object(id).ok()?.as_dict().ok()
}

fn dict_mut(doc: &mut Document, id: ObjectId) -> Result<&mut Dictionary, String> {
    doc.get_object_mut(id)
        .and_then(Object::as_dict_mut)
        .map_err(|_| UNREADABLE.to_owned())
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

/// `key` on the field or the nearest ancestor that carries it.
fn inherited<'a>(doc: &'a Document, id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut current = dict(doc, id)?;
    for _ in 0..16 {
        if let Ok(value) = current.get(key) {
            return resolve(doc, value);
        }
        current = dict(doc, current.get(b"Parent").ok()?.as_reference().ok()?)?;
    }
    None
}

fn references(doc: &Document, object: Option<&Object>) -> Vec<ObjectId> {
    object
        .and_then(|object| resolve(doc, object))
        .and_then(|object| object.as_array().ok())
        .map(|array| array.iter().filter_map(|o| o.as_reference().ok()).collect())
        .unwrap_or_default()
}

fn fields(doc: &Document) -> Vec<Field> {
    let roots = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|form| resolve(doc, form))
        .and_then(|form| form.as_dict().ok())
        .map(|form| references(doc, form.get(b"Fields").ok()))
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(ObjectId, String)> = roots
        .into_iter()
        .rev()
        .map(|id| (id, String::new()))
        .collect();
    while let Some((id, parent)) = stack.pop() {
        // A cyclic field tree must not hang the worker.
        if !seen.insert(id) {
            continue;
        }
        let Some(node) = dict(doc, id) else { continue };
        let name = match node.get(b"T").ok().and_then(|t| decode_text_string(t).ok()) {
            Some(part) if parent.is_empty() => part,
            Some(part) => format!("{parent}.{part}"),
            None => parent,
        };
        let kids = references(doc, node.get(b"Kids").ok());
        if kids
            .iter()
            .any(|&kid| dict(doc, kid).is_some_and(|kid| kid.has(b"T")))
        {
            stack.extend(kids.into_iter().rev().map(|kid| (kid, name.clone())));
            continue;
        }
        let Some(kind) = inherited(doc, id, b"FT").and_then(|t| t.as_name().ok()) else {
            continue;
        };
        out.push(Field {
            id,
            name,
            kind: kind.to_vec(),
            flags: inherited(doc, id, b"Ff")
                .and_then(|f| f.as_i64().ok())
                .unwrap_or(0),
            widgets: if kids.is_empty() { vec![id] } else { kids },
        });
    }
    out
}

/// WinAnsi code of one character, when the built-in font can show it.
fn win_ansi(c: char) -> Option<u8> {
    match c {
        ' '..='~' | '\u{a0}'..='\u{ff}' => Some(c as u8),
        '€' => Some(0x80),
        '‚' => Some(0x82),
        '„' => Some(0x84),
        '…' => Some(0x85),
        'Š' => Some(0x8a),
        'Œ' => Some(0x8c),
        'Ž' => Some(0x8e),
        '‘' => Some(0x91),
        '’' => Some(0x92),
        '“' => Some(0x93),
        '”' => Some(0x94),
        '•' => Some(0x95),
        '–' => Some(0x96),
        '—' => Some(0x97),
        '™' => Some(0x99),
        'š' => Some(0x9a),
        'œ' => Some(0x9c),
        'ž' => Some(0x9e),
        'Ÿ' => Some(0x9f),
        _ => None,
    }
}

/// Whether the built-in appearance font can show every character; a value
/// that would be stored but drawn as blanks is refused up front.
pub fn require_encodable(text: &str) -> Result<(), String> {
    match text
        .chars()
        .find(|&c| !matches!(c, '\r' | '\n' | '\t') && win_ansi(c).is_none())
    {
        Some(c) => Err(format!(
            "Form fields accept Latin characters only; \"{c}\" is not supported"
        )),
        None => Ok(()),
    }
}

/// `(width, height)` of a widget and the matrix its `/MK /R` rotation asks for.
fn widget_box(doc: &Document, widget: ObjectId) -> Result<(f32, f32, Vec<Object>), String> {
    let node = dict(doc, widget).ok_or(UNREADABLE)?;
    let rect: Vec<f32> = node
        .get(b"Rect")
        .ok()
        .and_then(|r| resolve(doc, r))
        .and_then(|r| r.as_array().ok())
        .map(|a| a.iter().filter_map(|n| n.as_float().ok()).collect())
        .unwrap_or_default();
    let [x0, y0, x1, y1] = rect[..] else {
        return Err(UNREADABLE.to_owned());
    };
    let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
    let rotation = node
        .get(b"MK")
        .ok()
        .and_then(|mk| resolve(doc, mk))
        .and_then(|mk| mk.as_dict().ok())
        .and_then(|mk| mk.get(b"R").ok())
        .and_then(|r| r.as_i64().ok())
        .unwrap_or(0)
        .rem_euclid(360);
    let (width, height, m) = match rotation {
        90 => (h, w, [0., 1., -1., 0., w, 0.]),
        180 => (w, h, [-1., 0., 0., -1., w, h]),
        270 => (h, w, [0., -1., 1., 0., 0., h]),
        _ => (w, h, [1., 0., 0., 1., 0., 0.]),
    };
    Ok((width, height, m.into_iter().map(Object::from).collect()))
}

/// The font size the field's `/DA` asks for; `0` (auto) reads as `None`.
fn declared_size(doc: &Document, field: ObjectId) -> Option<f32> {
    let da = inherited(doc, field, b"DA")?.as_str().ok()?;
    let mut tokens = std::str::from_utf8(da).ok()?.split_whitespace().rev();
    tokens.find(|t| *t == "Tf")?;
    tokens.next()?.parse().ok().filter(|size| *size > 0.0)
}

fn form_stream(
    width: f32,
    height: f32,
    matrix: Vec<Object>,
    extra: Dictionary,
    content: Vec<u8>,
) -> Stream {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), width.into(), height.into()],
        "Matrix" => matrix,
    };
    for (key, value) in extra.iter() {
        dict.set(key.clone(), value.clone());
    }
    Stream::new(dict, content)
}

fn set_text_appearances(doc: &mut Document, field: &Field, text: &str) -> Result<(), String> {
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let multiline = field.kind == b"Tx" && field.flags & MULTILINE != 0;
    for &widget in &field.widgets {
        let (width, height, matrix) = widget_box(doc, widget)?;
        let size = declared_size(doc, field.id).unwrap_or_else(|| {
            if multiline {
                10.0
            } else {
                (height * 0.65).clamp(4.0, 12.0)
            }
        });
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = if multiline {
            normalized.split('\n').collect()
        } else {
            vec![&normalized]
        };
        let mut y = if multiline {
            height - size
        } else {
            ((height - size) / 2.0 + size * 0.22).max(1.0)
        };
        let mut content = b"/Tx BMC q BT ".to_vec();
        content.extend_from_slice(format!("/Helv {size} Tf 0 g\n").as_bytes());
        for line in lines {
            content.extend_from_slice(format!("1 0 0 1 2 {y} Tm (").as_bytes());
            for byte in line.chars().filter_map(win_ansi) {
                if matches!(byte, b'(' | b')' | b'\\') {
                    content.push(b'\\');
                }
                content.push(byte);
            }
            content.extend_from_slice(b") Tj\n");
            y -= size * 1.15;
        }
        content.extend_from_slice(b"ET Q EMC");
        let resources = dictionary! {
            "Resources" => dictionary! { "Font" => dictionary! { "Helv" => font } },
        };
        let appearance = doc.add_object(form_stream(width, height, matrix, resources, content));
        dict_mut(doc, widget)?.set("AP", dictionary! { "N" => appearance });
    }
    Ok(())
}

/// The widget's own "on" appearance name; a widget without one gets `Yes`
/// (first control) or its control index.
fn on_state(doc: &Document, widget: ObjectId, index: usize) -> Vec<u8> {
    dict(doc, widget)
        .and_then(|w| w.get(b"AP").ok())
        .and_then(|ap| resolve(doc, ap))
        .and_then(|ap| ap.as_dict().ok())
        .and_then(|ap| ap.get(b"N").ok())
        .and_then(|n| resolve(doc, n))
        .and_then(|n| n.as_dict().ok())
        .and_then(|n| n.iter().map(|(name, _)| name).find(|name| *name != b"Off"))
        .cloned()
        .unwrap_or_else(|| {
            if index == 0 {
                b"Yes".to_vec()
            } else {
                index.to_string().into_bytes()
            }
        })
}

fn ensure_button_appearance(doc: &mut Document, widget: ObjectId, on: &[u8]) -> Result<(), String> {
    if dict(doc, widget).is_some_and(|w| w.has(b"AP")) {
        return Ok(());
    }
    let (width, height, matrix) = widget_box(doc, widget)?;
    let mark = format!(
        "q 0 G {} w {} {} m {} {} l {} {} l S Q",
        height * 0.12,
        width * 0.2,
        height * 0.5,
        width * 0.42,
        height * 0.25,
        width * 0.8,
        height * 0.78,
    );
    let mut stream = |content: Vec<u8>| {
        doc.add_object(form_stream(
            width,
            height,
            matrix.clone(),
            Dictionary::new(),
            content,
        ))
    };
    let checked = stream(mark.into_bytes());
    let off = stream(Vec::new());
    let mut states = dictionary! { "Off" => off };
    states.set(on.to_vec(), checked);
    dict_mut(doc, widget)?.set("AP", dictionary! { "N" => states });
    Ok(())
}

fn set_button(doc: &mut Document, field: &Field, kid: usize, checked: bool) -> Result<(), String> {
    let states: Vec<Vec<u8>> = field
        .widgets
        .iter()
        .enumerate()
        .map(|(index, &widget)| on_state(doc, widget, index))
        .collect();
    let chosen = states[kid].clone();
    for (index, (&widget, state)) in field.widgets.iter().zip(&states).enumerate() {
        ensure_button_appearance(doc, widget, state)?;
        // Checkboxes sharing one export name move together; radio kids
        // are exclusive.
        let same = index == kid || (field.flags & RADIO == 0 && *state == chosen);
        let shown = if checked && same {
            state.clone()
        } else {
            b"Off".to_vec()
        };
        dict_mut(doc, widget)?.set("AS", Object::Name(shown));
    }
    let value = if checked { chosen } else { b"Off".to_vec() };
    dict_mut(doc, field.id)?.set("V", Object::Name(value));
    Ok(())
}

/// `(export value, label)` pairs of a choice field.
fn options(doc: &Document, field: ObjectId) -> Vec<(String, String)> {
    let text = |o: &Object| resolve(doc, o).and_then(|o| decode_text_string(o).ok());
    inherited(doc, field, b"Opt")
        .and_then(|o| o.as_array().ok())
        .map(|array| {
            array
                .iter()
                .filter_map(|entry| match resolve(doc, entry)? {
                    Object::Array(pair) if pair.len() == 2 => {
                        Some((text(&pair[0])?, text(&pair[1])?))
                    }
                    single => text(single).map(|t| (t.clone(), t)),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn set_choice(doc: &mut Document, field: &Field, label: Option<&str>) -> Result<(), String> {
    let selected = match label {
        Some(label) => Some(
            options(doc, field.id)
                .into_iter()
                .enumerate()
                .find(|(_, (_, shown))| shown == label)
                .ok_or("That value does not fit this form field")?,
        ),
        None => None,
    };
    if let Some(label) = label {
        require_encodable(label)?;
    }
    let node = dict_mut(doc, field.id)?;
    match &selected {
        Some((index, (export, _))) => {
            node.set("V", text_string(export));
            node.set("I", vec![Object::Integer(*index as i64)]);
        }
        None => {
            node.remove(b"V");
            node.remove(b"I");
        }
    }
    set_text_appearances(doc, field, label.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let rect = |y: i64, w: i64| -> Object {
            vec![72.into(), y.into(), (72 + w).into(), (y + 14).into()].into()
        };
        let text = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("FullName"), "Rect" => rect(600, 200),
        });
        let check = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Btn",
            "T" => Object::string_literal("Agree"), "Rect" => rect(560, 14),
        });
        let combo = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Ch", "Ff" => 1 << 17,
            "T" => Object::string_literal("Size"), "Rect" => rect(520, 100),
            "Opt" => vec![
                Object::Array(vec![Object::string_literal("s"), Object::string_literal("Small")]),
                Object::Array(vec![Object::string_literal("l"), Object::string_literal("Large")]),
            ],
        });
        let parent = doc.new_object_id();
        let kids: Vec<Object> = [72, 100]
            .into_iter()
            .map(|x| {
                doc.add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "Widget", "Parent" => parent,
                    "Rect" => vec![x.into(), 480.into(), (x + 12).into(), 492.into()],
                })
                .into()
            })
            .collect();
        doc.objects.insert(
            parent,
            Object::Dictionary(dictionary! {
                "FT" => "Btn", "Ff" => 1 << 15,
                "T" => Object::string_literal("Pick"), "Kids" => kids,
            }),
        );
        let locked = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "Ff" => 1,
            "T" => Object::string_literal("Total"), "Rect" => rect(440, 100),
        });
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }),
        );
        let form = doc.add_object(dictionary! {
            "Fields" => vec![text.into(), check.into(), combo.into(), parent.into(), locked.into()],
        });
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages, "AcroForm" => form,
        });
        doc.trailer.set("Root", catalog);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    fn named<'a>(doc: &'a Document, name: &str) -> &'a Dictionary {
        doc.objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .find(|dict| {
                dict.get(b"T")
                    .and_then(Object::as_str)
                    .is_ok_and(|t| t == name.as_bytes())
            })
            .unwrap()
    }

    fn normal_appearance<'a>(doc: &'a Document, dict: &'a Dictionary) -> &'a Object {
        let ap = dict.get(b"AP").unwrap().as_dict().unwrap();
        doc.dereference(ap.get(b"N").unwrap()).unwrap().1
    }

    fn content(stream: &Stream) -> String {
        String::from_utf8_lossy(&stream.content).into_owned()
    }

    fn write(bytes: &[u8], key: &str, value: FormFieldValue) -> Document {
        Document::load_mem(&write_field(bytes, key, &value).unwrap()).unwrap()
    }

    #[test]
    fn text_writes_value_and_visible_appearance() {
        let doc = write(
            &form_pdf(),
            "FullName#0",
            FormFieldValue::Text("Ada (Lovelace)".into()),
        );
        let field = named(&doc, "FullName");
        assert_eq!(
            field.get(b"V").unwrap().as_str().unwrap(),
            b"Ada (Lovelace)"
        );
        let stream = normal_appearance(&doc, field).as_stream().unwrap();
        assert!(content(stream).contains(r"(Ada \(Lovelace\)) Tj"));
    }

    #[test]
    fn text_outside_the_built_in_font_is_refused_not_mangled() {
        assert_eq!(
            write_field(
                &form_pdf(),
                "FullName#0",
                &FormFieldValue::Text("名前".into())
            ),
            Err("Form fields accept Latin characters only; \"名\" is not supported".to_owned())
        );
    }

    #[test]
    fn checkbox_sets_value_and_state_both_ways() {
        let on = write_field(&form_pdf(), "Agree#0", &FormFieldValue::Checked(true)).unwrap();
        let doc = Document::load_mem(&on).unwrap();
        let field = named(&doc, "Agree");
        assert_eq!(field.get(b"V").unwrap().as_name().unwrap(), b"Yes");
        assert_eq!(field.get(b"AS").unwrap().as_name().unwrap(), b"Yes");
        assert!(
            normal_appearance(&doc, field)
                .as_dict()
                .unwrap()
                .has(b"Yes")
        );
        let doc = write(&on, "Agree#0", FormFieldValue::Checked(false));
        assert_eq!(
            named(&doc, "Agree").get(b"AS").unwrap().as_name().unwrap(),
            b"Off"
        );
    }

    #[test]
    fn radio_selection_moves_within_the_group() {
        let states = |doc: &Document| -> Vec<Vec<u8>> {
            named(doc, "Pick")
                .get(b"Kids")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|kid| {
                    let kid = doc.dereference(kid).unwrap().1.as_dict().unwrap();
                    kid.get(b"AS").unwrap().as_name().unwrap().to_vec()
                })
                .collect()
        };
        let first = write_field(&form_pdf(), "Pick#0", &FormFieldValue::Checked(true)).unwrap();
        let doc = write(&first, "Pick#1", FormFieldValue::Checked(true));
        assert_eq!(states(&doc), [b"Off".to_vec(), b"1".to_vec()]);
        assert_eq!(
            named(&doc, "Pick").get(b"V").unwrap().as_name().unwrap(),
            b"1"
        );
    }

    #[test]
    fn choice_stores_the_export_value_and_shows_the_label() {
        let large = write_field(
            &form_pdf(),
            "Size#0",
            &FormFieldValue::Selection(Some("Large".into())),
        )
        .unwrap();
        let doc = Document::load_mem(&large).unwrap();
        let field = named(&doc, "Size");
        assert_eq!(field.get(b"V").unwrap().as_str().unwrap(), b"l");
        let stream = normal_appearance(&doc, field).as_stream().unwrap();
        assert!(content(stream).contains("(Large) Tj"));
        let doc = write(&large, "Size#0", FormFieldValue::Selection(None));
        assert!(!named(&doc, "Size").has(b"V"));
    }

    #[test]
    fn unknown_and_read_only_fields_refuse() {
        let text = FormFieldValue::Text("x".into());
        assert_eq!(
            write_field(&form_pdf(), "Missing#0", &text),
            Err("The form field is gone — reopen the document".to_owned())
        );
        assert_eq!(
            write_field(&form_pdf(), "Total#0", &text),
            Err("This form field is read-only".to_owned())
        );
    }

    #[test]
    fn ensure_appearances_covers_values_stored_without_one() {
        let mut doc = Document::load_mem(&form_pdf()).unwrap();
        for object in doc.objects.values_mut() {
            if let Ok(dict) = object.as_dict_mut()
                && dict
                    .get(b"T")
                    .and_then(Object::as_str)
                    .is_ok_and(|t| t == b"FullName")
            {
                dict.set("V", Object::string_literal("Grace"));
            }
        }
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let doc = Document::load_mem(&ensure_appearances(&bytes).unwrap()).unwrap();
        let stream = normal_appearance(&doc, named(&doc, "FullName"))
            .as_stream()
            .unwrap();
        assert!(content(stream).contains("(Grace) Tj"));
    }
}
