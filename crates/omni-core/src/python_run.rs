//! Pure, GPUI-free foundations of the Python run tool: virtualenv discovery
//! and shell-quoted run-command building.
//!
//! [`resolve_python`] walks upward from a script's directory looking for the
//! nearest virtualenv Python (`.venv/bin/python`, then `venv/bin/python`),
//! falling back to `python3` from PATH when no virtualenv exists. The walk is
//! bounded per the folder-size budget discipline: deep trees abort observably
//! and symlink cycles terminate. [`build_python_command`] combines the
//! resolved interpreter and script into a single-quote-escaped command string
//! with a trailing newline. Discovery is strictly local: no network, nothing
//! leaves the machine.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Maximum number of ancestor directories the resolver will visit before it
/// gives up and reports truncation.
pub const MAX_WALK_DEPTH: usize = 64;

/// Where the resolved interpreter came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterpreterSource {
    /// A virtualenv found above the script (path is the interpreter).
    Virtualenv(PathBuf),
    /// No virtualenv anywhere above the script; PATH's `python3`.
    Path,
}

/// The outcome of resolving an interpreter for a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonResolution {
    pub interpreter: String,
    pub source: InterpreterSource,
    /// Set when the upward walk hit the depth budget or a symlink cycle
    /// before finishing, so a hit is observable rather than silent.
    pub walk_truncated: bool,
}

/// Candidate virtualenv directory names, in preference order.
const VENV_DIRS: [&str; 2] = [".venv", "venv"];

/// Resolve the Python interpreter for `script` with the default walk budget.
pub fn resolve_python(script: &Path) -> PythonResolution {
    resolve_python_with_budget(script, MAX_WALK_DEPTH)
}

/// Resolve with an explicit ancestor-visit budget (used by tests to make the
/// bound observable on small fixture trees).
pub fn resolve_python_with_budget(script: &Path, budget: usize) -> PythonResolution {
    let start = script
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut dir = Some(start);
    let mut visited = BTreeSet::new();
    let mut truncated = false;
    let mut remaining = budget;

    while let Some(current) = dir {
        // Bounded: once the budget is spent we stop walking and report it.
        if remaining == 0 {
            truncated = true;
            break;
        }
        remaining -= 1;

        // Symlink cycles terminate: a directory whose canonical form we have
        // already visited ends the walk and reports truncation.
        let canonical = current
            .canonicalize()
            .unwrap_or_else(|_| current.to_path_buf());
        if !visited.insert(canonical) {
            truncated = true;
            break;
        }

        for venv in VENV_DIRS {
            let candidate = current.join(venv).join("bin").join("python");
            if candidate.is_file() {
                return PythonResolution {
                    interpreter: candidate.to_string_lossy().into_owned(),
                    source: InterpreterSource::Virtualenv(candidate),
                    walk_truncated: truncated,
                };
            }
        }

        dir = current.parent();
    }

    PythonResolution {
        interpreter: "python3".to_string(),
        source: InterpreterSource::Path,
        walk_truncated: truncated,
    }
}

/// Build one shell-quoted run command: `'<interpreter>' '<script>'` with a
/// trailing newline. Every embedded single quote becomes the `'\''` escape.
pub fn build_python_command(interpreter: &str, script: &str) -> String {
    format!("{} {}\n", shell_quote(interpreter), shell_quote(script))
}

