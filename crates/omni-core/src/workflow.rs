//! Gated workflow-timing spans for user-facing workflows.
//!
//! [`span`] starts a [`Span`] only when verbose timing is on; otherwise it
//! returns `None` after a single relaxed atomic load (~1 ns), so disabled
//! instrumentation costs effectively nothing. A span emits exactly one line
//! per workflow run:
//!
//! ```text
//! workflow=tab_open duration_us=1240 kind=Media ext=pdf
//! ```
//!
//! on stderr, and the same measurement as a JSON Lines event through
//! [`crate::observability`] (`target: "workflow"`, `event: "workflow_timing"`,
//! fields `workflow` / `duration_us` plus any span fields).
//!
//! Verbose timing turns on when
//!
//! * the process env carries [`ENV_VAR`] (`OMNI_PERF_VERBOSE=1`; `0`,
//!   `false`, `off`, `no` keep it off),
//! * the binary was built with `OMNI_PERF_ALWAYS_ON` set (the compile-time
//!   switch used for performance passes), or
//! * [`set_verbose`] is called at runtime (the app enables it when the
//!   settings log level is `trace`).

use std::fmt::Display;
use std::io::Write as _;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use crate::observability::{self, LogLevel};

/// Environment variable that switches verbose timing on.
pub const ENV_VAR: &str = "OMNI_PERF_VERBOSE";

/// Compile-time switch: built with `OMNI_PERF_ALWAYS_ON` set, every span
/// records regardless of the environment.
pub const ALWAYS_ON: bool = option_env!("OMNI_PERF_ALWAYS_ON").is_some();

/// 0 = undecided, 1 = off, 2 = on.
static GATE: AtomicU8 = AtomicU8::new(0);

