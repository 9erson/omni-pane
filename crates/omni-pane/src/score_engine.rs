//! Safe wrapper over the bundled Verovio engraving library (#666).
//!
//! [`engrave`] lays out a MusicXML string and hands back an [`Engraving`],
//! which renders any page to SVG for [`crate::svg_raster`]. Both block, for
//! seconds on a long score: call them off the main thread.
//!
//! Verovio can crash or hang on damaged scores, so it never runs in the app's
//! own process. Each engraving has a worker: this executable started with
//! [`WORKER_ARG`], which `main` hands to [`run_worker`]. The two exchange one
//! JSON message per line over the worker's standard input and output, and a
//! worker that dies is an error for that score alone. Nothing here touches
//! the network.

use omni_core::engraving_assets;
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Shown when the library is absent or does not load.
pub(crate) const ENGINE_MISSING: &str = if cfg!(target_os = "macos") {
    "The score engraving engine is not available"
} else {
    "Score engraving is not available on this platform yet. The file itself may be fine."
};
const ENGINE_FAILED: &str = "The engraving engine failed on this score";
const ENGINE_TIMEOUT: &str = "Engraving this score took too long";
/// The SMuFL music font every score is engraved with.
const MUSIC_FONT: &str = "Bravura";
const WORKER_ARG: &str = "--score-engine";
/// Precedes the first reply, past anything else on the worker's output.
const READY: &str = "omni-pane score engine";
/// Longest a worker may spend on one request.
const REQUEST_SECONDS: u32 = 120;
const EXIT_TIMEOUT: c_int = 102;
const EXIT_CRASH: c_int = 101;

/// How a score is laid out on paper. Pages come out at 96 SVG units per inch,
/// as every other SVG in the app.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EngraveOptions {
    /// Page width and height in millimetres.
    pub(crate) page_mm: (f64, f64),
    /// Height of a five-line staff in millimetres.
    pub(crate) staff_mm: f64,
    /// Break systems and pages where the file says to. A file without breaks
    /// is laid out automatically either way.
    pub(crate) encoded_breaks: bool,
}

impl Default for EngraveOptions {
    fn default() -> Self {
        Self {
            page_mm: (210., 297.),
            staff_mm: 7.,
            encoded_breaks: true,
        }
    }
}

const UNITS_PER_MM: f64 = 96. / 25.4;
/// Staff height at Verovio's 100% scale, in SVG units.
const FULL_STAFF: f64 = 72.;

impl EngraveOptions {
    /// Verovio's break mode for this source. Its "encoded" mode starts a page
    /// only where the file does, so a file with system breaks alone would run
    /// off the first page; "line" keeps those and fills pages.
    fn breaks(&self, musicxml: &str) -> &'static str {
        // A break on the first measure does not divide anything.
        let later = musicxml
            .split_once("</measure>")
            .map_or("", |(_, rest)| rest);
        let has = |name: &str| {
            later.contains(&format!("{name}=\"yes\"")) || later.contains(&format!("{name}='yes'"))
        };
        match () {
            _ if !self.encoded_breaks => "auto",
            _ if has("new-page") => "encoded",
            _ if has("new-system") => "line",
            _ => "auto",
        }
    }

    fn json(&self, musicxml: &str) -> String {
        let scale = (self.staff_mm * UNITS_PER_MM / FULL_STAFF * 100.)
            .round()
            .clamp(5., 400.);
        // Verovio sizes the page before scaling; dividing keeps the paper.
        let side = |mm: f64| {
            (mm * UNITS_PER_MM * 100. / scale)
                .round()
                .clamp(100., 60_000.)
        };
        serde_json::json!({
            "inputFrom": "xml",
            "font": MUSIC_FONT,
            "pageWidth": side(self.page_mm.0) as u32,
            "pageHeight": side(self.page_mm.1) as u32,
            "scale": scale as u32,
            "breaks": self.breaks(musicxml),
            // The file's page breaks may ask for more than a page holds.
            "shrinkToFit": true,
            // Only the file's own page footer, not Verovio's credit line, and
            // no font copy in each SVG: Bravura is in the font database.
            "footer": "encoded",
            "smuflTextFont": "none",
            // Stable ids, so the same source names the same notes.
            "xmlIdSeed": 1,
        })
        .to_string()
    }
}

