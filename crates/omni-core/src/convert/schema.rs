//! Declarative option schemas, conditional visibility, and live validation
//! for [`crate::convert`] routes.

use super::SourceInfo;
use std::collections::BTreeMap;

/// A password or other credential. Held only while a form is open: it has no
/// serialized form and never prints.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Secret {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// Typed value held for one [`OptionField`].
#[derive(Clone, Debug, PartialEq)]
pub enum OptionValue {
    Int(i64),
    Float(f64),
    Choice(String),
    Bool(bool),
    Text(String),
    ColorHex(String),
    Dimensions {
        width: u32,
        height: u32,
        lock_aspect: bool,
    },
    PageRange(String),
    TimeRange {
        start_ms: u64,
        end_ms: u64,
    },
    Secret(Secret),
}

impl OptionValue {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_choice(&self) -> Option<&str> {
        match self {
            Self::Choice(v) => Some(v.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(v) | Self::ColorHex(v) | Self::PageRange(v) => Some(v.as_str()),
            _ => None,
        }
    }

    /// String form used for conditional equality checks.
    pub fn predicate_str(&self) -> Option<String> {
        match self {
            Self::Choice(s) | Self::Text(s) | Self::ColorHex(s) | Self::PageRange(s) => {
                Some(s.clone())
            }
            Self::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
            Self::Int(n) => Some(n.to_string()),
            _ => None,
        }
    }
}

/// Map from [`OptionField::key`] to its current typed value.
pub type OptionValues = BTreeMap<String, OptionValue>;

/// Predicate controlling when an [`OptionField`] is displayed and validated
/// as part of the active form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityCondition {
    Always,
    Equals {
        key: &'static str,
        value: &'static str,
    },
    NotEquals {
        key: &'static str,
        value: &'static str,
    },
    SourceHasAlpha,
    SourceIsAnimated,
    SourceMultiPage,
    /// Shown when the source may carry transparency and the given bool option
    /// is false (for example, matte color when alpha is flattened).
    SourceHasAlphaAndFalse {
        key: &'static str,
    },
}

impl VisibilityCondition {
    pub fn is_visible(self, source: &SourceInfo, values: &OptionValues) -> bool {
        match self {
            Self::Always => true,
            Self::Equals { key, value } => values
                .get(key)
                .and_then(OptionValue::predicate_str)
                .is_some_and(|v| v == value),
            Self::NotEquals { key, value } => values
                .get(key)
                .and_then(OptionValue::predicate_str)
                .is_none_or(|v| v != value),
            Self::SourceHasAlpha => source.has_alpha,
            Self::SourceIsAnimated => source.is_animated,
            Self::SourceMultiPage => source.page_count.is_some_and(|n| n > 1),
            Self::SourceHasAlphaAndFalse { key } => {
                source.has_alpha
                    && values
                        .get(key)
                        .and_then(OptionValue::as_bool)
                        .is_some_and(|keep| !keep)
            }
        }
    }
}

/// Typed control definition for one field in an [`OptionSchema`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptionKind {
    IntRange {
        min: i64,
        max: i64,
        step: i64,
        unit: &'static str,
        default: i64,
    },
    FloatRange {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
        default: f64,
    },
    EnumChoice {
        /// `(stored_value, display_label)` pairs.
        choices: &'static [(&'static str, &'static str)],
        default: &'static str,
    },
    Bool {
        default: bool,
    },
    Text {
        placeholder: &'static str,
        default: &'static str,
        max_len: usize,
    },
    ColorHex {
        default: &'static str,
    },
    PageRange {
        placeholder: &'static str,
        default: &'static str,
    },
    TimeRange {
        default_start_ms: u64,
        default_end_ms: u64,
    },
    Dimensions {
        min: u32,
        max: u32,
        default_width: u32,
        default_height: u32,
        default_lock_aspect: bool,
    },
    /// Asked for on every run and never saved in a preset (#626).
    Secret,
}