/// Single-quote a string for POSIX shells: `'…'` with `'` escaped as `'\''`.
pub fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Create a fresh temp directory tree for one test.
    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "omni-core-python-run-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn write_python(root: &Path, venv_dir: &str) {
        let bin = root.join(venv_dir).join("bin");
        fs::create_dir_all(&bin).expect("create venv bin");
        fs::write(bin.join("python"), "#!/bin/sh\n").expect("write python stub");
    }

    #[test]
    fn finds_the_nearest_venv_python_walking_upward() {
        let root = temp_root("nearest");
        let project = root.join("project");
        let nested = project.join("src").join("pkg");
        fs::create_dir_all(&nested).expect("nested dirs");
        write_python(&project, ".venv");

        let script = nested.join("tool.py");
        fs::write(&script, "print(1)\n").expect("script");
        let resolved = resolve_python(&script);

        assert_eq!(
            resolved.interpreter,
            project
                .join(".venv")
                .join("bin")
                .join("python")
                .to_string_lossy()
        );
        assert_eq!(
            resolved.source,
            InterpreterSource::Virtualenv(project.join(".venv").join("bin").join("python"))
        );
        assert!(!resolved.walk_truncated);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prefers_dot_venv_over_venv_in_the_same_directory() {
        let root = temp_root("pref-dot");
        write_python(&root, "venv");
        write_python(&root, ".venv");
        let script = root.join("main.py");
        fs::write(&script, "").expect("script");

        let resolved = resolve_python(&script);
        let expected = root.join(".venv").join("bin").join("python");
        assert_eq!(resolved.interpreter, expected.to_string_lossy());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn falls_back_to_python3_when_no_venv_exists() {
        let root = temp_root("fallback");
        let nested = root.join("a").join("b");
        fs::create_dir_all(&nested).expect("dirs");
        let script = nested.join("s.py");
        fs::write(&script, "").expect("script");

        let resolved = resolve_python(&script);
        assert_eq!(resolved.interpreter, "python3");
        assert_eq!(resolved.source, InterpreterSource::Path);
        assert!(!resolved.walk_truncated);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn deep_trees_hit_the_budget_observably() {
        let root = temp_root("deep");
        // A chain deeper than a tiny budget, with a venv only at the very top
        // so an unbounded walk would find it and a bounded one must not.
        let mut dir = root.clone();
        for i in 0..8 {
            dir = dir.join(format!("d{i}"));
            fs::create_dir_all(&dir).expect("dir");
        }
        write_python(&root, ".venv");
        let script = dir.join("s.py");
        fs::write(&script, "").expect("script");

        let resolved = resolve_python_with_budget(&script, 3);
        assert_eq!(resolved.interpreter, "python3");
        assert!(resolved.walk_truncated, "budget exhaustion must be visible");
        assert_eq!(resolved.source, InterpreterSource::Path);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cycles_terminate_the_walk() {
        use std::os::unix::fs::symlink;
        let root = temp_root("cycle");
        let inner = root.join("inner");
        fs::create_dir_all(&inner).expect("inner");
        // inner/loop -> root: walking up from inner/loop/x.py revisits root forever.
        symlink(&root, inner.join("loop")).expect("symlink");
        let script = inner.join("loop").join("x.py");
        fs::write(&script, "").expect("script");

        let resolved = resolve_python(&script);
        assert_eq!(resolved.interpreter, "python3");
        assert!(
            resolved.walk_truncated,
            "a cycle must be reported as truncation"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn quotes_ordinary_paths() {
        assert_eq!(shell_quote("/usr/bin/python3"), "'/usr/bin/python3'");
        assert_eq!(
            build_python_command("/usr/bin/python3", "/tmp/main.py"),
            "'/usr/bin/python3' '/tmp/main.py'\n"
        );
    }

    #[test]
    fn quotes_paths_with_spaces() {
        let cmd = build_python_command("/usr/bin/python3", "/Users/me/My Scripts/app.py");
        assert_eq!(cmd, "'/usr/bin/python3' '/Users/me/My Scripts/app.py'\n");
        assert!(cmd.ends_with('\n'));
        assert!(!cmd.contains(" My Scripts/app.py' '"));
    }

    #[test]
    fn escapes_embedded_single_quotes() {
        let cmd = build_python_command("/usr/bin/python3", "/tmp/it's.py");
        // The POSIX idiom: '…'\''…' keeps the literal quote in the argument.
        assert_eq!(cmd, "'/usr/bin/python3' '/tmp/it'\\''s.py'\n");
    }
}