#[derive(Serialize, Deserialize)]
enum Request {
    /// The first request, and only the first.
    Load { options: String, source: String },
    /// A zero-based page.
    Page(usize),
    /// What sounds when.
    Performance,
    /// The whole score as a Standard MIDI File.
    Midi,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Loaded {
        pages: usize,
        log: String,
    },
    Svg(String),
    Performance {
        timemap: String,
        midi: String,
    },
    /// Base64, as the engine gives it.
    Midi(String),
    Failed(String),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends an engraving nobody waits for any more: a draft that was typed over
/// may take the engine seconds, or hang it. Dropping this stops the worker
/// unless [`StopOnDrop::keep`] came first.
#[derive(Default)]
pub(crate) struct StopOnDrop(Stop);

/// The engraver's side of a [`StopOnDrop`].
#[derive(Clone, Default)]
pub(crate) struct Stop(Arc<Mutex<StopState>>);

#[derive(Default)]
struct StopState {
    stopped: bool,
    child: Option<Arc<Mutex<Child>>>,
}

impl StopOnDrop {
    pub(crate) fn token(&self) -> Stop {
        self.0.clone()
    }

    /// The engraving is wanted: its worker now lives as long as it does.
    pub(crate) fn keep(self) {
        lock(&self.0.0).child = None;
    }
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let mut state = lock(&self.0.0);
        state.stopped = true;
        if let Some(child) = state.child.take() {
            // The engraver reads the end of the output and reaps the worker.
            let _ = lock(&child).kill();
        }
    }
}

/// A laid-out score. Drop it to stop its worker.
pub(crate) struct Engraving {
    worker: Mutex<Worker>,
    pages: usize,
    warnings: Vec<String>,
}

/// Lay out `musicxml`, which must be a well-formed `score-partwise` document:
/// see `omni_core::score::read`.
pub(crate) fn engrave(musicxml: &str, options: &EngraveOptions) -> Result<Engraving, String> {
    engrave_until(&Stop::default(), musicxml, options)
}

fn engrave_until(
    stop: &Stop,
    musicxml: &str,
    options: &EngraveOptions,
) -> Result<Engraving, String> {
    // Verovio makes a blank page out of nothing.
    if !musicxml.contains("<measure") {
        return Err("There is no music in this score".into());
    }
    let mut worker = Worker::start(stop)?;
    let request = Request::Load {
        options: options.json(musicxml),
        source: musicxml.to_owned(),
    };
    match worker.ask(&request)? {
        Reply::Loaded { pages, log } => Ok(Engraving {
            worker: Mutex::new(worker),
            pages,
            warnings: lines(&log),
        }),
        Reply::Failed(error) => Err(error),
        Reply::Svg(_) | Reply::Performance { .. } | Reply::Midi(_) => Err(ENGINE_FAILED.into()),
    }
}

fn lines(log: &str) -> Vec<String> {
    log.lines()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

impl Engraving {
    pub(crate) fn page_count(&self) -> usize {
        self.pages
    }

    /// What the engine reported while reading the score, one per line.
    pub(crate) fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The zero-based `page` as an SVG document. After an engine failure
    /// every further page fails too; engrave again to retry.
    pub(crate) fn page_svg(&self, page: usize) -> Result<String, String> {
        if page >= self.pages {
            return Err(format!("The score has no page {}", page + 1));
        }
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        match worker.ask(&Request::Page(page))? {
            Reply::Svg(svg) => Ok(without_tooltips(svg)),
            Reply::Failed(error) => Err(error),
            Reply::Loaded { .. } | Reply::Performance { .. } | Reply::Midi(_) => {
                Err(ENGINE_FAILED.into())
            }
        }
    }

    /// The time map and the MIDI report, both JSON, that
    /// `omni_core::score::Performance` joins.
    pub(crate) fn performance(&self) -> Result<(String, String), String> {
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        match worker.ask(&Request::Performance)? {
            Reply::Performance { timemap, midi } => Ok((timemap, midi)),
            Reply::Failed(error) => Err(error),
            Reply::Loaded { .. } | Reply::Svg(_) | Reply::Midi(_) => Err(ENGINE_FAILED.into()),
        }
    }

    /// The score as the bytes of a Standard MIDI File.
    pub(crate) fn midi(&self) -> Result<Vec<u8>, String> {
        use base64::Engine as _;
        let mut worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner);
        let midi = match worker.ask(&Request::Midi)? {
            Reply::Midi(text) => base64::engine::general_purpose::STANDARD
                .decode(text)
                .map_err(|_| ENGINE_FAILED)?,
            Reply::Failed(error) => return Err(error),
            Reply::Loaded { .. } | Reply::Svg(_) | Reply::Performance { .. } => {
                return Err(ENGINE_FAILED.into());
            }
        };
        Ok(midi)
    }
}

