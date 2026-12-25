//! Optional local command-line engines (#619): discovery and hardened runs.
//!
//! Engines are looked up in fixed system folders only, never through a shell
//! or `$PATH`. [`ToolRegistry`] caches what [`ToolProbe`] finds and is the
//! one place to ask "can this Mac do X"; [`ToolCommand`] is the one way to
//! run an engine. Nothing here downloads, installs or uses the network.

mod run;

pub use run::{ToolCommand, ToolError, ToolLimits, ToolOutput};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The only folders engines are looked up in, in order.
pub const ROOTS: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ToolId {
    Ffmpeg,
    Ffprobe,
    Ghostscript,
    LibreOffice,
    Pandoc,
    ExifTool,
    Inkscape,
    Calibre,
    FontForge,
    PyFtSubset,
    LibreDwg,
    /// OpenUSD's Storm renderer, part of macOS. Like [`Self::UsdTree`] and
    /// [`Self::UsdCat`] it is not in [`Self::ALL`]: there is nothing to
    /// install.
    UsdRecord,
    /// Lists the prims of a USD or MaterialX file.
    UsdTree,
    UsdCat,
}

impl ToolId {
    pub const ALL: [Self; 11] = [
        Self::Ffmpeg,
        Self::Ffprobe,
        Self::Ghostscript,
        Self::LibreOffice,
        Self::Pandoc,
        Self::ExifTool,
        Self::Inkscape,
        Self::Calibre,
        Self::FontForge,
        Self::PyFtSubset,
        Self::LibreDwg,
    ];

    /// The name to show, such as in "Install Ghostscript to…".
    pub fn name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "FFmpeg",
            Self::Ffprobe => "FFprobe",
            Self::Ghostscript => "Ghostscript",
            Self::LibreOffice => "LibreOffice",
            Self::Pandoc => "Pandoc",
            Self::ExifTool => "ExifTool",
            Self::Inkscape => "Inkscape",
            Self::Calibre => "Calibre",
            Self::FontForge => "FontForge",
            Self::PyFtSubset => "fontTools",
            Self::LibreDwg => "LibreDWG",
            Self::UsdRecord => "OpenUSD Storm",
            Self::UsdTree | Self::UsdCat => "OpenUSD",
        }
    }

    pub fn binary(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
            Self::Ghostscript => "gs",
            Self::LibreOffice => "soffice",
            Self::Pandoc => "pandoc",
            Self::ExifTool => "exiftool",
            Self::Inkscape => "inkscape",
            Self::Calibre => "ebook-convert",
            Self::FontForge => "fontforge",
            Self::PyFtSubset => "pyftsubset",
            Self::LibreDwg => "dwg2dxf",
            Self::UsdRecord => "usdrecord",
            Self::UsdTree => "usdtree",
            Self::UsdCat => "usdcat",
        }
    }

    /// The format groups this engine unlocks.
    pub fn unlocks(self) -> &'static str {
        match self {
            Self::Ffmpeg => "Video and audio conversion",
            Self::Ffprobe => "Video and audio stream details",
            Self::Ghostscript => "PDF compression, PDF/A, PostScript",
            Self::LibreOffice => "Office documents, spreadsheets, presentations",
            Self::Pandoc => "Markup and document formats",
            Self::ExifTool => "Extended metadata",
            Self::Inkscape => "SVG, EPS and other vector formats",
            Self::Calibre => "Ebooks",
            Self::FontForge => "Font conversion",
            Self::PyFtSubset => "Font subsetting, WOFF2",
            Self::LibreDwg => "DWG drawings",
            Self::UsdRecord | Self::UsdTree | Self::UsdCat => "3D scenes",
        }
    }

    /// Arguments that print the version. `pyftsubset` has no such option.
    fn version_args(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Ffmpeg | Self::Ffprobe | Self::FontForge => Some(&["-version"]),
            Self::ExifTool => Some(&["-ver"]),
            Self::Ghostscript
            | Self::LibreOffice
            | Self::Pandoc
            | Self::Inkscape
            | Self::Calibre
            | Self::LibreDwg => Some(&["--version"]),
            Self::PyFtSubset | Self::UsdRecord | Self::UsdTree | Self::UsdCat => None,
        }
    }
}

