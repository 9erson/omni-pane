//! Classify browser address-bar input into direct navigation or an
//! immediate Google search. Local paths and `file:` URLs load as local
//! pages. Pure model logic, GPUI-free.

use std::path::Path;

/// Local validation error shown when input carries an unsupported scheme.
pub const REJECTED_ADDRESS_ERROR: &str = "Enter a valid HTTP, HTTPS or file address";

/// Outcome of classifying an explicit address-bar submission.
#[derive(Debug, PartialEq, Eq)]
pub enum AddressBarInput {
    /// Empty or whitespace-only input: do nothing.
    Noop,
    /// Explicit unsupported scheme: show [`REJECTED_ADDRESS_ERROR`].
    Reject,
    /// Load this absolute HTTP/HTTPS/file URL directly.
    Navigate(String),
    /// Load Google search results for the encoded query.
    Search(String),
}

const SEARCH_URL: &str = "https://www.google.com/search";

fn is_valid_scheme_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_valid_host_label(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn is_ipv4_literal(host: &str) -> bool {
    host.split('.').count() == 4
        && host.split('.').all(|octet| {
            octet.len() <= 3
                && octet.chars().all(|c| c.is_ascii_digit())
                && octet.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

fn split_host_port(token: &str) -> Option<(String, u16, String)> {
    // "host:port" or "host:port/rest" -> (host, port, rest)
    let (host, remainder) = token.split_once(':')?;
    if host.is_empty() || !is_valid_host_label(host) {
        return None;
    }
    let (port, rest) = match remainder.split_once('/') {
        Some((port, rest)) => (port, Some(rest)),
        None => (remainder, None),
    };
    if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let port_num = port.parse::<u16>().ok()?;
    let rest = rest.map(|r| format!("/{r}")).unwrap_or_default();
    Some((host.to_string(), port_num, rest))
}

fn is_valid_host(host: &str) -> bool {
    if is_ipv4_literal(host) {
        return true;
    }
    if host == "localhost" {
        return true;
    }
    host.split('.').count() >= 2 && host.split('.').all(is_valid_host_label)
}

fn domain_like(value: &str) -> bool {
    !value.contains(':')
        && value
            .split(['/', '?', '#'])
            .next()
            .is_some_and(is_valid_host)
}

fn navigate_url(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() {
        Some(url.into())
    } else {
        None
    }
}

/// A bare absolute or `~` path as a `file:` URL.
fn path_url(value: &str, home: Option<&Path>) -> Option<String> {
    let path = if value == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = value.strip_prefix("~/") {
        home?.join(rest)
    } else if value.starts_with('/') {
        value.into()
    } else {
        return None;
    };
    url::Url::from_file_path(path).ok().map(String::from)
}

pub fn classify_address_bar_input(input: &str) -> AddressBarInput {
    classify_with_home(input, std::env::home_dir().as_deref())
}

fn classify_with_home(input: &str, home: Option<&Path>) -> AddressBarInput {
    let value = input.trim();
    if value.is_empty() {
        return AddressBarInput::Noop;
    }
    // Paths and file URLs may contain spaces, so they come first.
    if let Some(url) = path_url(value, home) {
        return AddressBarInput::Navigate(url);
    }
    if value
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
    {
        return match url::Url::parse(value) {
            Ok(url) if url.to_file_path().is_ok() => AddressBarInput::Navigate(url.into()),
            _ => AddressBarInput::Reject,
        };
    }
    // Multi-word phrases are always searches; URLs and hosts never contain
    // whitespace.
    if value.chars().any(char::is_whitespace) {
        return AddressBarInput::Search(search_url(value));
    }
    if let Some(scheme) = value.split(':').next() {
        if is_valid_scheme_name(scheme) && scheme.len() < value.len() {
            let rest = &value[scheme.len() + 1..];
            if scheme == "http" || scheme == "https" {
                return navigate_url(value)
                    .map_or(AddressBarInput::Reject, AddressBarInput::Navigate);
            }
            if rest.starts_with("//") {
                return AddressBarInput::Reject;
            }
            // A colon followed by a numeric port is a host:port token, not a
            // scheme ("localhost:3000", "myhost:9000/health").
            if split_host_port(value).is_none() {
                // Bare-scheme forms like "javascript:" or "mailto:".
                return AddressBarInput::Reject;
            }
        }
    }
    if let Some(candidate) = host_candidate(value) {
        if let Some(url) = navigate_url(&candidate) {
            return AddressBarInput::Navigate(url);
        }
    }
    if domain_like(value) {
        if let Some(url) = navigate_url(&format!("https://{value}")) {
            return AddressBarInput::Navigate(url);
        }
    }
    AddressBarInput::Search(search_url(value))
}

fn host_candidate(value: &str) -> Option<String> {
    if value.starts_with('[') {
        // Bracketed IPv6 literal, optionally with :port.
        let bracket_end = value.find(']')?;
        let after = &value[bracket_end + 1..];
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        return Some(format!("http://{value}"));
    }
    if value == "localhost"
        || value.starts_with("localhost:")
        || value.starts_with("localhost/")
        || value.starts_with("127.0.0.1")
        || is_ipv4_literal(value.split(['/', ':']).next()?)
    {
        return Some(format!("http://{value}"));
    }
    let (host, port, rest) = split_host_port(value)?;
    Some(format!("http://{host}:{port}{rest}"))
}

fn percent_encode_query(query: &str) -> String {
    let mut encoded = String::with_capacity(query.len());
    for byte in query.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char)
            }
            _ => {
                encoded.push('%');
                let (hi, lo) = (byte >> 4, byte & 0x0F);
                for nibble in [hi, lo] {
                    encoded.push(
                        char::from_digit(nibble as u32, 16)
                            .unwrap()
                            .to_ascii_uppercase(),
                    );
                }
            }
        }
    }
    encoded
}