impl OptionKind {
    pub fn default_value(self, source: &SourceInfo) -> OptionValue {
        match self {
            Self::IntRange { default, .. } => OptionValue::Int(default),
            Self::FloatRange { default, .. } => OptionValue::Float(default),
            Self::EnumChoice { default, .. } => OptionValue::Choice(default.to_owned()),
            Self::Bool { default } => OptionValue::Bool(default),
            Self::Text { default, .. } => OptionValue::Text(default.to_owned()),
            Self::Secret => OptionValue::Secret(Secret::default()),
            Self::ColorHex { default } => OptionValue::ColorHex(default.to_owned()),
            Self::PageRange { default, .. } => OptionValue::PageRange(default.to_owned()),
            Self::TimeRange {
                default_start_ms,
                default_end_ms,
            } => OptionValue::TimeRange {
                start_ms: default_start_ms,
                // 0 stands for "the end of the source".
                end_ms: match default_end_ms {
                    0 => source.duration_ms.unwrap_or(0),
                    end => end,
                },
            },
            Self::Dimensions {
                default_width,
                default_height,
                default_lock_aspect,
                ..
            } => {
                let (width, height) = source.dimensions.unwrap_or((default_width, default_height));
                OptionValue::Dimensions {
                    width,
                    height,
                    lock_aspect: default_lock_aspect,
                }
            }
        }
    }
}

/// One declarative option row rendered by `ConvertSheet`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OptionField {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: OptionKind,
    pub visible_when: VisibilityCondition,
    pub required: bool,
}

/// Complete declarative option form for a conversion route.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OptionSchema {
    pub fields: Vec<OptionField>,
}

impl OptionSchema {
    pub fn new(fields: Vec<OptionField>) -> Self {
        Self { fields }
    }

    pub fn empty() -> Self {
        Self { fields: Vec::new() }
    }

    pub fn defaults(&self, source: &SourceInfo) -> OptionValues {
        self.fields
            .iter()
            .map(|field| (field.key.to_owned(), field.kind.default_value(source)))
            .collect()
    }

    pub fn visible_fields<'a>(
        &'a self,
        source: &SourceInfo,
        values: &OptionValues,
    ) -> Vec<&'a OptionField> {
        self.fields
            .iter()
            .filter(|field| field.visible_when.is_visible(source, values))
            .collect()
    }
}

/// One field-level validation failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    pub key: &'static str,
    pub message: String,
}

