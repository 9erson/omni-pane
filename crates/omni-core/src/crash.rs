//! Crash reports: the records a run leaves on disk, what they mean at the next
//! launch, and the redacted text a user may share. No UI and no network.
//!
//! Redaction is by allowlist: a word, path or symbol is shared only when it is
//! known to be harmless. Everything else is replaced, so a file name, account
//! name or token needs no rule of its own to be kept out.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What stands in for anything the report may not carry.
pub const REDACTED: &str = "[redacted]";
/// Events of the crashed run the excerpt may hold.
pub const EXCERPT_EVENTS: usize = 30;
/// The longest issue URL, in bytes.
pub const URL_CAP: usize = 6 * 1024;
const MESSAGE_CAP: usize = 300;
const SYMBOL_CAP: usize = 200;
const SYMBOLS: usize = 40;
const ISSUE_URL: &str = "https://github.com/9erson/omni-pane/issues/new";
const TRIMMED_NOTE: &str = "(Trimmed to fit an issue link.)";

/// The run a marker or panic record belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunId {
    pub pid: u32,
    pub started_ms: u64,
}

/// Written at startup, removed on a clean quit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub pid: u32,
    pub started_ms: u64,
    pub version: String,
    pub commit: Option<String>,
    pub macos: String,
    pub arch: String,
}

impl Marker {
    pub fn run(&self) -> RunId {
        RunId {
            pid: self.pid,
            started_ms: self.started_ms,
        }
    }
}

/// Written by the panic hook. Raw but bounded: it never leaves the Mac, and
/// the report is redacted when it is built.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanicRecord {
    pub message: String,
    pub location: String,
    pub symbols: Vec<String>,
}

impl PanicRecord {
    /// `backtrace` is `std::backtrace::Backtrace` as displayed. Only its
    /// symbol lines are kept, never the source paths below them.
    pub fn new(message: &str, location: &str, backtrace: &str) -> Self {
        Self {
            message: cut(message.lines().next().unwrap_or_default(), 2_000),
            location: cut(location, 1_000),
            symbols: backtrace_symbols(backtrace),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrashKind {
    Panic,
    Native,
}

impl CrashKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::Native => "native crash",
        }
    }
}

/// What is taken from a macOS diagnostic report: nothing else in it is read
/// into a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub pid: u32,
    pub exception: String,
    pub signal: String,
    pub symbols: Vec<String>,
}

impl Diagnostic {
    /// An `.ips` file: a header line of JSON, then the report as JSON.
    pub fn parse(text: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Report {
            pid: u32,
            exception: Exception,
            faulting_thread: usize,
            threads: Vec<Thread>,
        }
        #[derive(Deserialize)]
        struct Exception {
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            signal: String,
        }
        #[derive(Deserialize)]
        struct Thread {
            #[serde(default)]
            frames: Vec<Frame>,
        }
        #[derive(Deserialize)]
        struct Frame {
            symbol: Option<String>,
        }
        let report: Report = serde_json::from_str(text.split_once('\n')?.1).ok()?;
        let frames = &report.threads.get(report.faulting_thread)?.frames;
        Some(Self {
            pid: report.pid,
            exception: safe_word(&report.exception.kind),
            signal: safe_word(&report.exception.signal),
            symbols: frames
                .iter()
                .filter_map(|frame| frame.symbol.as_deref())
                .take(SYMBOLS)
                .map(redact_symbol)
                .collect(),
        })
    }

    /// The report macOS wrote in `dir` for this run.
    fn find(dir: &Path, run: RunId) -> Option<Self> {
        let mut reports: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("omni-pane") && name.ends_with(".ips")
            })
            .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
            .collect();
        reports.sort_by_key(|report| std::cmp::Reverse(report.0));
        let started =
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(run.started_ms))?;
        reports
            .iter()
            // A report older than the run belongs to an earlier process.
            .take_while(|report| report.0 >= started)
            .take(20)
            .filter_map(|report| Self::parse(&read_bounded(&report.1)?))
            .find(|report| report.pid == run.pid)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The run is still going.
    Leave,
    Crash(CrashKind),
    /// Force quit, power loss: not a crash.
    Discard,
}