/// Google search-results URL for a raw query string (#221 fallback reuse).
pub fn search_url(query: &str) -> String {
    format!("{SEARCH_URL}?q={}", percent_encode_query(query))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(input: &str) -> AddressBarInput {
        classify_address_bar_input(input)
    }

    #[test]
    fn empty_and_whitespace_are_noops() {
        assert_eq!(classify(""), AddressBarInput::Noop);
        assert_eq!(classify("   "), AddressBarInput::Noop);
        assert_eq!(classify("\t \n"), AddressBarInput::Noop);
    }

    #[test]
    fn local_paths_and_file_urls_navigate() {
        let home = Path::new("/Users/me");
        for (input, url) in [
            ("file:///etc/hosts", "file:///etc/hosts"),
            ("FILE:///tmp/a b.html", "file:///tmp/a%20b.html"),
            ("  /tmp/my page.html ", "file:///tmp/my%20page.html"),
            ("~", "file:///Users/me"),
            ("~/site/a#1.html", "file:///Users/me/site/a%231.html"),
        ] {
            assert_eq!(
                classify_with_home(input, Some(home)),
                AddressBarInput::Navigate(url.into()),
                "{input}"
            );
        }
        assert!(matches!(
            classify_with_home("~user/x", Some(home)),
            AddressBarInput::Search(_)
        ));
    }

    #[test]
    fn explicit_schemes_are_rejected() {
        for input in [
            "file://elsewhere/share",
            "javascript:alert(1)",
            "ftp://example.com/pub",
            "data:text/html,<h1>hi</h1>",
            "mailto:someone@example.com",
            "about:blank",
            "gopher://example.com",
        ] {
            assert_eq!(classify(input), AddressBarInput::Reject, "{input}");
        }
    }

    #[test]
    fn http_and_https_urls_navigate_with_typed_scheme() {
        assert_eq!(
            classify("https://example.com"),
            AddressBarInput::Navigate("https://example.com/".into())
        );
        assert_eq!(
            classify("http://example.com/path?q=1"),
            AddressBarInput::Navigate("http://example.com/path?q=1".into())
        );
    }

    #[test]
    fn domain_like_tokens_navigate_over_https() {
        assert_eq!(
            classify("example.com"),
            AddressBarInput::Navigate("https://example.com/".into())
        );
        assert_eq!(
            classify("docs.rs/gpui"),
            AddressBarInput::Navigate("https://docs.rs/gpui".into())
        );
    }

    #[test]
    fn localhost_and_lan_targets_normalize_to_http() {
        for (input, expected) in [
            ("localhost", "http://localhost/"),
            ("localhost:3000", "http://localhost:3000/"),
            ("localhost/api", "http://localhost/api"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080/"),
            ("[::1]:8000", "http://[::1]:8000/"),
            ("myhost:8080/health", "http://myhost:8080/health"),
        ] {
            assert_eq!(
                classify(input),
                AddressBarInput::Navigate(expected.into()),
                "{input}"
            );
        }
    }

    #[test]
    fn host_port_tokens_default_to_http() {
        assert_eq!(
            classify("myhost:9000"),
            AddressBarInput::Navigate("http://myhost:9000/".into())
        );
    }

    #[test]
    fn multi_word_phrases_search_google() {
        match classify("rust gpui") {
            AddressBarInput::Search(query) => {
                assert!(query.starts_with("https://www.google.com/search?q="));
            }
            other => panic!("expected search, got {other:?}"),
        }
    }

    #[test]
    fn bare_words_search_google() {
        for word in ["weather", "asdfxyz"] {
            match classify(word) {
                AddressBarInput::Search(query) => {
                    assert!(
                        query.starts_with("https://www.google.com/search?q="),
                        "{word}"
                    );
                }
                other => panic!("expected search for {word}, got {other:?}"),
            }
        }
    }

    #[test]
    fn special_and_non_ascii_queries_are_percent_encoded() {
        match classify("c++ std::vector & maps") {
            AddressBarInput::Search(query) => {
                assert_eq!(
                    query,
                    "https://www.google.com/search?q=c%2B%2B%20std%3A%3Avector%20%26%20maps"
                );
            }
            other => panic!("expected search, got {other:?}"),
        }
        match classify("café menu") {
            AddressBarInput::Search(query) => {
                assert_eq!(query, "https://www.google.com/search?q=caf%C3%A9%20menu");
            }
            other => panic!("expected search, got {other:?}"),
        }
    }
}
