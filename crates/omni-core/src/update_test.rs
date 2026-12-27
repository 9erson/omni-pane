use super::*;
use serde_json::json;

const ASSET: &str =
    "https://github.com/9erson/omni-pane/releases/download/v1.3.0/OmniPane-1.3.0-macos-arm64.zip";
const PAGE: &str = "https://github.com/9erson/omni-pane/releases/tag/v1.3.0";

fn release(tag: &str, asset_name: &str, asset_url: &str) -> serde_json::Value {
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "body": "Fixes\r\n- one",
        "html_url": PAGE,
        "assets": [{ "name": asset_name, "browser_download_url": asset_url }],
    })
}

fn read(response: &serde_json::Value, current: &str) -> CheckResult {
    read_release(response.to_string().as_bytes(), current)
}

fn good() -> serde_json::Value {
    release("v1.3.0", "OmniPane-1.3.0-macos-arm64.zip", ASSET)
}

#[test]
fn a_newer_release_with_a_mac_build_is_offered() {
    assert_eq!(
        read(&good(), "1.2.9"),
        CheckResult::Available(Release {
            version: "1.3.0".into(),
            notes: "Fixes\n- one".into(),
            download: ASSET.into(),
        })
    );
}

#[test]
fn equal_and_older_releases_are_up_to_date() {
    assert_eq!(read(&good(), "1.3.0"), CheckResult::UpToDate);
    assert_eq!(read(&good(), "1.10.0"), CheckResult::UpToDate);
    assert!(newer("1.10.0", "1.9.9"));
}

#[test]
fn drafts_prereleases_and_missing_builds_are_not_offered() {
    for flag in ["draft", "prerelease"] {
        let mut response = good();
        response[flag] = json!(true);
        assert_eq!(read(&response, "1.0.0"), CheckResult::UpToDate);
    }
    let suffixed = release("v2.0.0-rc1", "OmniPane-2.0.0-rc1-macos-arm64.zip", ASSET);
    assert_eq!(read(&suffixed, "1.0.0"), CheckResult::UpToDate);
    let intel = release("v1.3.0", "OmniPane-1.3.0-macos-x86_64.zip", ASSET);
    assert_eq!(read(&intel, "1.0.0"), CheckResult::UpToDate);
}

#[test]
fn only_github_addresses_are_ever_offered() {
    for foreign in [
        "http://github.com/x.zip",
        "https://github.com.evil.example/x.zip",
        "https://evil.example/https://github.com/x.zip",
        "https://user@github.com/x.zip",
        "https://github.com:8443/x.zip",
        "file:///Applications/x.app",
        "javascript:alert(1)",
        "",
    ] {
        assert!(!openable(foreign), "{foreign}");
        let mut response = release("v1.3.0", "OmniPane-1.3.0-macos-arm64.zip", foreign);
        // The release page stands in for a foreign asset address.
        let CheckResult::Available(found) = read(&response, "1.0.0") else {
            panic!("no release for {foreign}");
        };
        assert_eq!(found.download, PAGE);
        response["html_url"] = json!(foreign);
        assert_eq!(read(&response, "1.0.0"), CheckResult::Failed);
    }
}

#[test]
fn malformed_responses_could_not_be_checked() {
    for body in [
        "",
        "Not Found",
        "{\"message\":\"Not Found\"}",
        "{\"tag_name\":\"nightly\"}",
        "{\"tag_name\":\"v1.2\"}",
        "{\"tag_name\":\"v+1.2.3\"}",
        "{\"tag_name\":\"v01.2.3\"}",
        "{\"tag_name\":\"v1.02.3\"}",
        "{\"tag_name\":\"v2.0.0-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}",
        "[1,2]",
    ] {
        assert_eq!(
            read_release(body.as_bytes(), "1.0.0"),
            CheckResult::Failed,
            "{body}"
        );
    }
    let huge = vec![b' '; MAX_RESPONSE_BYTES + 1];
    assert_eq!(read_release(&huge, "1.0.0"), CheckResult::Failed);
}

#[test]
fn notes_are_bounded_plain_text() {
    let mut response = good();
    response["body"] = json!(format!("\u{1b}[31m\u{202E}{}", "é".repeat(10_000)));
    let CheckResult::Available(found) = read(&response, "1.0.0") else {
        panic!("no release");
    };
    assert_eq!(found.notes.chars().count(), NOTES_CAP + 1);
    assert!(found.notes.starts_with("[31mé") && found.notes.ends_with('…'));
}

#[test]
fn the_request_carries_only_the_user_agent_and_ignores_curl_settings() {
    let args = curl_args(RELEASE_URL, "1.2.3", "=https");
    assert_eq!(args[0], "--disable");
    assert_eq!(args[args.len() - 2..], ["--", RELEASE_URL]);
    let value = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
    assert_eq!(value("--user-agent"), "OmniPane/1.2.3 (macOS; arm64)");
    assert_eq!(value("--proto"), "=https");
    assert_eq!(value("--max-time"), "15");
    assert_eq!(value("--max-filesize"), "1048576");
    assert_eq!(value("--header"), "Accept:", "removes curl's own header");
    for sending in ["--data", "--location", "--cookie", "--user", "--netrc"] {
        assert!(!args.iter().any(|a| a == sending), "{sending}");
    }
}

#[test]
fn automatic_checks_wait_a_day_and_stop_when_switched_off() {
    let day = CHECK_INTERVAL_MS;
    assert!(due(true, None, 1_000));
    assert!(!due(true, Some(1_000), 1_000 + day - 1));
    assert!(due(true, Some(1_000), 1_000 + day));
    // The clock was set back: a check "in the future" must not block for good.
    assert!(due(true, Some(day * 10), day));
    assert!(!due(false, None, 1_000));
}

#[test]
fn a_version_is_announced_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("update.json");
    let mut state = UpdateState {
        last_result: Some(read(&good(), "1.0.0")),
        ..Default::default()
    };
    assert_eq!(state.announce().as_deref(), Some("1.3.0"));
    state.save(&path).unwrap();
    assert_eq!(UpdateState::load(&path, "1.0.0").announce(), None);
    state.last_result = Some(CheckResult::UpToDate);
    assert_eq!(state.announce(), None);
}

#[test]
fn the_setting_defaults_on_and_round_trips() {
    use crate::Settings;
    assert!(Settings::parse("").unwrap().check_for_updates);
    let mut settings = Settings::default();
    settings.check_for_updates = false;
    let text = toml::to_string(&settings).unwrap();
    assert!(!Settings::parse(&text).unwrap().check_for_updates);
}

#[test]
fn the_last_result_is_remembered_until_the_app_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app/update.json");
    assert_eq!(UpdateState::load(&path, "1.0.0"), UpdateState::default());
    let state = UpdateState {
        last_check_ms: Some(5),
        last_result: Some(read(&good(), "1.0.0")),
        last_notified: None,
    };
    state.save(&path).unwrap();
    assert_eq!(UpdateState::load(&path, "1.0.0"), state);
    assert_eq!(
        UpdateState::load(&path, "1.3.0").last_result,
        Some(CheckResult::UpToDate)
    );
}