/// Validate every option present in `schema` against `values`. Required fields
/// must be present; unknown extra keys are ignored.
pub fn validate_options(
    schema: &OptionSchema,
    values: &OptionValues,
) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();
    for field in &schema.fields {
        validate_field(field, values.get(field.key), &mut errors);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validate only the fields visible for `(source, values)`. Hidden conditional
/// options never block dispatch.
pub fn validate_options_for(
    schema: &OptionSchema,
    source: &SourceInfo,
    values: &OptionValues,
) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();
    for field in schema.visible_fields(source, values) {
        validate_field(field, values.get(field.key), &mut errors);
    }
    let audio = crate::audio_edit::options::bounds_errors(schema, source, values);
    for error in crate::video_convert::bounds_errors(schema, source, values)
        .into_iter()
        .chain(audio)
        .chain(crate::watermark::bounds_errors(values))
        .chain(crate::fonts::bounds_errors(schema, values))
    {
        if !errors.iter().any(|e| e.key == error.key) {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_field(
    field: &OptionField,
    value: Option<&OptionValue>,
    errors: &mut Vec<ValidationError>,
) {
    let push = |errors: &mut Vec<ValidationError>, message: String| {
        errors.push(ValidationError {
            key: field.key,
            message,
        });
    };
    let Some(value) = value else {
        if field.required {
            push(errors, format!("{} is required", field.label));
        }
        return;
    };
    match (field.kind, value) {
        (OptionKind::IntRange { min, max, unit, .. }, OptionValue::Int(v)) => {
            if *v < min || *v > max {
                push(
                    errors,
                    format!(
                        "{} must be between {min}{unit} and {max}{unit}",
                        field.label
                    ),
                );
            }
        }
        (OptionKind::FloatRange { min, max, unit, .. }, OptionValue::Float(v)) => {
            if !v.is_finite() || *v < min || *v > max {
                push(
                    errors,
                    format!(
                        "{} must be between {min}{unit} and {max}{unit}",
                        field.label
                    ),
                );
            }
        }
        (OptionKind::EnumChoice { choices, .. }, OptionValue::Choice(choice)) => {
            if !choices.iter().any(|(id, _)| *id == choice) {
                push(errors, format!("Invalid selection for {}", field.label));
            }
        }
        (OptionKind::Bool { .. }, OptionValue::Bool(_)) => {}
        (OptionKind::Secret, OptionValue::Secret(secret)) => {
            if field.required && secret.reveal().is_empty() {
                push(errors, format!("{} is required", field.label));
            }
        }
        (OptionKind::Text { max_len, .. }, OptionValue::Text(text)) => {
            if field.required && text.trim().is_empty() {
                push(errors, format!("{} cannot be empty", field.label));
            } else if text.len() > max_len {
                push(
                    errors,
                    format!("{} exceeds {max_len} characters", field.label),
                );
            }
        }
        (OptionKind::ColorHex { .. }, OptionValue::ColorHex(text)) => {
            if parse_color_hex(text).is_none() {
                push(
                    errors,
                    format!("{} must be a 6-digit hex color (e.g. #FFFFFF)", field.label),
                );
            }
        }
        (OptionKind::PageRange { .. }, OptionValue::PageRange(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                if field.required {
                    push(errors, format!("{} is required", field.label));
                }
            } else if let Err(reason) = parse_page_range(trimmed) {
                push(errors, format!("{}: {reason}", field.label));
            }
        }
        (OptionKind::TimeRange { .. }, OptionValue::TimeRange { start_ms, end_ms }) => {
            if start_ms > end_ms || (field.required && start_ms == end_ms) {
                push(errors, format!("{} end must be after start", field.label));
            }
        }
        (
            OptionKind::Dimensions { min, max, .. },
            OptionValue::Dimensions { width, height, .. },
        ) => {
            if crate::media_transforms::exceeds_pixel_cap((*width).into(), (*height).into()) {
                push(errors, format!("{} exceeds 50 megapixels", field.label));
            } else if *width < min || *width > max || *height < min || *height > max {
                push(
                    errors,
                    format!("{} must be between {min} and {max} px", field.label),
                );
            }
        }
        _ => push(errors, format!("Invalid value type for {}", field.label)),
    }
}

/// Parse `#RRGGBB` or `RRGGBB` into RGB bytes.
pub fn parse_color_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

fn parse_positive_page(raw: &str) -> Result<usize, String> {
    let s = raw.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid page number '{raw}'"));
    }
    let page: usize = s
        .parse()
        .map_err(|_| format!("invalid page number '{raw}'"))?;
    if page == 0 {
        return Err("page numbers start at 1".into());
    }
    Ok(page)
}

/// Validate and parse a 1-based page range such as `"1-3, 5"`.
/// Rejects zero, reversed ranges (`5-2`), empty segments, signs, and non-digits.
pub fn parse_page_range(text: &str) -> Result<Vec<(usize, usize)>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("page range cannot be empty".into());
    }
    let mut ranges = Vec::new();
    for segment in trimmed.split(',') {
        let segment = segment.trim();
        if segment.is_empty() {
            return Err("empty page segment".into());
        }
        if let Some((a, b)) = segment.split_once('-') {
            let start = parse_positive_page(a)?;
            let end = parse_positive_page(b)?;
            if start > end {
                return Err(format!("reversed range {start}-{end}"));
            }
            ranges.push((start, end));
        } else {
            let page = parse_positive_page(segment)?;
            ranges.push((page, page));
        }
    }
    Ok(ranges)
}
