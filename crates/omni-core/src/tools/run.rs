//! Running one engine, contained.

use super::ToolId;
use crate::jobs::JobStage;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Longest wait between checks for exit, limits and cancellation. Waits start
/// short so quick requests return quickly.
const POLL: Duration = Duration::from_millis(20);
const MAX_STDERR_BYTES: u64 = 16 * 1024 * 1024;
const STDERR_TAIL_BYTES: u64 = 4096;

/// Denies IP traffic and name lookups to the engine and its children, on top
/// of each engine's own flags.
#[cfg(target_os = "macos")]
const SANDBOX: &str = "/usr/bin/sandbox-exec";
#[cfg(target_os = "macos")]
const NO_NETWORK: &str = "(version 1)(allow default)\
    (deny network-outbound (remote ip))\
    (deny network-inbound (local ip))\
    (deny network-bind (local ip))\
    (deny network-outbound (literal \"/private/var/run/mDNSResponder\"))";

/// LibreOffice's throwaway profile: no macros, no remote references.
const OFFICE_SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<oor:items xmlns:oor="http://openoffice.org/2001/registry" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="DisableMacrosExecution" oor:op="fuse"><value>true</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="MacroSecurityLevel" oor:op="fuse"><value>3</value></prop></item>
<item oor:path="/org.openoffice.Office.Common/Security/Scripting"><prop oor:name="BlockUntrustedRefererLinks" oor:op="fuse"><value>true</value></prop></item>
</oor:items>
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolLimits {
    pub timeout: Duration,
    /// Cap on standard output and on the watched output, each.
    pub max_output_bytes: u64,
}

#[derive(Debug, Default)]
pub struct ToolOutput {
    pub stdout: Vec<u8>,
    /// The end of what the engine wrote to standard error.
    pub stderr: String,
}

#[derive(Debug)]
pub enum ToolError {
    Unavailable(ToolId),
    Cancelled,
    TimedOut(ToolId, Duration),
    OutputTooLarge(ToolId, u64),
    /// It ran and reported failure; the text is its last diagnostic line.
    Failed(ToolId, String),
    Io(io::Error),
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(tool) => write!(f, "{} is not installed", tool.name()),
            Self::Cancelled => write!(f, "Cancelled"),
            Self::TimedOut(tool, limit) => {
                write!(
                    f,
                    "{} exceeded the {} s time limit",
                    tool.name(),
                    limit.as_secs()
                )
            }
            Self::OutputTooLarge(tool, limit) => {
                write!(f, "{} exceeded the {limit}-byte output limit", tool.name())
            }
            Self::Failed(tool, message) if message.is_empty() => {
                write!(f, "{} could not process this file", tool.name())
            }
            Self::Failed(tool, message) => write!(f, "{}: {message}", tool.name()),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ToolError {}

impl From<io::Error> for ToolError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// One invocation of an engine by absolute path with a fixed argument list.
///
/// Every run gets a clean environment, a private home and temporary folder
/// that vanish afterwards, no standard input, no network, and the engine's
/// own safety flags ahead of the caller's arguments. Pass files as absolute
/// paths: the working directory is the private folder, and a relative name
/// could be mistaken for an option.
pub struct ToolCommand {
    tool: ToolId,
    path: PathBuf,
    args: Vec<OsString>,
    output: Option<PathBuf>,
    /// Processes a file, as opposed to answering an information request.
    hardened: bool,
}

impl ToolCommand {
    pub(super) fn new(tool: ToolId, path: &Path) -> Self {
        Self {
            tool,
            path: path.to_owned(),
            args: Vec::new(),
            output: None,
            hardened: true,
        }
    }

    /// An engine that is part of macOS, never a same-named one from
    /// elsewhere.
    pub(crate) fn system(tool: ToolId) -> Result<Self, ToolError> {
        let path = Path::new("/usr/bin").join(tool.binary());
        if !path.is_file() {
            return Err(ToolError::Unavailable(tool));
        }
        Ok(Self::new(tool, &path))
    }

