//! Local-only structured JSON Lines (`.jsonl`) observability layer.
//!
//! No network access or external telemetry. Events are filtered by
//! [`LogLevel`], serialized as one JSON object per line, and optionally
//! written to a size-bounded rotating local file and/or stderr.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default rotation threshold: 2 MiB per log file (current + 1 rotated backup).
pub const DEFAULT_MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// Returns `true` when an event at `event_level` should be emitted under `self`.
    pub fn allows(self, event_level: LogLevel) -> bool {
        self != Self::Off && event_level != Self::Off && event_level <= self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogConfig {
    pub level: LogLevel,
    pub log_to_file: bool,
    pub log_to_stderr: bool,
    pub file_path: Option<PathBuf>,
    pub max_bytes: u64,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            log_to_file: true,
            log_to_stderr: true,
            file_path: None,
            max_bytes: DEFAULT_MAX_LOG_BYTES,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LogEvent {
    pub ts_ms: u64,
    pub level: LogLevel,
    pub target: String,
    pub event: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Value>,
}

impl LogEvent {
    pub fn new(
        level: LogLevel,
        target: impl Into<String>,
        event: impl Into<String>,
        message: impl Into<String>,
        fields: Option<Value>,
    ) -> Self {
        Self {
            ts_ms: now_epoch_ms(),
            level,
            target: target.into(),
            event: event.into(),
            message: message.into(),
            fields,
        }
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Serialize a [`LogEvent`] as a single compact JSON line without a trailing newline.
pub fn format_jsonl(event: &LogEvent) -> String {
    serde_json::to_string(event).unwrap_or_else(|_| {
        format!(
            "{{\"ts_ms\":{},\"level\":\"error\",\"target\":\"observability\",\"event\":\"serialize_error\",\"message\":\"failed to serialize log event\"}}",
            event.ts_ms
        )
    })
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

struct FileSink {
    path: PathBuf,
    max_bytes: u64,
    written: u64,
    writer: BufWriter<File>,
}

impl FileSink {
    fn open(path: PathBuf, max_bytes: u64) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let written = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1024),
            written,
            writer: BufWriter::new(file),
        })
    }

    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let added = line.len() as u64 + 1;
        if self.written > 0 && self.written.saturating_add(added) > self.max_bytes {
            self.rotate()?;
        }
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        self.written = self.written.saturating_add(added);
        Ok(())
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        let _ = self.writer.flush();
        let backup = rotated_path(&self.path);
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&self.path, &backup);
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&self.path)?;
        self.writer = BufWriter::new(file);
        self.written = 0;
        Ok(())
    }
}

pub struct Logger {
    config: Mutex<LogConfig>,
    file: Mutex<Option<FileSink>>,
}

impl Logger {
    pub fn new(config: LogConfig) -> Self {
        let sink = if config.log_to_file {
            config
                .file_path
                .clone()
                .and_then(|p| FileSink::open(p, config.max_bytes).ok())
        } else {
            None
        };
        Self {
            config: Mutex::new(config),
            file: Mutex::new(sink),
        }
    }

    /// Snapshot of the current config (level included).
    pub fn config(&self) -> LogConfig {
        self.config
            .lock()
            .map(|config| config.clone())
            .unwrap_or_default()
    }

    /// Change the live level filter; takes effect on the next event.
    pub fn set_level(&self, level: LogLevel) {
        if let Ok(mut config) = self.config.lock() {
            config.level = level;
        }
    }

    pub fn emit(&self, event: &LogEvent) {
        let Ok(config) = self.config.lock() else {
            return;
        };
        if !config.level.allows(event.level) {
            return;
        }
        let line = format_jsonl(event);
        if config.log_to_stderr {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "{line}");
        }
        drop(config);
        if let Ok(mut guard) = self.file.lock()
            && let Some(sink) = guard.as_mut()
        {
            let _ = sink.write_line(&line);
        }
    }
}

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Initialize the process-wide logger once. Subsequent calls are no-ops.
pub fn init(config: LogConfig) {
    let _ = GLOBAL.set(Logger::new(config));
}

/// Change the live level filter of the process-wide logger. No-op before
/// [`init`] has run.
pub fn set_level(level: LogLevel) {
    if let Some(logger) = GLOBAL.get() {
        logger.set_level(level);
    }
}

pub fn log(
    level: LogLevel,
    target: &str,
    event: &str,
    message: impl Into<String>,
    fields: Option<Value>,
) {
    let ev = LogEvent::new(level, target, event, message, fields);
    if let Some(logger) = GLOBAL.get() {
        logger.emit(&ev);
    } else if level <= LogLevel::Error {
        let line = format_jsonl(&ev);
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(stderr, "{line}");
    }
}