/// Force verbose timing on or off at runtime, overriding the env gate.
pub fn set_verbose(on: bool) {
    GATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

fn env_allows() -> bool {
    match std::env::var(ENV_VAR) {
        Ok(value) => {
            let v = value.to_ascii_lowercase();
            !(v.is_empty() || v == "0" || v == "false" || v == "off" || v == "no")
        }
        Err(_) => false,
    }
}

/// Whether spans currently record. First call resolves the env gate.
pub fn verbose() -> bool {
    match GATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = ALWAYS_ON || env_allows();
            GATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// One timed workflow run. Fields attach after creation (still gated: the
/// span only exists when timing is on) and drop emits the measurement.
pub struct Span {
    name: &'static str,
    start: Instant,
    fields: Vec<(&'static str, String)>,
    done: bool,
}

impl Span {
    /// Attach a `key=value` pair to the emitted line and JSONL fields.
    pub fn set_field(&mut self, key: &'static str, value: impl Display) {
        self.fields.push((key, value.to_string()));
    }

    /// `duration_us` for this span so far, without ending it.
    pub fn elapsed_us(&self) -> u128 {
        self.start.elapsed().as_micros()
    }

    /// Emit now and mark the span done, so [`Drop`] stays silent. Ends the
    /// span before an outer scope does.
    pub fn finish(mut self) {
        self.done = true;
        self.emit();
    }

    fn duration_us(&self) -> u128 {
        self.start.elapsed().as_micros()
    }

    /// The plain parseable stderr line: `workflow=<name> duration_us=<n>` plus
    /// attached fields. Values containing whitespace are quoted.
    fn line(&self) -> String {
        format_measurement(self.name, self.duration_us(), &self.fields)
    }

    fn emit(&self) {
        emit_measurement(self.name, self.duration_us(), &self.fields);
    }
}

fn quote(value: &str) -> String {
    if value.chars().any(|c| c.is_whitespace()) {
        format!("\"{value}\"")
    } else {
        value.to_owned()
    }
}

/// `workflow=<name> duration_us=<n>` plus attached fields.
fn format_measurement(name: &str, duration_us: u128, fields: &[(&str, String)]) -> String {
    let mut line = format!("workflow={name} duration_us={duration_us}");
    for (key, value) in fields {
        line.push(' ');
        line.push_str(key);
        line.push('=');
        line.push_str(&quote(value));
    }
    line
}

/// Write one measurement to stderr and the observability JSONL sink.
fn emit_measurement(name: &str, duration_us: u128, fields: &[(&str, String)]) {
    let line = format_measurement(name, duration_us, fields);
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let mut map = serde_json::json!({
        "workflow": name,
        "duration_us": duration_us as u64,
    });
    for (key, value) in fields {
        map[key] = serde_json::json!(value);
    }
    observability::log(
        LogLevel::Info,
        "workflow",
        "workflow_timing",
        name,
        Some(map),
    );
}

/// Emit a completed measurement for work that crosses await points and
/// cannot carry a [`Span`]. No-op unless verbose timing is on.
pub fn emit_duration(name: &'static str, duration_us: u128, fields: &[(&str, &str)]) {
    if !verbose() {
        return;
    }
    let fields: Vec<(&str, String)> = fields
        .iter()
        .map(|(key, value)| (*key, (*value).to_owned()))
        .collect();
    emit_measurement(name, duration_us, &fields);
}

impl Drop for Span {
    fn drop(&mut self) {
        if !self.done {
            self.emit();
        }
    }
}

/// Start a timing span when verbose timing is on; `None` otherwise (a single
/// atomic load — safe to sprinkle on every workflow seam).
pub fn span(name: &'static str) -> Option<Span> {
    if verbose() {
        Some(Span {
            name,
            start: Instant::now(),
            fields: Vec::new(),
            done: false,
        })
    } else {
        None
    }
}

/// A file extension for span fields (`""` when the path has none).
pub fn path_ext(path: &std::path::Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gate is process-global, so every test in this module holds it.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn disabled_span_is_none_and_gate_starts_closed() {
        let _guard = lock();
        // Env var absent in tests; never force-enabled at build time.
        assert!(!env_allows());
        set_verbose(false);
        assert!(!verbose(), "gate off => off");
        assert!(span("never").is_none());
    }

    #[test]
    fn set_verbose_turns_spans_on() {
        let _guard = lock();
        set_verbose(true);
        assert!(verbose());
        let mut sp = span("test_workflow").expect("span exists when verbose");
        sp.set_field("kind", "Media");
        sp.set_field("ext", "pdf");
        let line = sp.line();
        assert!(
            line.starts_with("workflow=test_workflow duration_us="),
            "{line}"
        );
        assert!(line.contains(" kind=Media"), "{line}");
        assert!(line.contains(" ext=pdf"), "{line}");
        set_verbose(false);
        assert!(!verbose());
        assert!(span("never_again").is_none());
    }

    #[test]
    fn field_values_with_spaces_are_quoted() {
        let _guard = lock();
        set_verbose(true);
        let mut sp = span("quoted").expect("span");
        sp.set_field("path", "/tmp/a b/c.png");
        let line = sp.line();
        assert!(line.contains(" path=\"/tmp/a b/c.png\""), "{line}");
        set_verbose(false);
    }

    #[test]
    fn parseable_line_fields_split_cleanly() {
        let _guard = lock();
        set_verbose(true);
        let mut sp = span("parse").expect("span");
        sp.set_field("kind", "Media");
        sp.set_field("ext", "pdf");
        let line = sp.line();
        let mut fields = std::collections::BTreeMap::new();
        for pair in line.split_whitespace() {
            let (k, v) = pair.split_once('=').expect("every token is key=value");
            fields.insert(k.to_owned(), v.to_owned());
        }
        assert_eq!(fields["workflow"], "parse");
        assert!(fields["duration_us"].parse::<u64>().is_ok());
        assert_eq!(fields["kind"], "Media");
        assert_eq!(fields["ext"], "pdf");
        set_verbose(false);
    }

    #[test]
    fn path_ext_reports_last_extension() {
        assert_eq!(path_ext(std::path::Path::new("/a/b.PDF")), "PDF");
        assert_eq!(path_ext(std::path::Path::new("/a/b.tar.gz")), "gz");
        assert_eq!(path_ext(std::path::Path::new("/a/noext")), "");
    }
}