/// Times one [`Engraver`] starts over after its worker died.
const MAX_RESTARTS: usize = 4;

/// An engraved score that outlives its worker: when a page kills the worker,
/// the score is engraved again so the other pages keep coming. Everything
/// here blocks; share it across background tasks in an `Arc`.
pub(crate) struct Engraver {
    source: String,
    options: EngraveOptions,
    engraving: Mutex<(Engraving, usize)>,
    pages: usize,
    warnings: Vec<String>,
}

impl Engraver {
    /// As [`engrave`], failing early once `stop` says so.
    pub(crate) fn new(
        source: String,
        options: EngraveOptions,
        stop: &Stop,
    ) -> Result<Self, String> {
        let engraving = engrave_until(stop, &source, &options)?;
        Ok(Self {
            pages: engraving.page_count(),
            warnings: engraving.warnings().to_vec(),
            engraving: Mutex::new((engraving, 0)),
            source,
            options,
        })
    }

    pub(crate) fn page_count(&self) -> usize {
        self.pages
    }

    pub(crate) fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// As [`Engraving::midi`].
    pub(crate) fn midi(&self) -> Result<Vec<u8>, String> {
        self.ask(Engraving::midi)
    }

    /// As [`Engraving::page_svg`]. An error is about this page: ask for it
    /// again only when the user does.
    pub(crate) fn page_svg(&self, page: usize) -> Result<String, String> {
        self.ask(|engraving| engraving.page_svg(page))
    }

    /// As [`Engraving::performance`].
    pub(crate) fn performance(&self) -> Result<(String, String), String> {
        self.ask(Engraving::performance)
    }

    fn ask<T>(&self, request: impl Fn(&Engraving) -> Result<T, String>) -> Result<T, String> {
        let mut state = self
            .engraving
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (engraving, restarts) = &mut *state;
        let error = match request(engraving) {
            Err(error) if error == ENGINE_FAILED || error == ENGINE_TIMEOUT => error,
            done => return done,
        };
        if *restarts == MAX_RESTARTS {
            return Err(error);
        }
        *restarts += 1;
        *engraving = engrave(&self.source, &self.options)?;
        // It may have failed only because an earlier request did, but
        // nobody waits through a second timeout.
        if error == ENGINE_TIMEOUT {
            return Err(error);
        }
        request(engraving)
    }
}

/// `svg` without the `<title>` tooltips Verovio puts on labelled elements.
/// Inside text, usvg gives the text's position to the tooltip's characters
/// and draws the visible ones at the page corner.
fn without_tooltips(svg: String) -> String {
    const END: &str = "</title>";
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg.as_str();
    while let Some(start) = rest.find("<title") {
        let Some(end) = rest[start..].find(END) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + end + END.len()..];
    }
    out.push_str(rest);
    out
}

