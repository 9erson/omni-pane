//! The one save flow (spec #473): the protection sequence every editable
//! viewer used to re-implement — the saving flag, the disk-conflict guard,
//! the unique no-clobber temp publish, the watch-stamp re-observation and
//! the double-save interleave guard — owned once, here, beside the
//! viewer-shell dispatch that runs it.
//!
//! Adapter shape mirrors [`crate::file_watch`]: a viewer supplies the two
//! pieces that genuinely differ — a serializer (edits → bytes, may refuse
//! with a typed [`SaveFailure::Refused`]) and a completion hook (baseline
//! refresh, dirty clear, status) — through
//! [`ViewerShell::run_save`](crate::viewer_shell::ViewerShell::run_save);
//! everything else happens here. Per-format refusal rules stay with the
//! format; the protection stays with the flow.
//!
//! Everything in this module is GPUI-free, so the flow's contract —
//! serialize, refuse, conflict, complete, interleave — is unit-testable
//! over temp-directory files with injected stamps.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::file_watch::{FileWatch, Stamp, check_save_conflict};

/// Why a save could not complete. `Refused` keeps the file byte-identical
/// and reports the format's own reason; `Conflict` means the disk revision
/// moved under the save; `Failed` carries the final, viewer-ready message
/// for anything else (I/O, encode errors). Each variant holds the text the
/// viewer renders — the flow never re-words a reason.
#[derive(Debug)]
pub(crate) enum SaveFailure {
    Refused(String),
    Conflict(String),
    Failed(String),
}

impl SaveFailure {
    /// A format's refusal reason, surfaced verbatim through the shared
    /// refusal path.
    pub(crate) fn refused(reason: impl Into<String>) -> Self {
        Self::Refused(reason.into())
    }

    /// An I/O or encode failure, prefixed the way every viewer's
    /// background errors read today.
    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// An I/O error from `std::fs`, prefixed like [`Self::failed`].
    pub(crate) fn io(error: impl std::fmt::Display) -> Self {
        Self::Failed(format!("Save failed: {error}"))
    }

    /// The final message the viewer renders for this failure.
    pub(crate) fn message(self) -> String {
        match self {
            Self::Refused(reason) | Self::Conflict(reason) | Self::Failed(reason) => reason,
        }
    }

    /// [`Self::message`] for a viewer that puts its own lead-in in front:
    /// the "Save failed: " an I/O error carries is not repeated.
    pub(crate) fn reason(self) -> String {
        let message = self.message();
        match message.strip_prefix("Save failed: ") {
            Some(reason) => reason.to_owned(),
            None => message,
        }
    }
}

/// What a completed save hands the viewer: the fresh on-disk stamp (the
/// flow has already re-observed it on the watch) and the serialized bytes,
/// so the viewer can refresh its own baseline without re-serializing.
pub(crate) struct SaveOutcome {
    pub(crate) stamp: Stamp,
    pub(crate) bytes: Arc<[u8]>,
}

/// The saving flag every viewer used to keep as a private bool. `true`
/// from dispatch until completion; [`SaveFlow::try_begin`] is the
/// double-save interleave guard.
#[derive(Debug, Default)]
pub(crate) struct SaveFlow {
    saving: bool,
}

impl SaveFlow {
    /// Begin a save, or fail with the viewer's busy wording when one is
    /// already in flight. The viewer usually checks [`Self::is_saving`]
    /// first to render its own status; this is the backstop that can never
    /// interleave two writes.
    pub(crate) fn try_begin(&mut self, busy: &str) -> Result<(), String> {
        if self.saving {
            return Err(busy.to_owned());
        }
        self.saving = true;
        Ok(())
    }

    /// End the save, whether it completed, failed, or the viewer was
    /// judged stale.
    pub(crate) fn finish(&mut self) {
        self.saving = false;
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.saving
    }
}