pub fn classify(alive: bool, panic_record: bool, diagnostic_report: bool) -> Verdict {
    match (alive, panic_record, diagnostic_report) {
        (true, ..) => Verdict::Leave,
        (_, true, _) => Verdict::Crash(CrashKind::Panic),
        (_, false, true) => Verdict::Crash(CrashKind::Native),
        _ => Verdict::Discard,
    }
}

/// A crash as it may be shared: every field has been redacted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashReport {
    pub kind: CrashKind,
    pub version: String,
    pub commit: Option<String>,
    pub macos: String,
    pub arch: String,
    pub message: Option<String>,
    pub location: Option<String>,
    /// A native crash's exception type and signal.
    #[serde(default)]
    pub exception: Option<String>,
    pub symbols: Vec<String>,
    pub excerpt: Vec<String>,
}

/// The issue as it will be opened; `body` is also what Copy Report copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub title: String,
    pub body: String,
    pub url: String,
}

impl CrashReport {
    pub fn panic(marker: &Marker, record: &PanicRecord, excerpt: Vec<String>) -> Self {
        Self {
            message: Some(redact_message(&record.message)),
            location: Some(redact_location(&record.location)),
            symbols: record
                .symbols
                .iter()
                .take(SYMBOLS)
                .map(|symbol| redact_symbol(symbol))
                .collect(),
            ..Self::of(CrashKind::Panic, marker, excerpt)
        }
    }

    pub fn native(marker: &Marker, diagnostic: &Diagnostic, excerpt: Vec<String>) -> Self {
        Self {
            exception: Some(format!("{} ({})", diagnostic.exception, diagnostic.signal)),
            symbols: diagnostic.symbols.clone(),
            ..Self::of(CrashKind::Native, marker, excerpt)
        }
    }

    fn of(kind: CrashKind, marker: &Marker, excerpt: Vec<String>) -> Self {
        Self {
            kind,
            version: safe_word(&marker.version),
            commit: marker.commit.as_deref().map(safe_word),
            macos: safe_word(&marker.macos),
            arch: safe_word(&marker.arch),
            message: None,
            location: None,
            exception: None,
            symbols: Vec::new(),
            excerpt,
        }
    }

    fn title(&self) -> String {
        let place = self
            .location
            .as_deref()
            .filter(|location| !location.contains(REDACTED))
            .or_else(|| self.symbols.first().map(String::as_str));
        let title = match place {
            Some(place) => format!("Crash: {} at {place}", self.kind.label()),
            None => format!("Crash: {}", self.kind.label()),
        };
        cut(&title, 120)
    }

    fn body(&self, symbols: usize, excerpt: usize, include_excerpt: bool) -> String {
        let mut body = String::from("What were you doing when it quit?\n\n\n## Crash\n\n");
        body += &format!("- Omni Pane: {}", self.version);
        if let Some(commit) = &self.commit {
            body += &format!(" ({commit})");
        }
        body += &format!(
            "\n- {}: {} ({})\n- Kind: {}\n",
            if cfg!(target_os = "macos") {
                "macOS"
            } else {
                "System"
            },
            self.macos,
            self.arch,
            self.kind.label()
        );
        if let Some(message) = &self.message {
            body += &format!("- Message: {message}\n");
        }
        if let Some(exception) = &self.exception {
            body += &format!("- Exception: {exception}\n");
        }
        if let Some(location) = &self.location {
            body += &format!("- Location: {location}\n");
        }
        if !self.symbols.is_empty() {
            body += "\n## Backtrace\n\n```\n";
            for symbol in self.symbols.iter().take(symbols) {
                body += symbol;
                body.push('\n');
            }
            body += "```\n";
        }
        if include_excerpt {
            body += "\n## Log excerpt\n\n";
            if self.excerpt.is_empty() {
                body += "No log excerpt exists for this run.\n";
            } else {
                body += "```\n";
                // The last events are the ones nearest the crash.
                let skipped = self.excerpt.len().saturating_sub(excerpt);
                for line in &self.excerpt[skipped..] {
                    body += line;
                    body.push('\n');
                }
                body += "```\n";
            }
        }
        if symbols < self.symbols.len() || (include_excerpt && excerpt < self.excerpt.len()) {
            body.push('\n');
            body += TRIMMED_NOTE;
            body.push('\n');
        }
        body
    }

