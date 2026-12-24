//! What a run did, as text for people or JSON for scripts.

use std::io::Write;
use std::path::Path;

use omni_core::convert::{FidelityNote, FidelitySeverity};
use serde_json::{Value, json};

pub const OK: u8 = 0;
pub const FAILED: u8 = 1;
pub const USAGE: u8 = 2;
pub const MISSING_ENGINE: u8 = 3;
pub const EXISTS: u8 = 4;
pub const INTERRUPTED: u8 = 130;

/// A run that stopped before or instead of producing results.
#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl Failure {
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            code: USAGE,
            message: message.into(),
        }
    }
}

#[derive(Default)]
pub struct Report {
    pub json: bool,
    pub code: u8,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    /// Plain runs only, on standard error.
    pub messages: Vec<String>,
    /// The listing or run fields, merged into the JSON object.
    pub body: serde_json::Map<String, Value>,
    /// The plain-text equivalent of `body`.
    pub lines: Vec<String>,
}

impl Report {
    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.body.insert(key.to_owned(), value.into());
    }

    pub fn planned(&mut self, outputs: &[(&Path, std::path::PathBuf)], print: bool) {
        let rows: Vec<Value> = outputs
            .iter()
            .map(|(source, output)| json!({ "source": source, "output": output }))
            .collect();
        self.set("planned", rows);
        if print {
            self.lines.extend(
                outputs.iter().map(|(source, output)| {
                    format!("{} -> {}", source.display(), output.display())
                }),
            );
        }
    }

    /// Disclosures. A real plain run keeps standard output to the written
    /// paths, so there they go to standard error.
    pub fn notes(&mut self, notes: &[FidelityNote], dry_run: bool) {
        let severity = |note: &FidelityNote| match note.severity {
            FidelitySeverity::Info => "info",
            FidelitySeverity::Warning => "warning",
        };
        let rows: Vec<Value> = notes
            .iter()
            .map(|n| json!({ "severity": severity(n), "title": n.title, "detail": n.detail }))
            .collect();
        self.set("notes", rows);
        let text = notes
            .iter()
            .map(|n| format!("note ({}): {}. {}", severity(n), n.title, n.detail));
        if dry_run {
            self.lines.extend(text);
        } else {
            self.messages.extend(text);
        }
    }

    /// Print everything. Errors and warnings of plain runs go to stderr. A
    /// closed pipe is not an error.
    pub fn print(mut self) -> u8 {
        let mut out = std::io::stdout().lock();
        let mut err = std::io::stderr().lock();
        if self.json {
            self.set("ok", self.code == OK);
            self.set("exit_code", self.code);
            let warnings = std::mem::take(&mut self.warnings);
            self.set("warnings", warnings);
            if let Some(error) = self.error.take() {
                self.set("error", error);
            }
            let _ = writeln!(out, "{}", Value::Object(self.body));
            return self.code;
        }
        for message in &self.messages {
            let _ = writeln!(err, "{message}");
        }
        for warning in &self.warnings {
            let _ = writeln!(err, "warning: {warning}");
        }
        for line in &self.lines {
            let _ = writeln!(out, "{line}");
        }
        if let Some(error) = &self.error {
            let _ = writeln!(err, "error: {error}");
        }
        self.code
    }
}