/// One save's per-viewer wording and serializer-owned verification: the
/// busy message for a double save, the message when the file moved during
/// the write (completion-time target re-check), the message when the
/// viewer itself closed mid-save, and an optional re-verification the flow
/// re-runs immediately before the rename (the FFmpeg path's second
/// stamp-and-fingerprint check).
pub(crate) struct SavePlan {
    pub(crate) busy: String,
    pub(crate) stale: String,
    pub(crate) closed: String,
    pub(crate) reverify: Option<Arc<dyn Fn() -> Result<(), SaveFailure> + Send + Sync>>,
}

impl SavePlan {
    pub(crate) fn new(busy: String, stale: String, closed: String) -> Self {
        Self {
            busy,
            stale,
            closed,
            reverify: None,
        }
    }

    /// Attach the serializer-owned re-verification (see
    /// [`Self::reverify`]).
    pub(crate) fn with_reverify(
        mut self,
        reverify: Arc<dyn Fn() -> Result<(), SaveFailure> + Send + Sync>,
    ) -> Self {
        self.reverify = Some(reverify);
        self
    }
}

/// The shell's completion judgment, GPUI-free: clears the saving flag,
/// re-checks the watch target captured at dispatch (a set-path mid-save
/// supersedes the completion; a same-file refresh does not), and — only for a fresh
/// success — observes the fresh stamp so the next save's conflict guard
/// compares against what this save wrote. Returns the payload for the
/// viewer's completion hook, or the failure it should render.
pub(crate) fn judge_completion<T>(
    flow: &mut SaveFlow,
    watch: &mut FileWatch,
    target: u64,
    stale: &str,
    result: Result<(T, Stamp), SaveFailure>,
) -> Result<(T, Stamp), SaveFailure> {
    flow.finish();
    let judged = match result {
        Ok((payload, stamp)) if watch.target() == target => {
            watch.observe(stamp);
            Ok((payload, stamp))
        }
        Ok(_) => Err(SaveFailure::Failed(stale.to_owned())),
        Err(failure) => Err(failure),
    };
    judged.inspect_err(|failure| log_failure(watch.path(), failure))
}

/// [`judge_completion`] for a copy written beside the document. It held
/// the saving flag so nothing else could write meanwhile, but the open file
/// did not change: the watch, and with it the next save's baseline, stay
/// as they are.
pub(crate) fn judge_copy<T>(
    flow: &mut SaveFlow,
    watch: &FileWatch,
    target: u64,
    stale: &str,
    result: Result<T, SaveFailure>,
) -> Result<T, SaveFailure> {
    flow.finish();
    let judged = result.and_then(|copy| {
        if watch.target() == target {
            Ok(copy)
        } else {
            Err(SaveFailure::Failed(stale.to_owned()))
        }
    });
    judged.inspect_err(|failure| log_failure(watch.path(), failure))
}

/// Record a save that did not happen. A format refusing one is deliberate,
/// so it is a warning; a conflict or an I/O error is an error.
fn log_failure(path: &Path, failure: &SaveFailure) {
    match failure {
        SaveFailure::Refused(reason) => omni_core::observability::warn(
            "omni_pane::save",
            "save_refused",
            format!("Save refused: {reason}"),
            Some(serde_json::json!({ "path": path.display().to_string() })),
        ),
        SaveFailure::Conflict(reason) | SaveFailure::Failed(reason) => log_error(path, reason),
    }
}

/// The `save_error` event, also for the writers outside this flow.
pub(crate) fn log_error(path: &Path, error: impl std::fmt::Display) {
    omni_core::observability::error(
        "omni_pane::save",
        "save_error",
        format!("Save failed: {error}"),
        Some(serde_json::json!({
            "path": path.display().to_string(),
            "error": error.to_string(),
        })),
    );
}

/// The atomic publish the flow owns: conflict guard against the viewer's
/// load/save baseline before any byte is written, a unique no-clobber temp
/// file beside the target (pid + serial, like `omni_core::store::save_text`,
/// so overlapping saves can never share one fixed name), the target's
/// permissions carried onto the temp, the serializer's re-verification, a
/// second conflict check immediately before the rename, then the rename. A
/// refused or failing save removes the temp and leaves the target
/// byte-identical. Returns the fresh stamp plus the published bytes.
pub(crate) fn publish_bytes(
    path: &Path,
    bytes: Vec<u8>,
    expected: Option<Stamp>,
    reverify: Option<&dyn Fn() -> Result<(), SaveFailure>>,
) -> Result<(Stamp, Arc<[u8]>), SaveFailure> {
    let bytes: Arc<[u8]> = bytes.into();
    let stamp = publish(path, &bytes, expected, reverify)?;
    Ok((stamp, bytes))
}

