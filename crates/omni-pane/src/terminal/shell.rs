//! Which shell a terminal starts when the environment names none.

/// The program and its arguments.
pub(super) struct Shell {
    pub program: String,
    pub args: Vec<String>,
}

#[cfg(unix)]
pub(super) fn default_program() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .or_else(login_shell)
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "/bin/zsh"
            } else {
                "/bin/sh"
            }
            .into()
        })
}

/// The shell of the user's account.
#[cfg(all(unix, not(target_os = "macos")))]
fn login_shell() -> Option<String> {
    // SAFETY: the entry is static storage or null, and its text is copied
    // before anything can replace it.
    let shell = unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            return None;
        }
        std::ffi::CStr::from_ptr((*entry).pw_shell)
            .to_str()
            .ok()?
            .to_owned()
    };
    std::path::Path::new(&shell).is_file().then_some(shell)
}

#[cfg(target_os = "macos")]
fn login_shell() -> Option<String> {
    None
}

/// PowerShell, or the command prompt. `SHELL` is ignored: tools that set it on
/// Windows mean a path of their own.
#[cfg(windows)]
pub(super) fn default_program() -> String {
    let powershell = std::env::var_os("SystemRoot").map(|root| {
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
    });
    match powershell.filter(|path| path.is_file()) {
        Some(path) => path.to_string_lossy().into_owned(),
        None => std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()),
    }
}

/// How `program` is started: as a login shell where there is such a thing.
pub(super) fn command(program: &str) -> Shell {
    Shell {
        program: program.to_owned(),
        args: if cfg!(windows) {
            Vec::new()
        } else {
            vec!["-l".into()]
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_default_shell_exists() {
        assert!(std::path::Path::new(&super::default_program()).is_file());
    }
}
