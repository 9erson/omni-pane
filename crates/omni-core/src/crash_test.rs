use super::*;

fn marker(pid: u32, started_ms: u64) -> Marker {
    Marker {
        pid,
        started_ms,
        version: "1.2.3".into(),
        commit: Some("abc1234".into()),
        macos: "15.1.0".into(),
        arch: "aarch64".into(),
    }
}

/// Hostile text a message, location, symbol or log line might carry.
const SECRETS: &[&str] = &[
    "/Users/alice/Documents/taxes.pdf",
    "~/secret",
    "alice",
    "taxes.pdf",
    "alice@example.com",
    "https://intranet.example.com/x?key=1",
    "ghp_16C7e42F292c6912E7710c838347Ae178B4a",
    "4111111111111111",
    "c2VjcmV0LXRva2VuLXZhbHVl",
    "Überraschung",
    "密码",
    "C:\\Users\\alice",
];

fn assert_clean(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

#[test]
fn a_panic_message_keeps_its_grammar_and_drops_its_data() {
    assert_eq!(
        redact_message("called `Option::unwrap()` on a `None` value"),
        "called `Option::unwrap()` on a `None` value"
    );
    assert_eq!(
        redact_message("index out of bounds: the len is 3 but the index is 5"),
        "index out of bounds: the len is 3 but the index is 5"
    );
    assert_eq!(
        redact_message("cannot read \"the secret is in the file\" for alice"),
        "cannot read [redacted] for [redacted]"
    );
    // Only the first line is read.
    assert_eq!(redact_message("index\nalice /Users/alice"), "index");
}

#[test]
fn hostile_messages_leak_nothing() {
    for secret in SECRETS {
        for message in [
            secret.to_string(),
            format!("failed to read {secret}: not found"),
            format!("Err value: Custom {{ error: \"{secret}\" }}"),
            format!("could not open '{secret}'"),
            format!("unterminated \"{secret}"),
            format!("value::{secret}"),
        ] {
            assert_clean(&redact_message(&message));
        }
    }
    assert!(redact_message(&"value ".repeat(200)).chars().count() <= 300);
}

#[test]
fn a_location_names_code_never_the_account() {
    assert_eq!(
        redact_location("crates/omni-pane/src/files.rs:10:5"),
        "crates/omni-pane/src/files.rs:10:5"
    );
    assert_eq!(
        redact_location(
            "/Users/alice/.cargo/registry/src/index.crates.io-1949cf8c/gpui-0.3.0/src/app.rs:1:2"
        ),
        "gpui-0.3.0/src/app.rs:1:2"
    );
    assert_eq!(
        redact_location("/rustc/4d91de4e/library/core/src/option.rs:2:3"),
        "library/core/src/option.rs:2:3"
    );
    assert_eq!(redact_location("/Users/alice/taxes.rs:1:1"), REDACTED);
}

#[test]
fn backtraces_keep_symbol_names_only() {
    let backtrace = "   0: std::backtrace::Backtrace::create\n             at /Users/alice/x.rs:1:1\n   1: core::panicking::panic_fmt\n   2: omni_pane::files::Files::open::{{closure}}\n             at /Users/alice/omni/files.rs:9:9\n   3: <unknown>\n   4: <T as core::fmt::Debug>::fmt\n";
    assert_eq!(
        PanicRecord::new("m", "l", backtrace).symbols,
        [
            "omni_pane::files::Files::open::{{closure}}",
            "<T as core::fmt::Debug>::fmt"
        ]
    );
    assert_eq!(redact_symbol("run at /Users/alice/a"), REDACTED);
}

fn log_line(ts_ms: u64, pid: u32, target: &str, event: &str) -> String {
    let mut line = crate::observability::LogEvent::new(
        crate::observability::LogLevel::Info,
        target,
        event,
        "opened /Users/alice/taxes.pdf",
        Some(serde_json::json!({ "path": "/Users/alice/taxes.pdf" })),
    );
    line.ts_ms = ts_ms;
    line.pid = pid;
    crate::observability::format_jsonl(&line)
}

#[test]
fn an_excerpt_is_the_last_events_of_that_run_without_messages_or_fields() {
    let run = RunId {
        pid: 7,
        started_ms: 1_000,
    };
    let mut log = vec![
        log_line(500, 7, "omni_pane::main", "earlier_run"),
        log_line(2_000, 8, "omni_pane::main", "other_process"),
        "not json".to_owned(),
    ];
    log.extend((0..40).map(|n| log_line(2_000 + n, 7, "omni_pane::main", "tick")));
    log.push(log_line(
        3_000,
        7,
        "/Users/alice/taxes.pdf",
        "alice@example.com",
    ));
    let lines = excerpt(&log.join("\n"), run);
    assert_eq!(lines.len(), EXCERPT_EVENTS);
    assert_eq!(
        lines[0],
        "1970-01-01T00:00:02.011Z info omni_pane::main tick"
    );
    assert_eq!(
        lines[29],
        "1970-01-01T00:00:03.000Z info [redacted] [redacted]"
    );
    assert_clean(&lines.join("\n"));
}

#[test]
fn the_draft_carries_the_build_and_where_it_crashed() {
    let record = PanicRecord::new(
        "called `Option::unwrap()` on a `None` value",
        "crates/omni-pane/src/a.rs:1:2",
        "   0: omni_pane::a::b\n",
    );
    let report = CrashReport::panic(&marker(1, 1), &record, vec![]);
    let draft = report.draft(true);
    for part in [
        "1.2.3 (abc1234)",
        "15.1.0 (aarch64)",
        "Kind: panic",
        "crates/omni-pane/src/a.rs:1:2",
        "omni_pane::a::b",
        "No log excerpt exists",
    ] {
        assert!(draft.body.contains(part), "{part}: {}", draft.body);
    }
    assert!(!report.draft(false).body.contains("Log excerpt"));
    let url = url::Url::parse(&draft.url).unwrap();
    assert_eq!(url.host_str(), Some("github.com"));
    assert_eq!(url.path(), "/9erson/omni-pane/issues/new");
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("title".to_owned(), draft.title.clone()),
            ("body".to_owned(), draft.body.clone())
        ]
    );
}

