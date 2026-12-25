use super::*;
use crate::convert::{FormatId, OptionValue, OptionValues};

fn values(pairs: &[(&str, OptionValue)]) -> OptionValues {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn url(text: &str) -> (&'static str, OptionValue) {
    ("url", OptionValue::Text(text.into()))
}

#[test]
fn only_explicit_http_and_https_addresses_are_accepted() {
    assert_eq!(
        website_url("  https://example.com/a?b=1 ").unwrap(),
        "https://example.com/a?b=1"
    );
    assert_eq!(
        website_url("HTTP://127.0.0.1:8080").unwrap(),
        "http://127.0.0.1:8080/"
    );
    for bad in [
        "",
        "example.com",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,x",
        "ftp://example.com",
        "http:example.com",
        "http://",
        "https://exa mple.com",
        "https://user:secret@example.com",
        "https://example.com/\nx",
    ] {
        assert!(website_url(bad).is_err(), "{bad:?} was accepted");
    }
}

#[test]
fn defaults_are_a_desktop_window_without_a_delay() {
    let capture = from_values(FormatId::Png, &values(&[url("https://example.com")])).unwrap();
    assert_eq!(capture.page.viewport, (1440, 900));
    assert_eq!(capture.page.wait_ms, 0);
}

#[test]
fn presets_custom_sizes_and_the_delay_are_read_and_bounded() {
    let read = |extra: &[(&str, OptionValue)]| {
        let mut all = vec![url("https://example.com")];
        all.extend(extra.iter().cloned());
        from_values(FormatId::Png, &values(&all))
    };
    let choice = |v: &str| OptionValue::Choice(v.into());
    let size = |w, h| {
        [
            ("viewport", choice("custom")),
            ("width", OptionValue::Int(w)),
            ("height", OptionValue::Int(h)),
        ]
    };
    assert_eq!(
        read(&[("viewport", choice("mobile"))])
            .unwrap()
            .page
            .viewport,
        (390, 844)
    );
    assert_eq!(read(&size(1000, 700)).unwrap().page.viewport, (1000, 700));
    assert_eq!(read(&size(10, 700)).unwrap_err().key, "width");
    assert_eq!(read(&size(700, 9000)).unwrap_err().key, "height");
    assert_eq!(
        read(&[("delay", OptionValue::Int(15))])
            .unwrap()
            .page
            .wait_ms,
        15_000
    );
    for seconds in [-1, 16] {
        let refused = read(&[("delay", OptionValue::Int(seconds))]).unwrap_err();
        assert_eq!(refused.key, "delay");
    }
}

#[test]
fn a_screenshot_over_fifty_megapixels_is_refused_before_loading() {
    let huge = values(&[
        url("https://example.com"),
        ("viewport", OptionValue::Choice("custom".into())),
        ("width", OptionValue::Int(4096)),
        ("height", OptionValue::Int(4096)),
    ]);
    let refused = from_values(FormatId::Png, &huge).unwrap_err();
    assert!(refused.message.contains("50-megapixel"), "{refused:?}");
    // A PDF has no pixels to allocate.
    assert!(from_values(FormatId::Pdf, &huge).is_ok());
}

#[test]
fn files_are_named_after_the_host_only() {
    assert_eq!(
        file_stem("https://docs.example.com:8443/secret/path?token=1"),
        "docs.example.com"
    );
    assert_eq!(file_stem("http://[::1]/"), "1");
    assert_eq!(file_stem("nonsense"), "Website");
}