    /// The draft, trimmed until its URL fits [`URL_CAP`]: the excerpt first,
    /// oldest events first, then the deepest frames.
    pub fn draft(&self, include_excerpt: bool) -> Draft {
        let title = self.title();
        let mut symbols = self.symbols.len();
        let mut excerpt = self.excerpt.len();
        loop {
            let body = self.body(symbols, excerpt, include_excerpt);
            let url = url::Url::parse_with_params(ISSUE_URL, [("title", &title), ("body", &body)])
                .expect("the issue address parses")
                .to_string();
            if url.len() <= URL_CAP {
                return Draft { title, body, url };
            }
            if include_excerpt && excerpt > 0 {
                excerpt -= 1;
            } else if symbols > 0 {
                symbols -= 1;
            } else {
                // Unreachable with the field caps above; never loop.
                return Draft {
                    url: ISSUE_URL.to_owned(),
                    title,
                    body,
                };
            }
        }
    }
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// A short build fact: version, commit, OS or architecture name.
fn safe_word(word: &str) -> String {
    let safe = !word.is_empty()
        && word.len() <= 40
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c));
    if safe {
        word.to_owned()
    } else {
        REDACTED.into()
    }
}

/// Words of the standard library's and this app's panic messages.
const VOCABULARY: &str = "a an and any are arithmetic as assertion at attempt attempted be been \
    borrow borrowed both bounds broken but by byte call called calculate cannot capacity char \
    closed code context could count debug destructor disconnected divide divisor does during \
    empty end entered entity entry error err exceeded expected explicit failed false first for \
    found from function future hashmap has have if implemented in index inside invalid is it its \
    kind last left len length lock main may message missing more must mutably negate \
    nil no none not null object of off ok on once operation option or os out outside overflow \
    panic panicked parse range reached read reading receiver refcell remainder removed result \
    right send sender shift should slice some start state string subtract sync task than that \
    the there thread time to too true type unable unreachable unwind unwrap update updated \
    used utf valid value was when while window with within without would write yet zero add \
    multiply mutex poisoned channel already denied permission such directory file path custom \
    invaliddata invalidinput notfound permissiondenied alreadyexists timedout interrupted \
    unexpectedeof wouldblock brokenpipe other uncategorized unsupported outofmemory \
    unknown field variant parseinterror utf8error fromutf8error recverror senderror poisonerror borrowerror \
    borrowmuterror joinerror accesserror tryfromsliceerror tryfrominterror";

/// Whether a word is part of the message's grammar rather than its data.
fn known(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    VOCABULARY
        .split_ascii_whitespace()
        .any(|known| known == lower)
}

/// The code the standard library's panic messages name. Any other `a::b` could
/// be data.
const CODE_PATHS: [&str; 5] = [
    "Option::unwrap()",
    "Result::unwrap()",
    "Result::unwrap_err()",
    "Option::expect()",
    "Result::expect()",
];

fn safe_token(token: &str) -> bool {
    if token.len() <= 6 && token.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    CODE_PATHS.contains(&token) || known(token) || token.strip_suffix("'t").is_some_and(known)
}

/// What a panic message may show between backticks, as a whole.
fn code_span(span: &str) -> bool {
    CODE_PATHS.contains(&span)
        || [
            "None",
            "Some",
            "Ok",
            "Err",
            "left == right",
            "left != right",
            "async fn",
        ]
        .contains(&span)
}

/// The first line of a panic message with quoted text replaced and every word
/// that is not known to be harmless replaced.
pub fn redact_message(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    let mut out = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if token.is_empty() {
            return;
        }
        // A trailing colon or period is punctuation, not part of the word.
        let word = token.trim_end_matches([':', '.', '\'']);
        let tail = &token[word.len()..];
        let word = word.trim_start_matches('\'');
        let kept = if word.is_empty() || safe_token(word) {
            token.clone()
        } else {
            format!("{REDACTED}{tail}")
        };
        out.push_str(&kept);
        token.clear();
    };
    let mut chars = line.chars().peekable();
    let mut previous = ' ';
    while let Some(c) = chars.next() {
        let opens_quote = c == '"' || (c == '\'' && !previous.is_alphanumeric());
        previous = c;
        if c == '`' {
            flush(&mut token, &mut out);
            let rest: String = chars.clone().collect();
            let end = match rest.find('`') {
                Some(end) if code_span(&rest[..end]) => {
                    out += &format!("`{}`", &rest[..end]);
                    Some(end)
                }
                // Data may hold backticks of its own, so nothing up to the
                // last one on the line can be told apart from it.
                _ => {
                    out.push_str(REDACTED);
                    rest.rfind('`')
                }
            };
            let skipped = end.map_or(rest.len(), |end| end + 1);
            for _ in rest[..skipped].chars() {
                chars.next();
            }
        } else if opens_quote {
            flush(&mut token, &mut out);
            // To the matching quote, or the end of the line without one.
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    chars.next();
                } else if inner == c {
                    break;
                }
            }
            out.push_str(REDACTED);
        } else if c.is_whitespace() || "(){}[],;=<>".contains(c) {
            // `()` after a path belongs to it.
            if c == '(' && token.contains("::") && chars.peek() == Some(&')') {
                token.push_str("()");
                chars.next();
                continue;
            }
            flush(&mut token, &mut out);
            out.push(c);
        } else {
            token.push(c);
        }
    }
    flush(&mut token, &mut out);
    // Runs of replaced words say no more than one.
    let mut joined = out.clone();
    let double = format!("{REDACTED} {REDACTED}");
    while joined.contains(&double) {
        joined = joined.replace(&double, REDACTED);
    }
    cut(&joined, MESSAGE_CAP)
}

