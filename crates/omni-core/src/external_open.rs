//! GPUI-free external-launch seam (#308): handing a file off to the system's
//! default application without leaving Omni Pane.

use std::io;
use std::path::Path;
#[cfg(unix)]
use std::process::Command;

/// The `open` utility's fixed location.
#[cfg(target_os = "macos")]
const OPEN_BIN: &str = "/usr/bin/open";

/// Open `path` with its default application. Fire-and-forget: `open` returns
/// once the handoff is accepted; the launched application runs independently
/// of Omni Pane.
#[cfg(target_os = "macos")]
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

/// Hand `path` to `xdg-open`, which may stay until the application it started
/// ends, so nothing waits for it.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn open_with_default(path: &Path) -> io::Result<()> {
    use std::process::Stdio;
    let mut child = Command::new("xdg-open")
        .arg(std::path::absolute(path)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                io::Error::other("xdg-open is missing; install the package xdg-utils")
            }
            _ => error,
        })?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Hand `path` to the shell, which picks the application. Explorer would
/// report an error even when it succeeds.
#[cfg(windows)]
pub fn open_with_default(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    // `file:` and the like would otherwise be read as addresses.
    let path: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: a NUL-terminated path that outlives the call; the other
    // pointers may be null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Documented: above 32 is success.
    if result as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