pub fn error(target: &str, event: &str, message: impl Into<String>, fields: Option<Value>) {
    log(LogLevel::Error, target, event, message, fields);
}

pub fn warn(target: &str, event: &str, message: impl Into<String>, fields: Option<Value>) {
    log(LogLevel::Warn, target, event, message, fields);
}

pub fn info(target: &str, event: &str, message: impl Into<String>, fields: Option<Value>) {
    log(LogLevel::Info, target, event, message, fields);
}

pub fn debug(target: &str, event: &str, message: impl Into<String>, fields: Option<Value>) {
    log(LogLevel::Debug, target, event, message, fields);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn level_filtering_follows_severity_order() {
        assert!(!LogLevel::Off.allows(LogLevel::Error));
        assert!(!LogLevel::Info.allows(LogLevel::Off));
        assert!(LogLevel::Info.allows(LogLevel::Error));
        assert!(LogLevel::Info.allows(LogLevel::Warn));
        assert!(LogLevel::Info.allows(LogLevel::Info));
        assert!(!LogLevel::Info.allows(LogLevel::Debug));
        assert!(!LogLevel::Info.allows(LogLevel::Trace));
        assert!(LogLevel::Trace.allows(LogLevel::Debug));
    }

    #[test]
    fn jsonl_format_is_single_line_and_escapes_special_chars() {
        let event = LogEvent {
            ts_ms: 1_700_000_000_000,
            level: LogLevel::Warn,
            target: "omni_pane::viewer".into(),
            event: "decode_warn".into(),
            message: "bad \"line\"\nnext".into(),
            fields: Some(json!({ "path": "/tmp/a.jpg", "attempt": 2 })),
        };
        let line = format_jsonl(&event);
        assert!(!line.contains('\n'));
        let parsed: Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(parsed["ts_ms"], 1_700_000_000_000u64);
        assert_eq!(parsed["level"], "warn");
        assert_eq!(parsed["target"], "omni_pane::viewer");
        assert_eq!(parsed["event"], "decode_warn");
        assert_eq!(parsed["message"], "bad \"line\"\nnext");
        assert_eq!(parsed["fields"]["attempt"], 2);
    }

    #[test]
    fn file_sink_rotates_when_exceeding_max_bytes() {
        let dir = std::env::temp_dir().join(format!("omni-obs-rot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log_path = dir.join("omni-pane.jsonl");
        let backup_path = rotated_path(&log_path);

        let logger = Logger::new(LogConfig {
            level: LogLevel::Debug,
            log_to_file: true,
            log_to_stderr: false,
            file_path: Some(log_path.clone()),
            max_bytes: 1024,
        });

        let payload = "x".repeat(300);
        for i in 0..8 {
            let ev = LogEvent::new(
                LogLevel::Info,
                "test",
                "tick",
                format!("{i}:{payload}"),
                None,
            );
            logger.emit(&ev);
        }

        assert!(log_path.exists(), "active log file should exist");
        assert!(backup_path.exists(), "rotated backup file should exist");
        let active_len = fs::metadata(&log_path).unwrap().len();
        assert!(active_len > 0 && active_len <= 1024);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_level_changes_the_live_filter() {
        let dir = std::env::temp_dir().join(format!("omni-obs-lvl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log_path = dir.join("omni-pane.jsonl");

        let logger = Logger::new(LogConfig {
            level: LogLevel::Debug,
            log_to_file: true,
            log_to_stderr: false,
            file_path: Some(log_path.clone()),
            max_bytes: DEFAULT_MAX_LOG_BYTES,
        });
        logger.emit(&LogEvent::new(LogLevel::Debug, "t", "a", "first", None));
        assert_eq!(logger.config().level, LogLevel::Debug);

        logger.set_level(LogLevel::Warn);
        assert_eq!(logger.config().level, LogLevel::Warn);
        logger.emit(&LogEvent::new(LogLevel::Debug, "t", "b", "hidden", None));
        logger.emit(&LogEvent::new(LogLevel::Info, "t", "c", "hidden too", None));
        logger.emit(&LogEvent::new(LogLevel::Warn, "t", "d", "shown", None));

        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("\"a\""));
        assert!(!content.contains("hidden"));
        assert!(content.contains("\"d\""));

        let _ = fs::remove_dir_all(&dir);
    }
}