/// Audio encoder names a local FFmpeg offers (#370).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Encoders(BTreeSet<String>);

impl Encoders {
    pub fn from_names(names: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        Self(names.into_iter().map(|n| n.as_ref().to_owned()).collect())
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains(name)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// An engine that ran successfully, and what this build of it can do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tool {
    pub path: PathBuf,
    /// `None` when the engine does not report one.
    pub version: Option<String>,
    /// FFmpeg only.
    pub video_encoders: Encoders,
    /// FFmpeg only.
    pub audio_encoders: Encoders,
    /// Ghostscript only: output device names.
    pub devices: BTreeSet<String>,
}

impl Tool {
    /// Whether Ghostscript can write PDF, which its PDF/A mode builds on.
    pub fn writes_pdfa(&self) -> bool {
        self.devices.contains("pdfwrite")
    }

    /// Notable capabilities, for display.
    pub fn highlights(&self) -> Vec<&'static str> {
        let video = |names: &[&str]| names.iter().any(|name| self.video_encoders.has(name));
        let audio = |names: &[&str]| names.iter().any(|name| self.audio_encoders.has(name));
        [
            ("H.264", video(&["libx264"])),
            ("HEVC", video(&["libx265"])),
            ("AV1", video(&["libsvtav1", "libaom-av1", "librav1e"])),
            ("VP9", video(&["libvpx-vp9"])),
            (
                "VideoToolbox",
                video(&["h264_videotoolbox", "hevc_videotoolbox"]),
            ),
            ("MP3", audio(&["libmp3lame"])),
            ("Opus", audio(&["libopus"])),
            ("PDF/A", self.writes_pdfa()),
        ]
        .into_iter()
        .filter_map(|(label, available)| available.then_some(label))
        .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Detection {
    #[default]
    Missing,
    /// A file with the right name exists but did not run, such as a Homebrew
    /// wrapper left behind after its app was deleted.
    Broken(PathBuf),
    Ready(Tool),
}

/// How engines are found and questioned. Replace it to test without any
/// installed.
pub trait ToolProbe: Send + Sync {
    fn locate(&self, binary: &str) -> Option<PathBuf>;
    /// The text `path` prints for a fixed information request, or `None`
    /// when it did not run successfully.
    fn query(&self, tool: ToolId, path: &Path, args: &[&str]) -> Option<String>;
}

/// Looks in [`ROOTS`] and runs what it finds through [`ToolCommand`].
pub struct SystemProbe;

impl ToolProbe for SystemProbe {
    fn locate(&self, binary: &str) -> Option<PathBuf> {
        ROOTS
            .iter()
            .map(|root| Path::new(root).join(binary))
            .find(|path| path.is_file())
    }