#[test]
fn a_long_report_is_trimmed_excerpt_first_and_says_so() {
    let record = PanicRecord::new("m", "crates/a.rs:1:1", "");
    let mut report = CrashReport::panic(&marker(1, 1), &record, vec![]);
    report.symbols = (0..40)
        .map(|n| format!("frame_{n}::<{}>", "&".repeat(60)))
        .collect();
    report.excerpt = (0..30)
        .map(|n| format!("line {n} {}", "x".repeat(150)))
        .collect();
    let draft = report.draft(true);
    assert!(draft.url.len() <= URL_CAP);
    assert!(draft.body.contains("Trimmed to fit"));
    assert!(draft.body.contains("frame_0::"));
    assert!(!draft.body.contains("line 0 "), "oldest events go first");
}

#[test]
fn markers_are_classified_by_liveness_and_records() {
    use CrashKind::{Native, Panic};
    for (alive, panic, diagnostic, expected) in [
        (true, false, false, Verdict::Leave),
        (true, true, false, Verdict::Leave),
        (true, false, true, Verdict::Leave),
        (true, true, true, Verdict::Leave),
        (false, true, false, Verdict::Crash(Panic)),
        (false, true, true, Verdict::Crash(Panic)),
        (false, false, true, Verdict::Crash(Native)),
        (false, false, false, Verdict::Discard),
    ] {
        assert_eq!(classify(alive, panic, diagnostic), expected);
    }
}

#[test]
fn a_crash_is_found_once_and_a_live_run_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let store = CrashStore::new(dir.path().join("Crashes"));
    let log = dir.path().join("log.jsonl");
    std::fs::write(&log, log_line(150, 1, "omni_pane::main", "startup")).unwrap();
    for marker in [marker(1, 100), marker(2, 200), marker(3, 300)] {
        store.write_marker(&marker).unwrap();
    }
    let record = PanicRecord::new("m", "crates/a.rs:1:1", "");
    store.write_panic(marker(1, 100).run(), &record).unwrap();
    store.write_panic(marker(3, 300).run(), &record).unwrap();

    let alive = |run: RunId| run.pid == 3;
    let found = store
        .take_crash(alive, std::slice::from_ref(&log), dir.path())
        .unwrap();
    assert_eq!(found.excerpt.len(), 1);
    assert_eq!(store.last(), Some(found));
    // The live run's records stay; the dead ones are gone.
    assert_eq!(store.markers(), [marker(3, 300)]);
    assert_eq!(store.take_crash(alive, &[], dir.path()), None);
    assert!(store.last().is_some(), "kept for reporting again");
}

