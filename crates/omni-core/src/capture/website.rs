//! Capture Website URL… (#642): the address rules, the form and the bounds.
//! `omni-pane` loads the page in an isolated, non-persistent web view.

use super::{CaptureSetup, UNAVAILABLE, choice, targets as shot_targets};
use crate::convert::{
    EngineAvailability, EngineTier, FormatId, OperationKind, OptionField, OptionKind, OptionSchema,
    OptionValue, OptionValues, RouteProvider, TargetOption, ValidationError, VisibilityCondition,
};
use crate::media_transforms::exceeds_pixel_cap;
use crate::web_pdf::{self, PageSetup};

/// Longest post-load settle delay, in seconds.
pub const MAX_DELAY_SECONDS: i64 = 15;
/// Smallest and largest side of a custom window, in points.
const SIDE: (i64, i64) = (200, 4096);
const URL_LIMIT: usize = 4096;

/// One page to load: a checked address, the window and the settle delay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebsitePage {
    pub url: String,
    pub viewport: (u32, u32),
    pub wait_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    Pdf(PageSetup),
    Image(CaptureSetup),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WebsiteCapture {
    pub page: WebsitePage,
    pub output: Output,
}

/// The normalized address, if `text` is an explicit `http://` or `https://`
/// URL without embedded credentials.
pub fn website_url(text: &str) -> Result<String, String> {
    const WANTED: &str = "Enter a full http:// or https:// address";
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://"))
        || text.len() > URL_LIMIT
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WANTED.into());
    }
    let url = url::Url::parse(text).map_err(|_| WANTED)?;
    if url.host_str().is_none_or(str::is_empty) {
        return Err(WANTED.into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Addresses with a user name or password are not accepted".into());
    }
    Ok(url.into())
}

/// The output's name without extension. Only the host, so that no path or
/// query token ends up in a file name.
pub fn file_stem(url: &str) -> String {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let host: String = host
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '.' || *c == '-')
        .take(80)
        .collect();
    match host.trim_matches('.') {
        "" => "Website".into(),
        host => host.into(),
    }
}

/// Read and check the sheet's values for `target`.
pub fn from_values(
    target: FormatId,
    values: &OptionValues,
) -> Result<WebsiteCapture, ValidationError> {
    let refuse = |key, message: String| ValidationError { key, message };
    let text = match values.get("url") {
        Some(OptionValue::Text(text)) => text.as_str(),
        _ => "",
    };
    let url = website_url(text).map_err(|why| refuse("url", why))?;
    let int = |key, default| match values.get(key) {
        Some(OptionValue::Int(n)) => *n,
        _ => default,
    };
    let side = |key, label: &str, default| {
        let n = int(key, default);
        if (SIDE.0..=SIDE.1).contains(&n) {
            Ok(n as u32)
        } else {
            Err(refuse(
                key,
                format!("{label} must be between {} and {}", SIDE.0, SIDE.1),
            ))
        }
    };
    let preset = match values.get("viewport") {
        Some(OptionValue::Choice(v)) => v.as_str(),
        _ => "desktop",
    };
    let viewport = match preset {
        "tablet" => (768, 1024),
        "mobile" => (390, 844),
        "custom" => (
            side("width", "Width", 1440)?,
            side("height", "Height", 900)?,
        ),
        _ => (1440, 900),
    };
    let delay = int("delay", 0);
    if !(0..=MAX_DELAY_SECONDS).contains(&delay) {
        return Err(refuse(
            "delay",
            format!("The delay must be between 0 and {MAX_DELAY_SECONDS} seconds"),
        ));
    }
    let output = if target == FormatId::Pdf {
        Output::Pdf(PageSetup {
            viewport: Some(viewport.0),
            ..PageSetup::from_values(values)
        })
    } else {
        let setup = CaptureSetup {
            window: viewport,
            ..CaptureSetup::from_values(target, values)
        };
        let scale = u64::from(setup.scale);
        if exceeds_pixel_cap(u64::from(viewport.0) * scale, u64::from(viewport.1) * scale) {
            return Err(refuse(
                "scale",
                "The screenshot would be over the 50-megapixel limit".into(),
            ));
        }
        Output::Image(setup)
    };
    Ok(WebsiteCapture {
        page: WebsitePage {
            url,
            viewport,
            wait_ms: delay as u64 * 1000,
        },
        output,
    })
}

fn number(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    (min, max): (i64, i64),
    unit: &'static str,
    default: i64,
    visible_when: VisibilityCondition,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit,
            default,
        },
        visible_when,
        required: true,
    }
}

fn page_fields() -> Vec<OptionField> {
    let custom = VisibilityCondition::Equals {
        key: "viewport",
        value: "custom",
    };
    vec![
        OptionField {
            key: "url",
            label: "Address",
            description: "Loaded without your cookies or history.",
            kind: OptionKind::Text {
                placeholder: "https://example.com",
                max_len: URL_LIMIT,
                default: "",
            },
            visible_when: VisibilityCondition::Always,
            required: true,
        },
        choice(
            "viewport",
            "Window Size",
            "The window the page is laid out for.",
            &[
                ("desktop", "Desktop 1440 × 900"),
                ("tablet", "Tablet 768 × 1024"),
                ("mobile", "Mobile 390 × 844"),
                ("custom", "Custom"),
            ],
            "desktop",
        ),
        number("width", "Width", "Window width.", SIDE, "pt", 1440, custom),
        number(
            "height",
            "Height",
            "Window height.",
            SIDE,
            "pt",
            900,
            custom,
        ),
        number(
            "delay",
            "Settle Delay",
            "Wait after the page has loaded.",
            (0, MAX_DELAY_SECONDS),
            "s",
            0,
            VisibilityCondition::Always,
        ),
    ]
}

/// The sheet's PDF, PNG, JPEG and WebP rows.
pub fn targets() -> Vec<TargetOption> {
    let availability = if cfg!(target_os = "macos") {
        EngineAvailability::Available
    } else {
        EngineAvailability::PlatformUnavailable {
            reason: UNAVAILABLE.into(),
        }
    };
    let pdf = TargetOption {
        route_id: "website.pdf",
        target: FormatId::Pdf,
        operation: OperationKind::Convert,
        engine: EngineTier::NativeMacOS,
        availability,
        schema: web_pdf::option_schema(false),
        notes: Vec::new(),
        summary: "PDF of the whole page",
        provider: RouteProvider::Website,
    };
    std::iter::once(pdf)
        .chain(shot_targets(false).into_iter().map(|option| TargetOption {
            provider: RouteProvider::Website,
            ..option
        }))
        .map(|mut option| {
            let mut fields = page_fields();
            fields.extend(option.schema.fields);
            option.schema = OptionSchema::new(fields);
            option
        })
        .collect()
}

#[cfg(test)]
#[path = "website_tests.rs"]
mod tests;