    fn query(&self, tool: ToolId, path: &Path, args: &[&str]) -> Option<String> {
        let limits = ToolLimits {
            timeout: Duration::from_secs(20),
            max_output_bytes: 1024 * 1024,
        };
        let output = ToolCommand::information(tool, path)
            .args(args)
            .run(&limits, &|| false)
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn detect(probe: &dyn ToolProbe, id: ToolId) -> Detection {
    let Some(path) = probe.locate(id.binary()) else {
        return Detection::Missing;
    };
    let mut tool = Tool {
        path,
        ..Tool::default()
    };
    if let Some(args) = id.version_args() {
        let Some(text) = probe.query(id, &tool.path, args) else {
            return Detection::Broken(tool.path);
        };
        tool.version = parse_version(&text);
    }
    match id {
        ToolId::Ffmpeg => {
            let text = probe.query(id, &tool.path, &["-hide_banner", "-encoders"]);
            let text = text.unwrap_or_default();
            tool.video_encoders = parse_encoders(&text, 'V');
            tool.audio_encoders = parse_encoders(&text, 'A');
        }
        ToolId::Ghostscript => {
            let text = probe.query(id, &tool.path, &["-h"]).unwrap_or_default();
            tool.devices = parse_devices(&text);
        }
        _ => {}
    }
    Detection::Ready(tool)
}

/// The first word that looks like a version. Covers `ffmpeg version 7.1`,
/// `LibreOffice 24.8.3.2 …`, `ebook-convert (calibre 7.21.0)`, a bare
/// `10.04.0`, and FFmpeg's `N-…` and `n…` development builds.
fn parse_version(text: &str) -> Option<String> {
    let words = || text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ','));
    let after_version = words()
        .skip_while(|word| !word.eq_ignore_ascii_case("version"))
        .nth(1)
        .filter(|word| word.contains(|c: char| c.is_ascii_digit()));
    after_version
        .or_else(|| words().find(|word| word.starts_with(|c: char| c.is_ascii_digit())))
        .map(|word| word.trim_end_matches(['.', ':']).to_owned())
}

/// Encoder rows look like ` A....D flac  FLAC (Free Lossless Audio Codec)`:
/// the flags field starts with the stream kind. Legend rows name `=`.
fn parse_encoders(text: &str, kind: char) -> Encoders {
    Encoders(
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let flags = fields.next()?;
                let name = fields.next()?;
                (flags.starts_with(kind) && name != "=").then(|| name.to_owned())
            })
            .collect(),
    )
}

/// Ghostscript's `-h` lists devices on indented lines under a heading.
fn parse_devices(text: &str) -> BTreeSet<String> {
    text.lines()
        .skip_while(|line| !line.starts_with("Available devices:"))
        .skip(1)
        .take_while(|line| line.starts_with(char::is_whitespace))
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect()
}

/// What every engine can do, at one moment. Build one with
/// [`ToolCapabilities::with`] to test routing without any installed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCapabilities(BTreeMap<ToolId, Detection>);

impl ToolCapabilities {
    pub fn with(tools: impl IntoIterator<Item = (ToolId, Tool)>) -> Self {
        Self(
            tools
                .into_iter()
                .map(|(id, tool)| (id, Detection::Ready(tool)))
                .collect(),
        )
    }

    pub fn discover(probe: &dyn ToolProbe) -> Self {
        // Office suites can take seconds to answer, so ask all at once.
        std::thread::scope(|scope| {
            let workers = ToolId::ALL.map(|id| (id, scope.spawn(move || detect(probe, id))));
            Self(
                workers
                    .into_iter()
                    .map(|(id, worker)| (id, worker.join().unwrap_or_default()))
                    .collect(),
            )
        })
    }

    pub fn detection(&self, id: ToolId) -> &Detection {
        self.0.get(&id).unwrap_or(&Detection::Missing)
    }

    /// The engine, when it is usable.
    pub fn tool(&self, id: ToolId) -> Option<&Tool> {
        match self.detection(id) {
            Detection::Ready(tool) => Some(tool),
            _ => None,
        }
    }

    pub fn has(&self, id: ToolId) -> bool {
        self.tool(id).is_some()
    }
}

/// Caches detection per engine, so asking about FFmpeg never waits for
/// LibreOffice. Detection runs processes: call it off the main thread.
pub struct ToolRegistry {
    probe: Box<dyn ToolProbe>,
    found: Mutex<BTreeMap<ToolId, Detection>>,
}

impl ToolRegistry {
    pub fn new(probe: impl ToolProbe + 'static) -> Self {
        Self {
            probe: Box::new(probe),
            found: Mutex::default(),
        }
    }

    pub fn detect(&self, id: ToolId) -> Detection {
        if let Some(found) = self.lock().get(&id) {
            return found.clone();
        }
        let detection = detect(self.probe.as_ref(), id);
        self.lock().entry(id).or_insert(detection).clone()
    }

    /// The engine, when it is usable.
    pub fn tool(&self, id: ToolId) -> Option<Tool> {
        match self.detect(id) {
            Detection::Ready(tool) => Some(tool),
            _ => None,
        }
    }