struct Worker {
    child: Arc<Mutex<Child>>,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn start(stop: &Stop) -> Result<Self, String> {
        if engraving_assets::installed().is_none() {
            return Err(ENGINE_MISSING.into());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut command = Command::new(exe);
        #[cfg(not(test))]
        command.arg(WORKER_ARG);
        // The test binary has no `main` of ours: one of its tests is the
        // worker.
        #[cfg(test)]
        command
            .args([
                "score_engine::tests::worker_process",
                "--exact",
                "--nocapture",
            ])
            .env(WORKER_ARG, "1");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let (input, output) = child.stdin.take().zip(child.stdout.take()).unwrap();
        let child = Arc::new(Mutex::new(child));
        let mut worker = Self {
            child: child.clone(),
            input,
            output: BufReader::new(output),
        };
        {
            let mut state = lock(&stop.0);
            if state.stopped {
                return Err(ENGINE_FAILED.into());
            }
            state.child = Some(child);
        }
        while worker.line()?.trim_end() != READY {}
        Ok(worker)
    }

    fn ask(&mut self, request: &Request) -> Result<Reply, String> {
        let mut message = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        message.push(b'\n');
        // A worker that is gone explains itself through its exit status.
        let _ = self.input.write_all(&message);
        let line = self.line()?;
        serde_json::from_str(&line).map_err(|_| ENGINE_FAILED.into())
    }

    fn line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        match self.output.read_line(&mut line) {
            Ok(read) if read > 0 => Ok(line),
            _ => {
                // The output only ends when the worker does.
                let mut child = lock(&self.child);
                let _ = child.kill();
                let timeout = child
                    .wait()
                    .is_ok_and(|status| status.code() == Some(EXIT_TIMEOUT));
                Err(if timeout {
                    ENGINE_TIMEOUT
                } else {
                    ENGINE_FAILED
                }
                .into())
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

// --- The worker process ---

/// Serves one score and returns true when this process was started as an
/// engraving worker. `main` calls it before anything else.
pub(crate) fn run_worker() -> bool {
    let is_worker = std::env::args_os().nth(1).is_some_and(|a| a == WORKER_ARG);
    if is_worker {
        serve();
    }
    is_worker
}

fn serve() {
    #[cfg(unix)]
    exit_quietly_on_crash();
    let mut output = std::io::stdout();
    if writeln!(output, "{READY}")
        .and_then(|_| output.flush())
        .is_err()
    {
        return;
    }
    let mut toolkit = None;
    // The input ends when the app drops the engraving or quits.
    for line in std::io::stdin().lock().lines() {
        let Ok(request) = line
            .map_err(drop)
            .and_then(|line| serde_json::from_str::<Request>(&line).map_err(drop))
        else {
            return;
        };
        // SAFETY: `alarm` only arms a timer.
        #[cfg(unix)]
        unsafe {
            libc::alarm(REQUEST_SECONDS)
        };
        let reply = answer(request, &mut toolkit).unwrap_or_else(Reply::Failed);
        #[cfg(unix)]
        unsafe {
            libc::alarm(0)
        };
        let Ok(mut message) = serde_json::to_vec(&reply) else {
            return;
        };
        message.push(b'\n');
        if output
            .write_all(&message)
            .and_then(|_| output.flush())
            .is_err()
        {
            return;
        }
    }
}

/// Turn the signals of a crash or timeout into exit codes, which macOS does
/// not report to the user as a crash of the app.
#[cfg(unix)]
fn exit_quietly_on_crash() {
    extern "C" fn quit(signal: c_int) {
        let code = if signal == libc::SIGALRM {
            EXIT_TIMEOUT
        } else {
            EXIT_CRASH
        };
        // SAFETY: `_exit` may be called from a signal handler.
        unsafe { libc::_exit(code) }
    }
    let signals = [
        libc::SIGSEGV,
        libc::SIGBUS,
        libc::SIGABRT,
        libc::SIGILL,
        libc::SIGFPE,
        libc::SIGTRAP,
        libc::SIGALRM,
    ];
    for signal in signals {
        // SAFETY: the action is fully set up, and the handler only exits. It
        // runs on Rust's alternate stack, so stack overflows reach it.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = quit as extern "C" fn(c_int) as usize;
            action.sa_flags = libc::SA_ONSTACK;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

fn answer(request: Request, toolkit: &mut Option<Toolkit>) -> Result<Reply, String> {
    match request {
        Request::Load { options, source } => {
            let loaded = toolkit.insert(Toolkit::new().map_err(|error| {
                omni_core::observability::error(
                    "omni_pane::score_engine",
                    "engine_load_error",
                    format!("Unable to load Verovio: {error}"),
                    None,
                );
                ENGINE_MISSING
            })?);
            let ok = loaded.load(&options, &source)?;
            let log = loaded.log();
            let pages = if ok { loaded.page_count() } else { 0 };
            if pages == 0 {
                return Err(match lines(&log).first() {
                    Some(reason) => format!("The score could not be engraved: {reason}"),
                    None => "The score could not be engraved".into(),
                });
            }
            Ok(Reply::Loaded { pages, log })
        }
        Request::Page(page) => {
            let toolkit = toolkit.as_ref().ok_or(ENGINE_FAILED)?;
            let svg = toolkit.page_svg(page);
            if svg.is_empty() {
                return Err(format!("Page {} could not be engraved", page + 1));
            }
            Ok(Reply::Svg(svg))
        }
        Request::Performance => {
            let toolkit = toolkit.as_ref().ok_or(ENGINE_FAILED)?;
            let (timemap, midi) = toolkit.performance();
            Ok(Reply::Performance { timemap, midi })
        }
        Request::Midi => {
            let toolkit = toolkit.as_ref().ok_or(ENGINE_FAILED)?;
            let midi = toolkit.midi();
            if midi.is_empty() {
                return Err("MIDI could not be made from this score".into());
            }
            Ok(Reply::Midi(midi))
        }
    }
}

type Handle = *mut c_void;

/// The functions used from Verovio's `tools/c_wrapper.h`, and one toolkit.
/// It lives as long as the worker, so nothing is ever torn down.
struct Toolkit {
    handle: Handle,
    set_options: unsafe extern "C" fn(Handle, *const c_char) -> bool,
    load_data: unsafe extern "C" fn(Handle, *const c_char) -> bool,
    get_log: unsafe extern "C" fn(Handle) -> *const c_char,
    get_page_count: unsafe extern "C" fn(Handle) -> c_int,
    render_to_svg: unsafe extern "C" fn(Handle, c_int, bool) -> *const c_char,
    render_to_timemap: unsafe extern "C" fn(Handle, *const c_char) -> *const c_char,
    render_to_midi_json: unsafe extern "C" fn(Handle) -> *const c_char,
    render_to_midi: unsafe extern "C" fn(Handle) -> *const c_char,
    /// Keeps the functions above mapped.
    _library: libloading::Library,
}

impl Toolkit {
    fn new() -> Result<Self, String> {
        let assets = engraving_assets::installed().ok_or("the library is missing")?;
        let data = assets.data.to_str().and_then(|p| CString::new(p).ok());
        let data = data.ok_or("the engraving data path is not valid text")?;
        // SAFETY: the library is the pinned build this app ships, and each
        // signature matches its `c_wrapper.h`.
        unsafe {
            let library = libloading::Library::new(&assets.library).map_err(|e| e.to_string())?;
            macro_rules! symbol {
                ($name:literal) => {
                    *library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|e| e.to_string())?
                };
            }
            let log_to_buffer: unsafe extern "C" fn(bool) = symbol!("enableLogToBuffer");
            let create: unsafe extern "C" fn(*const c_char) -> Handle =
                symbol!("vrvToolkit_constructorResourcePath");
            log_to_buffer(true);
            let handle = create(data.as_ptr());
            if handle.is_null() {
                return Err("the toolkit could not be created".into());
            }
            Ok(Self {
                handle,
                set_options: symbol!("vrvToolkit_setOptions"),
                load_data: symbol!("vrvToolkit_loadData"),
                get_log: symbol!("vrvToolkit_getLog"),
                get_page_count: symbol!("vrvToolkit_getPageCount"),
                render_to_svg: symbol!("vrvToolkit_renderToSVG"),
                render_to_timemap: symbol!("vrvToolkit_renderToTimemap"),
                render_to_midi_json: symbol!("vrvToolkit_renderToMIDIJson"),
                render_to_midi: symbol!("vrvToolkit_renderToMIDI"),
                _library: library,
            })
        }
    }

    fn load(&self, options: &str, source: &str) -> Result<bool, String> {
        let nul = |_| "The score contains a NUL character";
        let (options, source) = (
            CString::new(options).map_err(nul)?,
            CString::new(source).map_err(nul)?,
        );
        // SAFETY: the handle is live and both strings outlive the calls.
        Ok(unsafe {
            (self.set_options)(self.handle, options.as_ptr())
                && (self.load_data)(self.handle, source.as_ptr())
        })
    }

    fn log(&self) -> String {
        // SAFETY: the handle is live; the text is copied before the next call.
        unsafe { copied((self.get_log)(self.handle)) }
    }

    fn page_count(&self) -> usize {
        // SAFETY: the handle is live.
        usize::try_from(unsafe { (self.get_page_count)(self.handle) }).unwrap_or(0)
    }

    fn midi(&self) -> String {
        // SAFETY: as in `log`.
        unsafe { copied((self.render_to_midi)(self.handle)) }
    }

    fn page_svg(&self, page: usize) -> String {
        let Ok(number) = c_int::try_from(page + 1) else {
            return String::new();
        };
        // SAFETY: as in `log`.
        unsafe { copied((self.render_to_svg)(self.handle, number, false)) }
    }

    fn performance(&self) -> (String, String) {
        let options = c"{\"includeMeasures\": true}";
        // SAFETY: as in `log`; the options outlive the call.
        unsafe {
            (
                copied((self.render_to_timemap)(self.handle, options.as_ptr())),
                copied((self.render_to_midi_json)(self.handle)),
            )
        }
    }
}

/// Copies a string the toolkit owns until its next call.
///
/// # Safety
/// `text` is null or a NUL-terminated string that stays valid for this call.
unsafe fn copied(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

// Its worker is watched with Unix signals.
#[cfg(all(test, unix))]
#[path = "score_engine_test.rs"]
mod tests;