    /// For `--version` style requests, which some engines only recognize
    /// without other flags. Opens no file.
    pub(super) fn information(tool: ToolId, path: &Path) -> Self {
        Self {
            hardened: false,
            ..Self::new(tool, path)
        }
    }

    /// FFmpeg applies its protocol whitelist per input, so every `-i` gets
    /// one here and callers cannot forget it.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        let arg = arg.as_ref();
        if matches!(self.tool, ToolId::Ffmpeg | ToolId::Ffprobe) && arg == "-i" {
            self.args
                .extend(["-protocol_whitelist", "file"].map(OsString::from));
        }
        self.args.push(arg.to_owned());
        self
    }

    pub fn args(self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        args.into_iter().fold(self, Self::arg)
    }

    /// The file or folder the engine writes, held to the byte cap while it
    /// runs. Does not add an argument.
    pub fn output(mut self, path: &Path) -> Self {
        self.output = Some(path.to_owned());
        self
    }

    fn safety_args(&self, scratch: &Path) -> Vec<OsString> {
        let fixed: &[&str] = match self.tool {
            ToolId::Ffmpeg => &["-nostdin", "-v", "error"],
            ToolId::Ffprobe => &["-v", "error"],
            ToolId::Ghostscript => &["-dSAFER", "-dBATCH", "-dNOPAUSE", "-q"],
            ToolId::Pandoc => &["--sandbox"],
            // Must come first: skips a user configuration file, which is Perl.
            ToolId::ExifTool => &["-config", ""],
            ToolId::LibreOffice => &[
                "--headless",
                "--nologo",
                "--nodefault",
                "--norestore",
                "--nolockcheck",
                "--nofirststartwizard",
            ],
            ToolId::Inkscape
            | ToolId::Calibre
            | ToolId::FontForge
            | ToolId::PyFtSubset
            | ToolId::LibreDwg
            | ToolId::UsdRecord
            | ToolId::UsdTree
            | ToolId::UsdCat => &[],
        };
        let profile = (self.tool == ToolId::LibreOffice)
            .then(|| url::Url::from_directory_path(scratch.join("profile")).ok())
            .flatten()
            .map(|url| format!("-env:UserInstallation={url}").into());
        profile
            .into_iter()
            .chain(fixed.iter().map(OsString::from))
            .collect()
    }

    /// The program and full argument list, with `scratch` as private folder.
    fn invocation(&self, scratch: &Path) -> (PathBuf, Vec<OsString>) {
        let mut args = Vec::new();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut program = self.path.clone();
        #[cfg(target_os = "macos")]
        if Path::new(SANDBOX).is_file() {
            args.extend(["-p", NO_NETWORK].map(OsString::from));
            args.push(self.path.clone().into());
            program = SANDBOX.into();
        }
        if self.hardened || self.tool == ToolId::LibreOffice {
            args.extend(self.safety_args(scratch));
        }
        args.extend(self.args.iter().cloned());
        (program, args)
    }