    /// Forget everything and detect every engine again. Callers keep the
    /// previous answers until this finishes.
    pub fn rescan(&self) -> ToolCapabilities {
        let capabilities = ToolCapabilities::discover(self.probe.as_ref());
        *self.lock() = capabilities.0.clone();
        capabilities
    }

    /// A hardened command for `id`. Only checks that the file exists, so it
    /// is cheap and sees an engine installed since the last scan.
    pub fn command(&self, id: ToolId) -> Result<ToolCommand, ToolError> {
        self.probe
            .locate(id.binary())
            .map(|path| ToolCommand::new(id, &path))
            .ok_or(ToolError::Unavailable(id))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<ToolId, Detection>> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The process-wide registry over the real system.
pub fn registry() -> &'static ToolRegistry {
    static REGISTRY: OnceLock<ToolRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| ToolRegistry::new(SystemProbe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers `(binary, first argument)` with text; other queries fail.
    #[derive(Default)]
    struct FakeProbe {
        installed: Vec<&'static str>,
        answers: Vec<(&'static str, &'static str, &'static str)>,
        queries: Arc<AtomicUsize>,
    }

    impl ToolProbe for FakeProbe {
        fn locate(&self, binary: &str) -> Option<PathBuf> {
            self.installed
                .contains(&binary)
                .then(|| Path::new("/opt/homebrew/bin").join(binary))
        }

        fn query(&self, tool: ToolId, _: &Path, args: &[&str]) -> Option<String> {
            self.queries.fetch_add(1, Ordering::Relaxed);
            self.answers
                .iter()
                .find(|(binary, arg, _)| *binary == tool.binary() && args.contains(arg))
                .map(|(_, _, text)| (*text).to_owned())
        }
    }

    const ENCODERS: &str = "\
Encoders:
 V..... = Video
 A..... = Audio
 S..... = Subtitle
 ------
 V....D libx264              libx264 H.264 / AVC (codec h264)
 V....D hevc_videotoolbox    VideoToolbox H.265 Encoder (codec hevc)
 V.S... png                  PNG (Portable Network Graphics) image
 A....D aac                  AAC (Advanced Audio Coding)
 A....D aac_at               aac (AudioToolbox) (codec aac)
 A..X.D vorbis               Vorbis
 S..... ass                  ASS (Advanced SSA) subtitle
";

    const GS_HELP: &str = "\
GPL Ghostscript 10.04.0 (2024-09-18)
Usage: gs [switches] [file1.ps file2.ps ...]
Available devices:
   bbox bit eps2write jpeg
   pdfwrite png16m
Search path:
   /opt/homebrew/share/ghostscript
";

    #[test]
    fn encoders_split_by_stream_kind_and_ignore_the_legend() {
        let audio = parse_encoders(ENCODERS, 'A');
        assert_eq!(audio, Encoders::from_names(["aac", "aac_at", "vorbis"]));
        let video = parse_encoders(ENCODERS, 'V');
        assert_eq!(
            video,
            Encoders::from_names(["hevc_videotoolbox", "libx264", "png"])
        );
    }

    #[test]
    fn versions_parse_from_every_engine_banner() {
        for (text, version) in [
            ("ffmpeg version 9.1 Copyright (c) 2000-2026", "9.1"),
            (
                "ffmpeg version n7.1-3-gabc Copyright (c) 2000",
                "n7.1-3-gabc",
            ),
            ("ffmpeg version N-117-gabc1 Copyright", "N-117-gabc1"),
            ("10.04.0\n", "10.04.0"),
            ("LibreOffice 24.8.3.2 48a6bac9e7e2(Build:2)", "24.8.3.2"),
            ("pandoc 3.12.1\nFeatures: +server +lua", "3.12.1"),
            ("12.76\n", "12.76"),
            ("Inkscape 1.3.2 (091e20e, 2023-11-25)", "1.3.2"),
            ("ebook-convert (calibre 7.21.0)\nCreated by: K", "7.21.0"),
        ] {
            assert_eq!(parse_version(text).as_deref(), Some(version), "{text}");
        }
        assert_eq!(parse_version("no numbers here"), None);
    }

    #[test]
    fn discovery_reports_ready_broken_and_missing_engines() {
        let probe = FakeProbe {
            installed: vec!["ffmpeg", "gs", "soffice", "pyftsubset"],
            answers: vec![
                ("ffmpeg", "-version", "ffmpeg version 9.1 Copyright"),
                ("ffmpeg", "-encoders", ENCODERS),
                ("gs", "--version", "10.04.0"),
                ("gs", "-h", GS_HELP),
            ],
            ..FakeProbe::default()
        };
        let found = ToolCapabilities::discover(&probe);

        let ffmpeg = found.tool(ToolId::Ffmpeg).unwrap();
        assert_eq!(ffmpeg.path, Path::new("/opt/homebrew/bin/ffmpeg"));
        assert_eq!(ffmpeg.version.as_deref(), Some("9.1"));
        assert_eq!(ffmpeg.highlights(), ["H.264", "VideoToolbox"]);
        let gs = found.tool(ToolId::Ghostscript).unwrap();
        assert_eq!(gs.highlights(), ["PDF/A"]);
        assert_eq!(gs.devices.len(), 6);
        // Installed but unable to answer: not offered as a capability.
        assert_eq!(
            found.detection(ToolId::LibreOffice),
            &Detection::Broken("/opt/homebrew/bin/soffice".into())
        );
        assert!(!found.has(ToolId::LibreOffice));
        // No version option, so being there is all there is to know.
        assert_eq!(found.tool(ToolId::PyFtSubset).unwrap().version, None);
        assert_eq!(found.detection(ToolId::Pandoc), &Detection::Missing);
    }

    #[test]
    fn injected_capabilities_answer_without_any_engine() {
        let found = ToolCapabilities::with([(ToolId::Pandoc, Tool::default())]);
        assert!(found.has(ToolId::Pandoc));
        assert!(!found.has(ToolId::Ffmpeg));
        assert!(!ToolCapabilities::default().has(ToolId::Pandoc));
    }

    #[test]
    fn the_registry_asks_once_per_engine_until_rescanned() {
        struct Growing(Arc<AtomicUsize>);
        impl ToolProbe for Growing {
            fn locate(&self, binary: &str) -> Option<PathBuf> {
                let calls = self.0.fetch_add(1, Ordering::Relaxed);
                (binary == "pyftsubset" && calls > 0).then(|| "/usr/local/bin/x".into())
            }
            fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
                None
            }
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::new(Growing(calls.clone()));
        assert_eq!(registry.detect(ToolId::PyFtSubset), Detection::Missing);
        assert_eq!(registry.detect(ToolId::PyFtSubset), Detection::Missing);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        assert!(registry.rescan().has(ToolId::PyFtSubset));
        let after_rescan = calls.load(Ordering::Relaxed);
        assert!(registry.tool(ToolId::PyFtSubset).is_some());
        assert_eq!(calls.load(Ordering::Relaxed), after_rescan);
    }

    #[test]
    fn a_missing_engine_is_named_in_the_error() {
        let registry = ToolRegistry::new(FakeProbe::default());
        let error = registry.command(ToolId::Ghostscript).err().unwrap();
        assert_eq!(error.to_string(), "Ghostscript is not installed");
    }

    #[test]
    #[ignore = "reports the engines installed on this Mac"]
    fn scan_this_mac() {
        let found = registry().rescan();
        for id in ToolId::ALL {
            let highlights = found.tool(id).map(Tool::highlights);
            let version = found.tool(id).and_then(|tool| tool.version.clone());
            let state = match found.detection(id) {
                Detection::Missing => "missing",
                Detection::Broken(_) => "broken",
                Detection::Ready(_) => "ready",
            };
            println!("{}: {state} {version:?} {highlights:?}", id.name());
        }
    }
}