#[test]
fn a_clean_quit_and_a_force_quit_report_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = CrashStore::new(dir.path());
    store.write_marker(&marker(1, 100)).unwrap();
    store
        .write_panic(marker(1, 100).run(), &PanicRecord::default())
        .unwrap();
    store.remove(marker(1, 100).run());
    // Force quit: a marker and nothing else.
    store.write_marker(&marker(2, 200)).unwrap();
    assert_eq!(store.take_crash(|_| false, &[], dir.path()), None);
    assert_eq!(store.last(), None);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

const DIAGNOSTIC: &str = include_str!("crash_fixture.ips");

#[test]
fn a_diagnostic_report_gives_only_the_exception_signal_and_symbols() {
    assert_eq!(
        Diagnostic::parse(DIAGNOSTIC),
        Some(Diagnostic {
            pid: 4242,
            exception: "EXC_BAD_ACCESS".into(),
            signal: "SIGSEGV".into(),
            symbols: vec![
                "_platform_memmove".into(),
                "omni_pane::files::Files::open".into(),
                "-[NSApplication run]".into(),
            ],
        })
    );
    assert_eq!(Diagnostic::parse("{}\nnot json"), None);
    assert_eq!(Diagnostic::parse(""), None);
}

#[test]
fn a_dead_run_with_a_matching_diagnostic_report_is_a_native_crash() {
    let dir = tempfile::tempdir().unwrap();
    let store = CrashStore::new(dir.path().join("Crashes"));
    let reports = dir.path().join("DiagnosticReports");
    std::fs::create_dir_all(&reports).unwrap();
    std::fs::write(reports.join("omni-pane-2026-01-02-030405.ips"), DIAGNOSTIC).unwrap();
    std::fs::write(reports.join("Other-2026.ips"), DIAGNOSTIC).unwrap();

    // Another process id, and a run that began after the report was written.
    store.write_marker(&marker(9, 100)).unwrap();
    store.write_marker(&marker(4242, u64::MAX)).unwrap();
    assert_eq!(store.take_crash(|_| false, &[], &reports), None);

    store.write_marker(&marker(4242, 100)).unwrap();
    let report = store.take_crash(|_| false, &[], &reports).unwrap();
    assert_eq!(report.kind, CrashKind::Native);
    assert_eq!(
        report.exception.as_deref(),
        Some("EXC_BAD_ACCESS (SIGSEGV)")
    );
    let draft = report.draft(true);
    assert!(draft.body.contains("Kind: native crash"));
    assert!(draft.body.contains("omni_pane::files::Files::open"));
    assert_clean(&draft.body);
    assert!(!draft.body.contains("secret"));
}

#[test]
fn backtick_spans_are_redacted_unless_they_are_known_code() {
    assert_eq!(
        redact_message("unknown field `pin 482913 the last value`, expected `name`"),
        "unknown field [redacted]"
    );
    // A backtick inside the data must not end the span early.
    assert_eq!(
        redact_message("unknown field `a`482913`b` in the file"),
        "unknown field [redacted] in the file"
    );
    assert_eq!(redact_message("value `482913"), "value [redacted]");
    for kept in [
        "called `Result::unwrap()` on an `Err` value",
        "assertion `left == right` failed",
    ] {
        assert_eq!(redact_message(kept), kept);
    }
}

#[test]
fn a_caught_panic_is_reported_to_the_app() {
    use std::cell::Cell;
    thread_local! { static CLEARED: Cell<u32> = const { Cell::new(0) }; }
    on_caught_panic(|| CLEARED.set(CLEARED.get() + 1));
    assert!(caught(std::panic::catch_unwind(|| 1)).is_ok());
    assert_eq!(CLEARED.get(), 0);
    assert!(caught(std::panic::catch_unwind(|| panic!("bad file"))).is_err());
    assert_eq!(CLEARED.get(), 1);
}

#[test]
fn a_panic_record_without_a_marker_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let store = CrashStore::new(dir.path());
    let orphan = marker(5, 100).run();
    store.write_panic(orphan, &PanicRecord::default()).unwrap();
    assert_eq!(store.take_crash(|_| false, &[], dir.path()), None);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}