    /// Whether macOS can enforce the network ban here.
    pub fn isolated() -> bool {
        #[cfg(target_os = "macos")]
        return Path::new(SANDBOX).is_file();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Run to completion on the calling thread. Exceeding a limit or
    /// `cancelled` returning true kills the engine and all its children.
    pub fn run(
        self,
        limits: &ToolLimits,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ToolOutput, ToolError> {
        if cancelled() {
            return Err(ToolError::Cancelled);
        }
        let scratch = JobStage::new_in(&std::env::temp_dir())?;
        let home = scratch.path();
        if self.tool == ToolId::LibreOffice {
            let user = home.join("profile/user");
            fs::create_dir_all(&user)?;
            fs::write(user.join("registrymodifications.xcu"), OFFICE_SETTINGS)?;
        }
        // Files rather than pipes: an engine that floods one stream can
        // neither block nor grow memory.
        let stdout = scratch.file("stdout");
        let stderr = scratch.file("stderr");
        let (program, args) = self.invocation(home);
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(home)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LANG", "en_US.UTF-8")
            .env("HOME", home)
            .env("TMPDIR", home)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = Group(command.spawn()?);
        let started = Instant::now();
        let over_cap = || {
            size(&stdout) > limits.max_output_bytes
                || size(&stderr) > MAX_STDERR_BYTES
                || self.output.as_deref().map_or(0, size) > limits.max_output_bytes
        };
        let mut wait = Duration::from_millis(1);
        let status = loop {
            // Dropping the group on any early return kills it.
            if cancelled() {
                return Err(ToolError::Cancelled);
            }
            if over_cap() {
                return Err(ToolError::OutputTooLarge(
                    self.tool,
                    limits.max_output_bytes,
                ));
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            if started.elapsed() > limits.timeout {
                return Err(ToolError::TimedOut(self.tool, limits.timeout));
            }
            std::thread::sleep(wait);
            wait = (wait * 2).min(POLL);
        };
        drop(child);
        if over_cap() {
            return Err(ToolError::OutputTooLarge(
                self.tool,
                limits.max_output_bytes,
            ));
        }
        let stderr = tail(&stderr)?;
        if !status.success() {
            let line = stderr.lines().rev().find(|line| !line.trim().is_empty());
            let line = line.unwrap_or_default().trim().to_owned();
            return Err(ToolError::Failed(self.tool, line));
        }
        Ok(ToolOutput {
            stdout: fs::read(&stdout)?,
            stderr,
        })
    }
}

/// A child leading its own process group. Dropping it kills whatever is left
/// of the group: engines start helpers that outlive a killed parent.
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(self.0.id()) {
            // SAFETY: plain system call; the group is the one this child
            // was started in, and a vanished group just returns an error.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Bytes in a file, or in everything under a folder. Zero when absent.
fn size(path: &Path) -> u64 {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| size(&entry.path()))
            .sum(),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    }
}

fn tail(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(io::SeekFrom::Start(
        length.saturating_sub(STDERR_TAIL_BYTES),
    ))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENEROUS: ToolLimits = ToolLimits {
        timeout: Duration::from_secs(30),
        max_output_bytes: 1024 * 1024,
    };

    fn arguments(command: &ToolCommand) -> Vec<String> {
        command
            .invocation(Path::new("/private/scratch dir"))
            .1
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn command(tool: ToolId) -> ToolCommand {
        ToolCommand::new(tool, Path::new("/opt/homebrew/bin/engine"))
    }

    /// A stand-in engine: the system shell, run as an ordinary program with a
    /// script the test wrote.
    fn script(text: &str) -> ToolCommand {
        ToolCommand::information(ToolId::Pandoc, Path::new("/bin/sh")).args(["-c", text])
    }

    #[test]
    fn each_engine_gets_its_safety_flags_before_the_callers() {
        let has = |tool, expected: &[&str]| {
            let args = arguments(&command(tool).arg("caller"));
            let caller = args.iter().position(|arg| arg == "caller").unwrap();
            let start = caller - expected.len();
            assert_eq!(args[start..caller], *expected, "{tool:?}");
        };
        has(ToolId::Ffmpeg, &["-nostdin", "-v", "error"]);
        has(ToolId::Ffprobe, &["-v", "error"]);
        has(
            ToolId::Ghostscript,
            &["-dSAFER", "-dBATCH", "-dNOPAUSE", "-q"],
        );
        has(ToolId::Pandoc, &["--sandbox"]);
        has(ToolId::ExifTool, &["-config", ""]);
        let office = arguments(&command(ToolId::LibreOffice));
        assert!(office.contains(&"--headless".to_owned()));
        assert!(
            office.contains(
                &"-env:UserInstallation=file:///private/scratch%20dir/profile/".to_owned()
            )
        );
    }

    #[test]
    fn every_ffmpeg_input_is_limited_to_local_files() {
        for tool in [ToolId::Ffmpeg, ToolId::Ffprobe] {
            let args = arguments(&command(tool).args(["-i", "/a.mov", "-i", "/b.mov"]));
            let inputs: Vec<_> = (0..args.len()).filter(|i| args[*i] == "-i").collect();
            assert_eq!(inputs.len(), 2);
            for input in inputs {
                assert_eq!(args[input - 2..input], ["-protocol_whitelist", "file"]);
            }
        }
    }

    #[test]
    fn arguments_reach_the_engine_literally_with_a_clean_environment() {
        let output = ToolCommand::information(ToolId::Pandoc, Path::new("/bin/echo"))
            .args(["$HOME; rm -rf /", "`id`", "*"])
            .run(&GENEROUS, &|| false)
            .unwrap();
        assert_eq!(output.stdout, b"$HOME; rm -rf / `id` *\n");

        let output = script("env; echo oops >&2")
            .run(&GENEROUS, &|| false)
            .unwrap();
        let env = String::from_utf8(output.stdout).unwrap();
        assert!(env.contains("PATH=/usr/bin:/bin:/usr/sbin:/sbin"), "{env}");
        assert!(!env.contains("CARGO"), "{env}");
        let home = env.lines().find_map(|l| l.strip_prefix("HOME=")).unwrap();
        assert_ne!(Some(Path::new(home)), std::env::home_dir().as_deref());
        assert!(!Path::new(home).exists(), "the private folder is removed");
        assert_eq!(output.stderr, "oops\n");
    }

    #[test]
    fn failures_carry_the_last_diagnostic_line() {
        let error = script("echo first >&2; echo 'bad input' >&2; echo >&2; exit 3")
            .run(&GENEROUS, &|| false)
            .unwrap_err();
        assert_eq!(error.to_string(), "Pandoc: bad input");
        let error = script("exit 1").run(&GENEROUS, &|| false).unwrap_err();
        assert_eq!(error.to_string(), "Pandoc could not process this file");
    }

    #[test]
    fn timeouts_and_byte_caps_stop_the_engine() {
        let started = Instant::now();
        let limits = ToolLimits {
            timeout: Duration::from_millis(100),
            ..GENEROUS
        };
        let error = script("sleep 30").run(&limits, &|| false).unwrap_err();
        assert!(matches!(error, ToolError::TimedOut(..)), "{error}");

        let limits = ToolLimits {
            max_output_bytes: 10_000,
            ..GENEROUS
        };
        let error = script("yes").run(&limits, &|| false).unwrap_err();
        assert!(matches!(error, ToolError::OutputTooLarge(..)), "{error}");

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pages");
        fs::create_dir(&folder).unwrap();
        let error = script("yes > \"$0/page\"")
            .arg(&folder)
            .output(&folder)
            .run(&limits, &|| false)
            .unwrap_err();
        assert!(matches!(error, ToolError::OutputTooLarge(..)), "{error}");
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_kills_the_engine_and_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let ready = || fs::read_to_string(&pid_file).is_ok_and(|text| text.ends_with('\n'));
        let started = Instant::now();
        // The helper outlives its parent unless the whole group is killed.
        let error = script("sleep 30 & echo $! > \"$0\"; wait")
            .arg(&pid_file)
            .run(&GENEROUS, &ready)
            .unwrap_err();
        assert!(matches!(error, ToolError::Cancelled), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid: libc::pid_t = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The orphan is reaped by the system shortly after it dies.
        let gone = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            // SAFETY: signal 0 only checks whether the process exists.
            unsafe { libc::kill(pid, 0) != 0 }
        });
        assert!(gone, "helper {pid} survived cancellation");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn engines_cannot_reach_the_network() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port().to_string();
        // Control: the same request connects without the sandbox.
        let connect = ["-z", "-G", "2", "127.0.0.1", &port];
        let plain = Command::new("/usr/bin/nc").args(connect).output().unwrap();
        assert!(plain.status.success(), "control connection failed");
        let boxed = ToolCommand::information(ToolId::Pandoc, Path::new("/usr/bin/nc"))
            .args(connect)
            .run(&GENEROUS, &|| false);
        assert!(matches!(boxed, Err(ToolError::Failed(..))), "{boxed:?}");
    }
}