/// [`publish_bytes`] for a writer that keeps its own bytes: the PDF worker
/// calls this between serializing and swapping its live document.
pub(crate) fn publish(
    path: &Path,
    bytes: &[u8],
    expected: Option<Stamp>,
    reverify: Option<&dyn Fn() -> Result<(), SaveFailure>>,
) -> Result<Stamp, SaveFailure> {
    let mut _t = omni_core::workflow::span("save_publish");
    if let Some(span) = _t.as_mut() {
        span.set_field("ext", omni_core::workflow::path_ext(path));
        if expected.is_some() {
            span.set_field("guarded", "true");
        }
    }
    if let Err(message) = check_save_conflict(path, expected) {
        return Err(SaveFailure::Conflict(message));
    }
    let tmp = write_temp(path, bytes)?;
    let result = (|| -> Result<(), SaveFailure> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {
                omni_core::store::prepare_replacement(path, &tmp).map_err(SaveFailure::io)?;
            }
            Ok(_) => {
                return Err(SaveFailure::io("Cannot replace a link or non-regular file"));
            }
            Err(err) => return Err(SaveFailure::io(err)),
        }
        if let Some(reverify) = reverify {
            reverify()?;
        }
        if let Err(message) = check_save_conflict(path, expected) {
            return Err(SaveFailure::Conflict(message));
        }
        omni_core::store::replace_file(&tmp, path).map_err(SaveFailure::io)?;
        Ok(())
    })();
    if let Err(failure) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(failure);
    }
    Ok(Stamp::read(path))
}

