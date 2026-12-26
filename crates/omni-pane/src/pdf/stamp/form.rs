//! The stamp panels' fields, and the pure reading of their values into a
//! [`Rewrite`].

#[cfg(test)]
use crate::text_input::SetText as _;
use std::collections::BTreeMap;

use super::super::*;
use super::labels::Row;
use omni_core::convert::parse_color_hex;
use omni_core::pdf_stamp::{
    FontChoice, FontFamily, HeaderFooter, ImageWidth, LabelStyle, Layer, Mark, Rewrite, Watermark,
    ZONES,
};
use omni_core::watermark::{Anchor, Placement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Kind {
    Watermark,
    Labels,
    Numbers,
}

impl Kind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Watermark => "Add Watermark",
            Self::Labels => "Edit Page Labels",
            Self::Numbers => "Add Page Numbers, Headers & Footers",
        }
    }
}

/// Field key to value.
pub(super) type Values = BTreeMap<&'static str, String>;

/// Facts about the document that templates read.
pub(super) struct Context {
    pub(super) filename: String,
    pub(super) date: String,
}

impl Context {
    pub(super) fn of(path: &Path) -> Self {
        let date = crate::inspector::local_time(std::time::SystemTime::now())
            .and_then(|t| t.get(..10).map(str::to_owned))
            .unwrap_or_default();
        Self {
            filename: path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            date,
        }
    }
}

const ZONE_KEYS: [&str; 6] = ["tl", "tc", "tr", "bl", "bc", "br"];

enum Control {
    Text(Entity<InputState>),
    /// Value and label per option.
    Choice(&'static [(&'static str, &'static str)], usize),
}

struct Field {
    key: &'static str,
    label: &'static str,
    control: Control,
}

pub(in super::super) struct Form {
    pub(super) kind: Kind,
    fields: Vec<Field>,
    /// The page-label ranges; `None` until the document's are read.
    pub(super) rows: Option<Vec<Row>>,
}

pub(super) fn style_label(style: LabelStyle) -> &'static str {
    match style {
        LabelStyle::Decimal => "1, 2, 3",
        LabelStyle::RomanLower => "i, ii, iii",
        LabelStyle::RomanUpper => "I, II, III",
        LabelStyle::LettersLower => "a, b, c",
        LabelStyle::LettersUpper => "A, B, C",
        LabelStyle::PrefixOnly => "Prefix only",
    }
}

const POSITIONS: &[(&str, &str)] = &[
    ("center", "Center"),
    ("top-left", "↖"),
    ("top", "↑"),
    ("top-right", "↗"),
    ("left", "←"),
    ("right", "→"),
    ("bottom-left", "↙"),
    ("bottom", "↓"),
    ("bottom-right", "↘"),
    ("tile", "Tiled Mosaic"),
];
const YES_NO: &[(&str, &str)] = &[("no", "Off"), ("yes", "On")];
pub(super) const FAMILIES: &[(&str, &str)] =
    &[("sans", "Sans"), ("serif", "Serif"), ("mono", "Mono")];

/// Declares a form's fields as `(key, label, control)`.
struct Builder<'a, 'b, 'c> {
    fields: Vec<Field>,
    window: &'a mut Window,
    cx: &'b mut gpui::Context<'c, PdfView>,
}

impl Builder<'_, '_, '_> {
    fn text(&mut self, key: &'static str, label: &'static str, value: &str) {
        let value = value.to_owned();
        let input = self
            .cx
            .new(|cx| InputState::new(self.window, cx).default_value(value));
        self.cx
            .subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        self.fields.push(Field {
            key,
            label,
            control: Control::Text(input),
        });
    }

    fn choice(
        &mut self,
        key: &'static str,
        label: &'static str,
        options: &'static [(&'static str, &'static str)],
    ) {
        self.fields.push(Field {
            key,
            label,
            control: Control::Choice(options, 0),
        });
    }
}

