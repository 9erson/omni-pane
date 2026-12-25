//! Tier 3 document cross-conversion (#645) through a local Pandoc or
//! LibreOffice, run by the sandboxed engine runner.

use crate::convert::FormatId;
use crate::jobs::JobStage;
use crate::tools::{ToolId, ToolLimits, ToolRegistry};
use std::path::Path;
use std::time::Duration;

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(180),
    max_output_bytes: 256 * 1024 * 1024,
};

fn pandoc_name(format: FormatId, writing: bool) -> Option<&'static str> {
    Some(match format {
        FormatId::Docx => "docx",
        FormatId::Odt => "odt",
        FormatId::Rtf => "rtf",
        FormatId::Markdown if writing => "gfm",
        FormatId::Markdown => "markdown",
        FormatId::Html => "html",
        FormatId::Latex => "latex",
        FormatId::Rst => "rst",
        _ => return None,
    })
}

/// Convert `source` into the not yet existing `staged` file.
pub fn execute(
    tools: &ToolRegistry,
    engine: ToolId,
    source: &Path,
    target: FormatId,
    staged: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let format = FormatId::from_path(source).ok_or("Unsupported source format")?;
    // Engines run inside their own scratch folder.
    let source = std::path::absolute(source).map_err(|e| text(&e))?;
    let staged = std::path::absolute(staged).map_err(|e| text(&e))?;
    let command = tools.command(engine).map_err(|e| text(&e))?;
    match engine {
        ToolId::Pandoc => {
            let from = pandoc_name(format, false).ok_or("Pandoc cannot read this format")?;
            let to = pandoc_name(target, true).ok_or("Pandoc cannot write this format")?;
            command
                .args(["-f", from, "-t", to, "--standalone", "-o"])
                .arg(&staged)
                .arg("--")
                .arg(&source)
                .output(&staged)
                .run(&LIMITS, cancelled)
                .map_err(|e| text(&e))?;
        }
        ToolId::LibreOffice => {
            let folder = staged.parent().ok_or("Missing output folder")?;
            let out = JobStage::new_in(folder).map_err(|e| text(&e))?;
            command
                .args(["--convert-to", target.extension(), "--outdir"])
                .arg(out.path())
                .arg(&source)
                .output(out.path())
                .run(&LIMITS, cancelled)
                .map_err(|e| text(&e))?;
            let name = source.file_stem().ok_or("Missing file name")?;
            let mut made = out.path().join(name).into_os_string();
            made.push(format!(".{}", target.extension()));
            std::fs::rename(made, &staged)
                .map_err(|_| "LibreOffice produced no output".to_owned())?;
        }
        _ => return Err("Not a document engine".into()),
    }
    if std::fs::metadata(&staged).is_ok_and(|m| m.len() > 0) {
        Ok(())
    } else {
        Err(format!("{} produced no output", engine.name()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs wherever Pandoc is installed; the route gating is covered without it.
    #[test]
    fn pandoc_round_trips_a_document_through_docx_odt_and_rtf() {
        let tools = crate::tools::registry();
        if tools.command(ToolId::Pandoc).is_err() {
            eprintln!("skipped: pandoc is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut source = dir.path().join("in.md");
        std::fs::write(&source, "# Title\n\nBody text\n").unwrap();
        for (target, name) in [
            (FormatId::Docx, "a.docx"),
            (FormatId::Odt, "b.odt"),
            (FormatId::Rtf, "c.rtf"),
            (FormatId::Latex, "d.tex"),
            (FormatId::Rst, "e.rst"),
            (FormatId::Html, "f.html"),
            (FormatId::Markdown, "g.md"),
        ] {
            let staged = dir.path().join(name);
            execute(tools, ToolId::Pandoc, &source, target, &staged, &|| false)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            source = staged;
        }
        assert!(
            std::fs::read_to_string(source)
                .unwrap()
                .contains("Body text")
        );
    }
}