/// A source position, kept only from the part of the path that names code:
/// this workspace, a registry crate or the standard library.
pub fn redact_location(location: &str) -> String {
    let after = |marker: &str, skip: usize| {
        let rest = &location[location.find(marker)? + marker.len()..];
        rest.splitn(skip + 1, '/').nth(skip).map(str::to_owned)
    };
    let kept = if location.starts_with("crates/") || location.starts_with("src/") {
        Some(location.to_owned())
    } else {
        after("/registry/src/", 1)
            .or_else(|| after("/git/checkouts/", 2))
            .or_else(|| after("/rustc/", 1))
    };
    match kept {
        Some(kept)
            if kept.len() <= SYMBOL_CAP
                && !kept.contains("..")
                && kept
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.+/:".contains(c)) =>
        {
            kept
        }
        _ => REDACTED.into(),
    }
}

/// A symbol name. Paths, quotes and addresses are not part of one.
pub fn redact_symbol(symbol: &str) -> String {
    let safe = !symbol.is_empty()
        && symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_:<>{}#&*,;()[] .$+-'=!".contains(c));
    if safe {
        cut(symbol, SYMBOL_CAP)
    } else {
        REDACTED.into()
    }
}

/// The symbol names of a displayed backtrace, without the frames that only
/// deliver the panic.
fn backtrace_symbols(backtrace: &str) -> Vec<String> {
    let symbols: Vec<&str> = backtrace
        .lines()
        .filter_map(|line| {
            let (number, symbol) = line.trim_start().split_once(": ")?;
            number.parse::<u32>().ok().map(|_| symbol.trim())
        })
        .collect();
    let start = symbols
        .iter()
        .rposition(|symbol| symbol.contains("panicking::") || symbol.contains("rust_begin_unwind"))
        .map_or(0, |last| last + 1);
    symbols[start..]
        .iter()
        // A frame without a name says nothing and costs link length.
        .filter(|symbol| **symbol != "<unknown>")
        .take(SYMBOLS)
        .map(|symbol| cut(symbol, SYMBOL_CAP))
        .collect()
}

/// The last events the run logged, as `time level target event`. Messages and
/// fields are never read.
pub fn excerpt(log: &str, run: RunId) -> Vec<String> {
    #[derive(Deserialize)]
    struct Line {
        ts_ms: u64,
        level: crate::observability::LogLevel,
        target: String,
        event: String,
        #[serde(default)]
        pid: u32,
    }
    let name = |name: &str| {
        let safe = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphabetic() || "_:".contains(c));
        if safe {
            name.to_owned()
        } else {
            REDACTED.into()
        }
    };
    let mut lines: Vec<(u64, String)> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .filter(|line| line.pid == run.pid && line.ts_ms >= run.started_ms)
        .filter_map(|line| {
            let time = chrono::DateTime::from_timestamp_millis(i64::try_from(line.ts_ms).ok()?)?;
            let text = format!(
                "{} {} {} {}",
                time.format("%Y-%m-%dT%H:%M:%S%.3fZ"),
                line.level.as_str(),
                name(&line.target),
                name(&line.event),
            );
            Some((line.ts_ms, text))
        })
        .collect();
    lines.sort_by_key(|line| line.0);
    let skipped = lines.len().saturating_sub(EXCERPT_EVENTS);
    lines.into_iter().skip(skipped).map(|line| line.1).collect()
}