impl Form {
    pub(super) fn new(
        kind: Kind,
        batch: bool,
        window: &mut Window,
        cx: &mut gpui::Context<PdfView>,
    ) -> Self {
        let mut b = Builder {
            fields: Vec::new(),
            window,
            cx,
        };
        match kind {
            Kind::Labels => {}
            Kind::Numbers => {
                let defaults = if batch {
                    ["", "", "", "", "", "EXHIBIT-{n:06}"]
                } else {
                    ["", "", "", "", "{n}", ""]
                };
                for ((key, label), value) in ZONE_KEYS.into_iter().zip(ZONES).zip(defaults) {
                    b.text(key, label, value);
                }
                b.choice(
                    "facing",
                    "Pages",
                    &[("no", "Single pages"), ("yes", "Facing pages")],
                );
                b.choice(
                    "preset",
                    "Margins",
                    &[
                        ("36", "Medium"),
                        ("18", "Small"),
                        ("54", "Large"),
                        ("", "Custom"),
                    ],
                );
                b.choice("unit", "Margin unit", &[("pt", "Points"), ("mm", "mm")]);
                b.text("mx", "Side margin", "36");
                b.text("my", "Top / bottom margin", "36");
                b.text(
                    "start",
                    if batch {
                        "First Bates number"
                    } else {
                        "Start at"
                    },
                    "1",
                );
                b.choice("skip", "Skip cover page", YES_NO);
                b.text("pages", "Pages (blank = all)", "");
                b.choice("family", "Font", FAMILIES);
                b.choice("bold", "Bold", YES_NO);
                b.choice("italic", "Italic", YES_NO);
                b.text("size", "Font size (pt)", "11");
                b.text("color", "Color", "#000000");
            }
            Kind::Watermark => {
                b.choice("type", "Watermark", &[("text", "Text"), ("image", "Image")]);
                b.text("text", "Text", "CONFIDENTIAL");
                b.choice("family", "Font", FAMILIES);
                b.choice("bold", "Bold", YES_NO);
                b.choice("italic", "Italic", YES_NO);
                b.text("size", "Font size (pt)", "64");
                b.text("color", "Color", "#c00000");
                b.text("image", "Image file (PNG, JPEG)", "");
                b.choice(
                    "unit",
                    "Image width in",
                    &[("percent", "% of page"), ("pt", "Points")],
                );
                b.text("width", "Image width", "30");
                b.choice("position", "Position", POSITIONS);
                b.text("spacing", "Tile spacing (pt)", "80");
                b.choice(
                    "preset",
                    "Angle preset",
                    &[
                        ("-45", "-45°"),
                        ("0", "0°"),
                        ("45", "45°"),
                        ("90", "90°"),
                        ("", "Custom"),
                    ],
                );
                b.text("angle", "Custom angle (° clockwise)", "0");
                b.text("opacity", "Opacity (5–100%)", "30");
                b.text("margin", "Margin (pt)", "36");
                b.choice(
                    "layer",
                    "Layer",
                    &[("over", "Over content"), ("under", "Under content")],
                );
                b.text("pages", "Pages (blank = all)", "");
            }
        }
        Self {
            kind,
            fields: b.fields,
            rows: None,
        }
    }

    pub(super) fn values(&self, cx: &App) -> Values {
        self.fields
            .iter()
            .map(|field| {
                let value = match &field.control {
                    Control::Text(input) => input.read(cx).value().to_string(),
                    Control::Choice(options, at) => options[*at].0.to_owned(),
                };
                (field.key, value)
            })
            .collect()
    }

    /// Set a field as the user would.
    #[cfg(test)]
    pub(super) fn set(
        &mut self,
        key: &str,
        value: &str,
        window: &mut Window,
        cx: &mut gpui::Context<PdfView>,
    ) {
        let field = self.fields.iter_mut().find(|f| f.key == key).unwrap();
        match &mut field.control {
            Control::Text(input) => {
                input.update(cx, |input, cx| input.set_text(value.to_owned(), window, cx))
            }
            Control::Choice(options, at) => {
                *at = options.iter().position(|o| o.0 == value).unwrap()
            }
        }
    }

    pub(super) fn render(&self, cx: &mut gpui::Context<PdfView>) -> AnyElement {
        if self.kind == Kind::Labels {
            return match &self.rows {
                Some(rows) => super::labels::render(rows, cx),
                None => div()
                    .child(gpui::text!("Reading page labels…"))
                    .into_any_element(),
            };
        }
        let values = self.values(cx);
        let mut list = div().flex().flex_col().gap_1();
        if self.kind == Kind::Numbers {
            list = list.child(gpui::text!(
                "Tokens: {n} {total} {roman} {ROMAN} {filename} {date}, and {n:06} for Bates padding."
            ));
        }
        for (index, field) in self.fields.iter().enumerate() {
            if !visible(field.key, &values) {
                continue;
            }
            let control: AnyElement = match &field.control {
                Control::Text(input) => div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input).aria_label(field.label).small())
                    .into_any_element(),
                Control::Choice(options, at) => {
                    let mut row = div().flex().flex_1().flex_wrap().gap_1();
                    for (option, (_, label)) in options.iter().enumerate() {
                        let button = crate::ui::labeled_button(
                            ("pdf-stamp-choice", index * 32 + option),
                            gpui_component::Size::Small,
                        )
                        .label(*label)
                        .accessibility_label(format!("{}: {label}", field.label))
                        .toggled(option == *at)
                        .when(option == *at, |b| b.primary())
                        .on_press(cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.stamp_panel
                                && let Some(Field {
                                    control: Control::Choice(_, at),
                                    ..
                                }) = panel.form.fields.get_mut(index)
                            {
                                *at = option;
                                cx.notify();
                            }
                        }));
                        row = row.child(button);
                    }
                    row.into_any_element()
                }
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(170.)).child(field.label))
                    .child(control),
            );
        }
        list.into_any_element()
    }
}

