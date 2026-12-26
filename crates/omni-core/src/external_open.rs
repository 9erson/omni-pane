//! GPUI-free external-launch seam (#308): handing a file off to macOS'
//! default application without leaving Omni Pane, via the `open`
//! utility.

use std::io;
use std::path::Path;
use std::process::Command;

/// The `open` utility's fixed location, matching the existing
/// external-launch call sites (pdf.rs, large_file.rs).
const OPEN_BIN: &str = "/usr/bin/open";

/// Open `path` with its default application. Fire-and-forget: `open` returns
/// once the handoff is accepted; the launched application runs independently
/// of Omni Pane.
pub fn open_with_default(path: &Path) -> io::Result<()> {
    let output = Command::new(OPEN_BIN)
        .arg(path.display().to_string())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(())
}