static SURVIVED: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// What [`caught`] tells the app, once it records panics.
pub fn on_caught_panic(clear: fn()) {
    let _ = SURVIVED.set(clear);
}

/// Wrap every `catch_unwind` the app survives: the panic it caught is not a
/// crash, so its record must not outlive it.
pub fn caught<T>(result: std::thread::Result<T>) -> std::thread::Result<T> {
    if result.is_err()
        && let Some(clear) = SURVIVED.get()
    {
        clear();
    }
    result
}

/// The crash folder under the app's data folder.
#[derive(Clone, Debug)]
pub struct CrashStore {
    dir: PathBuf,
}

/// The largest record or log file read back.
const READ_CAP: u64 = 4 * 1024 * 1024;

fn read_bounded(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(READ_CAP)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staged = path.with_extension("staged");
    std::fs::write(&staged, serde_json::to_vec(value)?)?;
    std::fs::rename(staged, path)
}

impl CrashStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn file(&self, run: RunId, kind: &str) -> PathBuf {
        self.dir
            .join(format!("{}-{}.{kind}", run.pid, run.started_ms))
    }

    pub fn write_marker(&self, marker: &Marker) -> std::io::Result<()> {
        write_json(&self.file(marker.run(), "marker"), marker)
    }

    pub fn write_panic(&self, run: RunId, record: &PanicRecord) -> std::io::Result<()> {
        write_json(&self.file(run, "panic"), record)
    }

    /// The run survived its panic.
    pub fn clear_panic(&self, run: RunId) {
        let _ = std::fs::remove_file(self.file(run, "panic"));
    }

    /// Panic records whose marker is gone can never be reported.
    fn remove_orphans(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            // The marker is written before anything can panic.
            if path.extension().is_some_and(|e| e == "panic")
                && !path.with_extension("marker").exists()
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// A clean quit.
    pub fn remove(&self, run: RunId) {
        let _ = std::fs::remove_file(self.file(run, "marker"));
        let _ = std::fs::remove_file(self.file(run, "panic"));
    }

    fn markers(&self) -> Vec<Marker> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "marker"))
            .filter_map(|path| serde_json::from_str(&read_bounded(&path)?).ok())
            .collect()
    }

    /// Classify every marker left behind, keep the newest crash as the last
    /// report and return it. Each crash is returned once: its records are
    /// removed. `log` is the app's log files and `diagnostics` the folder
    /// macOS writes crash reports to; both are read only if needed.
    pub fn take_crash(
        &self,
        alive: impl Fn(RunId) -> bool,
        log: &[PathBuf],
        diagnostics: &Path,
    ) -> Option<CrashReport> {
        let mut markers = self.markers();
        markers.sort_by_key(|marker| std::cmp::Reverse(marker.started_ms));
        let mut found = None;
        for marker in markers {
            let run = marker.run();
            let panic = read_bounded(&self.file(run, "panic"))
                .and_then(|text| serde_json::from_str::<PanicRecord>(&text).ok());
            let alive = alive(run);
            let diagnostic = (!alive && panic.is_none())
                .then(|| Diagnostic::find(diagnostics, run))
                .flatten();
            match classify(alive, panic.is_some(), diagnostic.is_some()) {
                Verdict::Leave => continue,
                Verdict::Crash(_) if found.is_none() => {
                    let text: String = log.iter().filter_map(|path| read_bounded(path)).collect();
                    let excerpt = excerpt(&text, run);
                    found = panic
                        .map(|record| CrashReport::panic(&marker, &record, excerpt.clone()))
                        .or_else(|| {
                            diagnostic.map(|report| CrashReport::native(&marker, &report, excerpt))
                        });
                }
                _ => {}
            }
            self.remove(run);
        }
        self.remove_orphans();
        if let Some(report) = &found {
            let _ = write_json(&self.last_path(), report);
        }
        found
    }

    pub fn last_path(&self) -> PathBuf {
        self.dir.join("last.json")
    }

    /// The last crash found, for reporting it again.
    pub fn last(&self) -> Option<CrashReport> {
        serde_json::from_str(&read_bounded(&self.last_path())?).ok()
    }
}

#[cfg(test)]
#[path = "crash_test.rs"]
mod tests;