/// Whether a field matters given the other choices.
fn visible(key: &str, values: &Values) -> bool {
    let is = |k: &str, v: &str| values.get(k).is_some_and(|x| x == v);
    match key {
        "text" | "family" | "bold" | "italic" | "size" | "color" => !is("type", "image"),
        "image" | "width" => is("type", "image"),
        // The image width's unit on a watermark, the custom margins' on numbers.
        "unit" if values.contains_key("type") => is("type", "image"),
        "spacing" => is("position", "tile"),
        "margin" if values.contains_key("position") => !is("position", "tile"),
        "angle" => is("preset", ""),
        "unit" | "mx" | "my" => is("preset", ""),
        _ => true,
    }
}

pub(super) fn get<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map_or("", String::as_str).trim()
}

pub(super) fn number(
    values: &Values,
    key: &str,
    what: &str,
    range: (f32, f32),
) -> Result<f32, String> {
    get(values, key)
        .parse::<f32>()
        .ok()
        .filter(|n| (range.0..=range.1).contains(n))
        .ok_or_else(|| format!("{what} is a number from {} to {}", range.0, range.1))
}

pub(super) fn font(values: &Values) -> FontChoice {
    FontChoice {
        family: match get(values, "family") {
            "serif" => FontFamily::Serif,
            "mono" => FontFamily::Mono,
            _ => FontFamily::Sans,
        },
        bold: get(values, "bold") == "yes",
        italic: get(values, "italic") == "yes",
    }
}

pub(super) fn color(values: &Values) -> Result<[u8; 3], String> {
    parse_color_hex(get(values, "color")).ok_or_else(|| "Color is written like #c00000".into())
}

fn watermark(values: &Values) -> Result<Watermark, String> {
    let mark = if get(values, "type") == "image" {
        let path = PathBuf::from(get(values, "image"));
        if !path.is_file() {
            return Err("Enter the path of a PNG or JPEG image".into());
        }
        let width = if get(values, "unit") == "pt" {
            ImageWidth::Points(number(values, "width", "Image width", (1., 10_000.))?)
        } else {
            ImageWidth::Fraction(number(values, "width", "Image width", (1., 100.))? / 100.)
        };
        Mark::Image { path, width }
    } else {
        Mark::Text {
            content: get(values, "text").to_owned(),
            font: font(values),
            size: number(values, "size", "Font size", (4., 2000.))?,
            color: color(values)?,
        }
    };
    let position = get(values, "position");
    let placement = if position == "tile" {
        Placement::Tile {
            spacing: number(values, "spacing", "Tile spacing", (0., 5000.))? as u32,
        }
    } else {
        Placement::Anchor(
            Anchor::ALL
                .into_iter()
                .find(|a| a.key() == position)
                .unwrap_or(Anchor::Center),
        )
    };
    let angle = if get(values, "preset").is_empty() {
        "angle"
    } else {
        "preset"
    };
    Ok(Watermark {
        mark,
        placement,
        opacity: number(values, "opacity", "Opacity", (5., 100.))? / 100.,
        rotation_deg: number(values, angle, "Angle", (-360., 360.))?,
        margin: number(values, "margin", "Margin", (0., 5000.))?,
        layer: if get(values, "layer") == "under" {
            Layer::Under
        } else {
            Layer::Over
        },
        pages: get(values, "pages").to_owned(),
    })
}

fn numbers(values: &Values, context: &Context) -> Result<HeaderFooter, String> {
    let margin = if get(values, "preset").is_empty() {
        let scale = if get(values, "unit") == "mm" {
            72. / 25.4
        } else {
            1.
        };
        (
            number(values, "mx", "Side margin", (0., 2000.))? * scale,
            number(values, "my", "Top / bottom margin", (0., 2000.))? * scale,
        )
    } else {
        let preset = number(values, "preset", "Margin", (0., 2000.))?;
        (preset, preset)
    };
    Ok(HeaderFooter {
        zones: ZONE_KEYS.map(|key| get(values, key).to_owned()),
        facing: get(values, "facing") == "yes",
        margin,
        start: get(values, "start")
            .parse()
            .map_err(|_| "Start at a whole number".to_owned())?,
        skip_first: get(values, "skip") == "yes",
        pages: get(values, "pages").to_owned(),
        font: font(values),
        size: number(values, "size", "Font size", (4., 200.))?,
        color: color(values)?,
        filename: context.filename.clone(),
        date: context.date.clone(),
    })
}

pub(super) fn rewrite(kind: Kind, values: &Values, context: &Context) -> Result<Rewrite, String> {
    match kind {
        Kind::Watermark => watermark(values).map(Rewrite::Watermark),
        Kind::Numbers => numbers(values, context).map(Rewrite::HeaderFooter),
        // Read from the rows by the panel.
        Kind::Labels => Err("Page labels come from their rows".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn margin_unit_follows_the_custom_margins_and_image_unit_the_image_mark() {
        let numbers = |preset: &str| Values::from([("preset", preset.to_owned())]);
        assert!(visible("unit", &numbers("")));
        assert!(!visible("unit", &numbers("36")));
        let watermark =
            |kind: &str| Values::from([("type", kind.to_owned()), ("preset", String::new())]);
        assert!(visible("unit", &watermark("image")));
        assert!(!visible("unit", &watermark("text")));
    }
}
