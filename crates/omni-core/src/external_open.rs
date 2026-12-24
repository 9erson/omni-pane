//! GPUI-free external-launch seam (#308): handing a file off to macOS'
//! default application without leaving Omni Pane, via the `open`
//! utility. The launch description is built here so the shell only
//! executes it, and #247 can later substitute a registered application
//! (`Other…`, the submenu) without touching the menu or dispatch code.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The `open` utility's fixed location, matching the existing
/// external-launch call sites (pdf.rs, large_file.rs).
const OPEN_BIN: &str = "/usr/bin/open";

/// One external launch: an optional registered application bundle
/// identifier or path (`None` = the file's default application) and the
/// single file to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalLaunch {
    /// `Some(app)` opens with that application (`open -a`); `None` uses
    /// the default handler for the file type.
    pub app: Option<String>,
    pub path: PathBuf,
}

/// The argv the launch maps to, exposed separately so tests never spawn.
pub fn command_args(launch: &ExternalLaunch) -> Vec<String> {
    let mut args = Vec::with_capacity(3);
    if let Some(app) = &launch.app {
        args.push("-a".to_string());
        args.push(app.clone());
    }
    args.push(launch.path.display().to_string());
    args
}

/// Execute a launch. Fire-and-forget: `open` returns once the handoff
/// is accepted; the launched application runs independently of Omni Pane.
pub fn launch(launch: &ExternalLaunch) -> io::Result<()> {
    let mut cmd = Command::new(OPEN_BIN);
    for arg in command_args(launch) {
        cmd.arg(arg);
    }
    let output = cmd.output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}

/// Convenience: open `path` with its default application.
pub fn open_with_default(path: &Path) -> io::Result<()> {
    launch(&ExternalLaunch {
        app: None,
        path: path.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_launch_passes_only_the_path() {
        let args = command_args(&ExternalLaunch {
            app: None,
            path: PathBuf::from("/tmp/report.md"),
        });
        assert_eq!(args, vec!["/tmp/report.md"]);
    }

    #[test]
    fn app_launch_uses_the_application_flag() {
        let args = command_args(&ExternalLaunch {
            app: Some("com.apple.TextEdit".into()),
            path: PathBuf::from("/tmp/report.md"),
        });
        assert_eq!(args, vec!["-a", "com.apple.TextEdit", "/tmp/report.md"]);
    }
}