/// Unique per-invocation temp name beside the target, created exclusive so
/// concurrent saves can never interleave through a shared fixed name.
fn write_temp(path: &Path, bytes: &[u8]) -> Result<std::path::PathBuf, SaveFailure> {
    use std::io::Write;

    static TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let tmp = path.with_file_name(format!(
            ".omni-save-{}-{}.tmp",
            std::process::id(),
            TEMP_SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&tmp) {
            Ok(mut out) => {
                if let Err(err) = out.write_all(bytes).and_then(|_| out.sync_all()) {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(SaveFailure::io(err));
                }
                return Ok(tmp);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(SaveFailure::io(err)),
        }
    }
    Err(SaveFailure::io("No available temporary file"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("omni-save-flow-{tag}-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn stamp(len: u64) -> Stamp {
        Stamp {
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            len,
            exists: true,
            fingerprint: None,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_viewer_save_keeps_extended_attributes() {
        let dir = temp_dir("attributes");
        let path = dir.join("tagged.bin");
        fs::write(&path, "one").unwrap();
        let xattr = |args: &[&str]| {
            std::process::Command::new("/usr/bin/xattr")
                .args(args)
                .arg(&path)
                .output()
                .unwrap()
                .stdout
        };
        xattr(&["-w", "com.example.note", "keep me"]);
        publish(&path, b"two", None, None).unwrap();
        assert_eq!(xattr(&["-p", "com.example.note"]), b"keep me\n");
        fs::remove_dir_all(dir).unwrap();
    }

    /// The dispatch sequence around a publish, minus GPUI: begin the flow,
    /// run serialize → publish, then judge the completion against the
    /// target a viewer would have captured.
    fn run_attempt<T>(
        flow: &mut SaveFlow,
        watch: &mut FileWatch,
        path: &Path,
        expected: Option<Stamp>,
        busy: &str,
        stale: &str,
        serialize: impl FnOnce() -> Result<Vec<u8>, SaveFailure>,
        race: impl Fn() -> Result<(), SaveFailure>,
    ) -> Result<(T, Stamp), SaveFailure>
    where
        T: From<Arc<[u8]>>,
    {
        if let Err(message) = flow.try_begin(busy) {
            return Err(SaveFailure::Failed(message));
        }
        let result = serialize().and_then(|bytes| {
            publish_bytes(path, bytes, expected, Some(&race))
                .map(|(stamp, bytes)| (T::from(bytes), stamp))
        });
        let target = watch.target();
        judge_completion(flow, watch, target, stale, result)
    }

    #[test]
    fn happy_save_publishes_atomically_and_observes_the_fresh_stamp() {
        let dir = temp_dir("happy");
        let path = dir.join("book.csv");
        fs::write(&path, "a,b\n1,2\n").unwrap();
        let mut watch = FileWatch::for_path(path.clone());
        let baseline = Stamp::read(&path);
        watch.observe(baseline);
        let mut flow = SaveFlow::default();

        let outcome: Result<(Arc<[u8]>, _), _> = run_attempt(
            &mut flow,
            &mut watch,
            &path,
            Some(baseline),
            "busy",
            "stale",
            || Ok(b"a,b\n9,8\n".to_vec()),
            || Ok(()),
        );
        let (bytes, stamp) = outcome.unwrap();
        assert_eq!(&*bytes, b"a,b\n9,8\n");
        assert_eq!(fs::read(&path).unwrap(), b"a,b\n9,8\n");
        assert_eq!(
            watch.observed(),
            Some(stamp),
            "the fresh stamp is the new baseline"
        );
        assert!(!flow.is_saving(), "completion clears the saving flag");
        assert!(!dir.read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")
        }));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refusal_renders_the_typed_reason_and_leaves_the_file_byte_identical() {
        let dir = temp_dir("refusal");
        let path = dir.join("book.csv");
        fs::write(&path, "original\n").unwrap();
        let before = fs::read(&path).unwrap();
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path(path.clone());
        watch.observe(Stamp::read(&path));

        let outcome: Result<(Arc<[u8]>, _), _> = run_attempt(
            &mut flow,
            &mut watch,
            &path,
            Some(Stamp::read(&path)),
            "busy",
            "stale",
            || Err(SaveFailure::refused("Saving would drop the other 1 sheet")),
            || Ok(()),
        );
        let failure = outcome.unwrap_err();
        assert!(matches!(failure, SaveFailure::Refused(ref reason) if reason.contains("sheet")));
        assert_eq!(failure.message(), "Saving would drop the other 1 sheet");
        assert_eq!(fs::read(&path).unwrap(), before, "a refusal never writes");
        assert!(!flow.is_saving());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_change_conflicts_before_any_write() {
        let dir = temp_dir("conflict");
        let path = dir.join("book.csv");
        fs::write(&path, "mine\n").unwrap();
        let baseline = Stamp::read(&path);
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path(path.clone());
        watch.observe(baseline);
        // The file changed on disk after load; the guard must fire before
        // the temp file exists.
        fs::write(&path, "external\n").unwrap();

        let outcome: Result<(Arc<[u8]>, _), _> = run_attempt(
            &mut flow,
            &mut watch,
            &path,
            Some(baseline),
            "busy",
            "stale",
            || Ok(b"mine v2\n".to_vec()),
            || Ok(()),
        );
        let failure = outcome.unwrap_err();
        assert!(
            matches!(failure, SaveFailure::Conflict(ref m) if m.contains("changed on disk")),
            "{failure:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"external\n");
        assert!(
            !dir.read_dir().unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp")
            }),
            "a conflict must not leave temp debris"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn completion_race_file_changed_during_write_never_renames() {
        let dir = temp_dir("race");
        let path = dir.join("book.csv");
        fs::write(&path, "mine\n").unwrap();
        let baseline = Stamp::read(&path);
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path(path.clone());
        watch.observe(baseline);

        // The re-verification window: the file is rewritten *during* the
        // save. The flow's pre-rename check must refuse and keep the
        // external bytes.
        let race_path = path.clone();
        let outcome: Result<(Arc<[u8]>, _), _> = run_attempt(
            &mut flow,
            &mut watch,
            &path,
            Some(baseline),
            "busy",
            "stale",
            || Ok(b"mine v2\n".to_vec()),
            move || {
                fs::write(&race_path, "raced\n").unwrap();
                Ok(())
            },
        );
        assert!(outcome.is_err(), "a raced write must be refused");
        assert_eq!(
            fs::read(&path).unwrap(),
            b"raced\n",
            "the external bytes survive"
        );
        assert!(!dir.read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")
        }));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn double_save_interleaves_never_two_writes() {
        let dir = temp_dir("interleave");
        let path = dir.join("book.csv");
        fs::write(&path, "v1\n").unwrap();
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path(path.clone());
        let baseline = Stamp::read(&path);
        watch.observe(baseline);

        flow.try_begin("Save already in progress").unwrap();
        assert!(flow.is_saving());
        // A second trigger while the first is in flight is refused with the
        // viewer's busy wording.
        assert_eq!(
            flow.try_begin("Save already in progress").unwrap_err(),
            "Save already in progress"
        );
        flow.finish();
        assert!(!flow.is_saving());
        // A unique temp name per invocation: two overlapping publishes can
        // never share (and truncate) one file.
        let first = publish_bytes(&path, b"first\n".to_vec(), Some(baseline), None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first\n");
        // The second publish compares against the stale baseline and
        // refuses instead of overwriting the first save blind.
        let second = publish_bytes(&path, b"second\n".to_vec(), Some(baseline), None);
        assert!(matches!(second, Err(SaveFailure::Conflict(_))));
        assert_eq!(fs::read(&path).unwrap(), b"first\n");
        let _ = first;
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_target_supersedes_the_completion_and_skips_the_observe() {
        let dir = temp_dir("stale");
        let path = dir.join("book.csv");
        fs::write(&path, "v1\n").unwrap();
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path(path.clone());
        watch.observe(Stamp::read(&path));
        let observed_before = watch.observed();

        flow.try_begin("busy").unwrap();
        let target = watch.target();
        let success: Result<(Arc<[u8]>, Stamp), SaveFailure> =
            Ok((Arc::from(b"v2\n".as_slice()), stamp(4)));
        watch.set_path(dir.join("other.csv"));
        let judged = judge_completion(&mut flow, &mut watch, target, "changed mid-save", success);
        assert_eq!(judged.unwrap_err().message(), "changed mid-save");
        assert!(!flow.is_saving());
        // `set_path` cleared the observed stamp (no residue); the superseded
        // completion must not have re-baselined the watch with its own stamp.
        assert_ne!(
            watch.observed(),
            Some(stamp(4)),
            "a superseded completion must not re-baseline the watch"
        );
        assert_ne!(watch.observed(), observed_before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copy_holds_the_flag_but_never_moves_the_baseline() {
        let mut flow = SaveFlow::default();
        let mut watch = FileWatch::for_path("book.csv".into());
        watch.observe(stamp(4));
        for result in [Ok("copy"), Err(SaveFailure::failed("disk full"))] {
            flow.try_begin("busy").unwrap();
            assert!(flow.try_begin("busy").is_err());
            let succeeded = result.is_ok();
            let judged = judge_copy(&mut flow, &watch, watch.target(), "moved", result);
            assert_eq!(judged.is_ok(), succeeded);
            assert!(!flow.is_saving());
            assert_eq!(watch.observed(), Some(stamp(4)));
        }

        flow.try_begin("busy").unwrap();
        let target = watch.target();
        watch.set_path("other.csv".into());
        let moved = judge_copy(&mut flow, &watch, target, "moved", Ok("copy"));
        assert_eq!(moved.unwrap_err().message(), "moved");
        assert!(!flow.is_saving());
    }

    #[test]
    fn failure_messages_are_viewer_ready_verbatim() {
        assert_eq!(
            SaveFailure::refused("lossless only").message(),
            "lossless only"
        );
        assert_eq!(
            SaveFailure::Conflict("changed on disk".into()).message(),
            "changed on disk"
        );
        assert_eq!(
            SaveFailure::io("disk full").message(),
            "Save failed: disk full"
        );
        assert_eq!(SaveFailure::io("disk full").reason(), "disk full");
    }
}
