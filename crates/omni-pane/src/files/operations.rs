use anyhow::{Context, Result, ensure};
use omni_core::file_ops;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

/// Outcome of validating a file drag-and-drop before touching the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DropDecision {
    Reject(&'static str),
    Move,
    Copy,
    /// Favorite-to-favorite: reorder pins only, never touch the filesystem.
    Reorder,
}

/// Pure drop-validation seam (#295). Blocks destructive moves before any
/// filesystem work happens: `$HOME`, any registered Explorer root, or a
/// folder dropped into itself or one of its descendants. `is_move` carries
/// the copy-vs-move intent: the home and root guards protect against
/// *removing* those folders, so a ⌥ copy of a root or of `$HOME` into a
/// writable destination is allowed while the same move is rejected.
pub(super) fn validate_drop(
    source: &Path,
    target: &Path,
    roots: &[PathBuf],
    source_is_favorite: bool,
    target_is_favorite: bool,
    is_move: bool,
    alt: bool,
) -> DropDecision {
    if source_is_favorite && target_is_favorite {
        return DropDecision::Reorder;
    }
    if is_move {
        if source == home_dir() {
            return DropDecision::Reject("Can't move the home folder");
        }
        if roots.iter().any(|r| r == source) {
            return DropDecision::Reject("Can't move a registered root folder");
        }
    }
    if target.starts_with(source) {
        return DropDecision::Reject("Can't move a folder into itself");
    }
    if alt {
        DropDecision::Copy
    } else {
        DropDecision::Move
    }
}

fn home_dir() -> PathBuf {
    crate::home()
}

#[derive(Clone, Debug)]
pub(super) enum Operation {
    Create(PathBuf, bool),
    Copy(PathBuf, PathBuf),
    Move(PathBuf, PathBuf),
    Trash(PathBuf),
    /// Test-only stand-in for [`Operation::Trash`] (#769): a plain
    /// no-clobber move of the item into a test-owned aside directory, so a
    /// windowed test exercises the identical completion plumbing — row
    /// removal, forward-trash event, undo entry — without ever writing the
    /// real `~/.Trash`.
    #[cfg(test)]
    TrashAside(PathBuf, PathBuf),
    /// #333: a compound entry — sub-steps run in order (the reverse of the
    /// forward order), so undoing a batch replays each inverse in order.
    Batch(Vec<Operation>),
}

/// #333: prune a batch selection so a selected ancestor folder subsumes its
/// selected descendants before any recursive batch operation. Pure and
/// order-independent; component-based prefix checks keep shared-string
/// siblings (`/dir` vs `/dir2`) intact.
pub(super) fn prune_descendants(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = Vec::new();
    for p in paths {
        if kept.iter().any(|k| p.starts_with(k)) {
            continue;
        }
        kept.retain(|k| !k.starts_with(p));
        kept.push(p.clone());
    }
    kept
}

pub(super) fn resolve_trash(selected: Option<&Path>) -> Option<Operation> {
    selected.map(|path| Operation::Trash(path.to_owned()))
}

pub(super) fn child(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty() && name != "." && name != ".." && !name.contains('/'),
        "Enter one file or folder name"
    );
    Ok(dir.join(name))
}

/// Pure copy-name numbering (#294): the first copy appends ` copy`, later
/// ones count up (`name copy 2.ext`). GPUI- and filesystem-free so the
/// scheme is testable in isolation.
pub(super) fn copy_name(
    stem: &std::ffi::OsStr,
    ext: Option<&std::ffi::OsStr>,
    i: usize,
) -> std::ffi::OsString {
    let mut name = stem.to_owned();
    if i == 1 {
        name.push(" copy");
    } else {
        name.push(format!(" copy {i}").as_str());
    }
    if let Some(ext) = ext {
        name.push(".");
        name.push(ext);
    }
    name
}

pub(super) fn duplicate(path: &Path) -> Result<PathBuf> {
    let stem = path.file_stem().context("No file name")?;
    let ext = path.extension();
    for i in 1..10000 {
        let candidate = path.with_file_name(copy_name(stem, ext, i));
        if !candidate.try_exists()? && !candidate.is_symlink() {
            return Ok(candidate);
        }
    }
    anyhow::bail!("No available copy name")
}

impl Operation {
    /// Every path this operation reads or writes when executed: the
    /// dispatch-time identity the sequencer (below) and undo pruning reason
    /// over. A `Trash` names only the known source — the resulting
    /// `~/.Trash` item is captured in the inverse and registered there.
    pub(super) fn touched_paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Create(p, _) | Self::Trash(p) => vec![p.clone()],
            #[cfg(test)]
            Self::TrashAside(p, aside) => vec![p.clone(), aside.clone()],
            Self::Copy(from, to) | Self::Move(from, to) => vec![from.clone(), to.clone()],
            Self::Batch(steps) => steps.iter().flat_map(|s| s.touched_paths()).collect(),
        }
    }
}

/// One captured inverse step: the undo operation plus the (device, inode)
/// identity of the item it restores, so undo refuses after an outside
/// replacement.
#[derive(Clone, Debug)]
pub(super) struct UndoStep(Operation, u64, u64);

/// A single undo entry. `steps` holds one step for per-item operations and,
/// for #333 batch operations, every successful item's inverse in reverse
/// forward order — so one Undo restores the whole batch.
#[derive(Clone, Debug)]
pub(super) struct Undo(Vec<UndoStep>);

impl Undo {
    /// Capture the inverse for a single forward operation from the identity
    /// of its produced inverse; `None` when the inverse left no item behind.
    pub(super) fn capture(inverse: Operation) -> Option<Undo> {
        let (dev, ino) = file_ops::identity(&inverse.source().symlink_metadata().ok()?);
        Some(Undo(vec![UndoStep(inverse, dev, ino)]))
    }
    /// #333: one compound entry from every successful item's inverse,
    /// already in reverse forward order.
    pub(super) fn compound(steps: Vec<UndoStep>) -> Undo {
        Undo(steps)
    }
    pub fn checked(&self) -> Result<Operation> {
        let mut ops = Vec::with_capacity(self.0.len());
        for UndoStep(op, dev, ino) in &self.0 {
            let m = op.source().symlink_metadata()?;
            ensure!(
                file_ops::identity(&m) == (*dev, *ino),
                "Item replaced since last operation"
            );
            ops.push(op.clone());
        }
        Ok(Operation::Batch(ops))
    }
    /// Whether executing this entry would touch any of `paths`. The
    /// (device, inode) guard cannot catch a path whose subject was restored
    /// by a newer undo — moving an item away and back preserves its identity
    /// — so an older entry naming the restored path is stale even though its
    /// guard passes.
    fn touches(&self, paths: &[PathBuf]) -> bool {
        self.0
            .iter()
            .any(|UndoStep(op, _, _)| op.touched_paths().iter().any(|p| paths.contains(p)))
    }
}

/// Drop every undo entry whose inverse would touch `touched` — the paths a
/// just-executed undo restored. Without this, a later `undo.last()` dispatch
/// (⌘Z in the Explorer, the row menu's Undo) can replay an entry whose
/// forward operation the restore brought back to life: e.g. undoing a Trash
/// re-arms the older `Create` entry, whose inverse is `Trash` of the same
/// path, and one ⌘Z silently sends the restored item back to the Trash.
pub(super) fn prune_superseded(entries: &mut Vec<(u64, Undo)>, touched: &[PathBuf]) {
    entries.retain(|(_, undo)| !undo.touches(touched));
}

/// Process-wide operation sequencer: a monotonic sequence plus the paths a
/// dispatched undo names. Mirrors the repo's generation-guard pattern
/// (scan generations, git epochs): an operation task dispatched *before* an
/// undo of the same paths must observe the undo and abort before touching
/// the filesystem, so no re-fired or cross-surface execution can move a
/// file after its undo ran.
#[derive(Default)]
pub(super) struct OpSequencer {
    seq: u64,
    undone: std::collections::HashMap<PathBuf, u64>,
}

impl OpSequencer {
    /// Allocate a ticket for a newly dispatched operation task.
    fn dispatch(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Register `paths` as undone at a fresh sequence value; returns the
    /// value the undo's own task ticket will exceed. Called when an undo
    /// run is accepted, before its task spawns.
    fn note_undo(&mut self, paths: &[PathBuf]) -> u64 {
        self.seq += 1;
        let seq = self.seq;
        for p in paths {
            self.undone.insert(p.clone(), seq);
        }
        seq
    }

    /// Whether `ticket`'s task may still execute: no undo of `paths` was
    /// registered after the task was dispatched.
    fn observe(&self, ticket: u64, paths: &[PathBuf]) -> bool {
        !paths
            .iter()
            .any(|p| self.undone.get(p).is_some_and(|&seq| seq > ticket))
    }

    /// A task completed successfully: records superseded by its ticket are
    /// obsolete (the newest execution at those paths is this one).
    fn commit(&mut self, ticket: u64, paths: &[PathBuf]) {
        self.undone
            .retain(|p, &mut seq| !(seq <= ticket && paths.contains(p)));
    }
}

static OP_SEQUENCER: std::sync::LazyLock<std::sync::Mutex<OpSequencer>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(OpSequencer::default()));

/// Allocate a dispatch ticket from the process-wide sequencer.
pub(super) fn sequencer_dispatch() -> u64 {
    OP_SEQUENCER.lock().map(|mut s| s.dispatch()).unwrap_or(0)
}

/// Register an accepted undo run on the process-wide sequencer.
pub(super) fn sequencer_note_undo(paths: &[PathBuf]) {
    if let Ok(mut s) = OP_SEQUENCER.lock() {
        s.note_undo(paths);
    }
}

/// Run `f` (the filesystem work) under exclusive observation: the task with
/// `ticket` aborts without calling `f` when an undo of `paths` was
/// registered after its dispatch, and on success retires records its
/// ticket supersedes. The sequencer lock is held across `f` so a
/// concurrently registered undo can never interleave with the filesystem
/// calls it guards.
pub(super) fn sequencer_exclusive<R>(
    ticket: u64,
    paths: &[PathBuf],
    f: impl FnOnce() -> R,
) -> Result<R> {
    let mut guard = OP_SEQUENCER.lock().map_err(|_| anyhow::anyhow!("Busy"))?;
    if !guard.observe(ticket, paths) {
        anyhow::bail!("Superseded by an undo");
    }
    let result = f();
    guard.commit(ticket, paths);
    Ok(result)
}

/// #333: outcome of a batch run — per-item atomic steps executed in order,
/// successful inverses collected in reverse, failures surfaced per item
/// without losing undoability for completed steps.
pub(super) struct BatchOutcome {
    pub succeeded: Vec<Operation>,
    pub inverses: Vec<UndoStep>,
    pub failures: Vec<(PathBuf, anyhow::Error)>,
}

pub(super) fn run_batch(ops: Vec<Operation>) -> BatchOutcome {
    let mut outcome = BatchOutcome {
        succeeded: Vec::new(),
        inverses: Vec::new(),
        failures: Vec::new(),
    };
    for op in ops {
        match op.run_inner() {
            Ok(Some(inverse)) => {
                if let Some(m) = inverse.source().symlink_metadata().ok() {
                    let (dev, ino) = file_ops::identity(&m);
                    outcome.inverses.push(UndoStep(inverse, dev, ino));
                }
                outcome.succeeded.push(op);
            }
            Ok(None) => outcome.succeeded.push(op),
            Err(e) => outcome.failures.push((op.source().to_owned(), e)),
        }
    }
    // Undo replays in reverse forward order.
    outcome.inverses.reverse();
    outcome
}

/// #333: batch duplicate targets with copy-style naming (#294) resolved
/// against both the filesystem and the other targets already assigned in the
/// same batch, so duplicating same-stem items never collides.
pub(super) fn duplicate_batch(paths: &[PathBuf]) -> Result<Vec<Operation>> {
    let mut taken: HashSet<PathBuf> = HashSet::new();
    let mut ops = Vec::with_capacity(paths.len());
    for path in paths {
        let stem = path.file_stem().context("No file name")?;
        let ext = path.extension();
        let mut assigned = None;
        for i in 1..10000 {
            let candidate = path.with_file_name(copy_name(stem, ext, i));
            if !taken.contains(&candidate) && !candidate.try_exists()? && !candidate.is_symlink() {
                assigned = Some(candidate);
                break;
            }
        }
        let to = assigned.context("No available copy name")?;
        taken.insert(to.clone());
        ops.push(Operation::Copy(path.clone(), to));
    }
    Ok(ops)
}

/// #333: confirmation copy for Move to Trash. One item names the file;
/// N items name the count. `None` when there is nothing to delete.
pub(crate) fn delete_confirmation(paths: &[PathBuf]) -> Option<(String, String)> {
    let pruned = prune_descendants(paths);
    let count = pruned.len();
    match count {
        0 => None,
        1 => {
            let name = pruned[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Some(("Move to Trash".into(), format!("Move “{name}” to Trash?")))
        }
        n => Some((
            "Move to Trash".into(),
            format!("Move {n} items to the Trash?"),
        )),
    }
}

impl Operation {
    pub fn source(&self) -> &Path {
        match self {
            Self::Create(p, _) | Self::Copy(p, _) | Self::Move(p, _) | Self::Trash(p) => p,
            #[cfg(test)]
            Self::TrashAside(p, _) => p,
            Self::Batch(steps) => steps.first().map(|s| s.source()).unwrap_or(Path::new("")),
        }
    }
    pub fn run(&self) -> Result<Option<Undo>> {
        Ok(Self::run_inner(self)?.and_then(Undo::capture))
    }
    /// Execute the forward step; `Ok(Some(op))` names the inverse operation.
    fn run_inner(&self) -> Result<Option<Operation>> {
        use Operation::*;
        let inverse = match self {
            Create(p, folder) => {
                if *folder {
                    fs::create_dir(p)?
                } else {
                    fs::File::create_new(p)?;
                }
                Trash(p.clone())
            }
            Copy(from, to) => {
                if !from.is_symlink() && from.is_dir() {
                    let parent = file_ops::canonical(to.parent().context("Missing destination")?)?;
                    ensure!(
                        !parent.starts_with(file_ops::canonical(from)?),
                        "Cannot copy a folder inside itself"
                    );
                }
                ensure!(
                    !to.try_exists()? && !to.is_symlink(),
                    "Destination already exists"
                );
                copy_item(from, to)?;
                Trash(to.clone())
            }
            Move(from, to) => {
                // Never replaces an existing item.
                file_ops::rename_new(from, to).map_err(move_error)?;
                #[cfg(target_os = "linux")]
                file_ops::trash::forget(from);
                Move(to.clone(), from.clone())
            }
            Trash(p) => {
                let Some(target) = trash_item(p)? else {
                    return Ok(None);
                };
                Move(target, p.clone())
            }
            #[cfg(test)]
            TrashAside(p, aside) => {
                // Never replaces an existing item — the same contract as `Move`.
                file_ops::rename_new(p, aside).map_err(move_error)?;
                Move(aside.clone(), p.clone())
            }
            Batch(steps) => {
                // Undo replays the collected inverses in order; a step that
                // fails does not stop the remaining steps, and the first
                // failure surfaces as the entry's error.
                let mut first_error = None;
                for step in steps {
                    if let Err(e) = step.run() {
                        first_error.get_or_insert(e);
                    }
                }
                match first_error {
                    Some(e) => return Err(e),
                    None => return Ok(None),
                }
            }
        };
        // Removing what was made takes a trash.
        Ok(Some(inverse).filter(|op| crate::platform::TRASH || !matches!(op, Trash(_))))
    }
}

#[cfg(target_os = "macos")]
fn file_url(path: &Path) -> Result<objc2::rc::Retained<objc2_foundation::NSURL>> {
    objc2_foundation::NSURL::from_file_path(path).context("Invalid file URL")
}

#[cfg(target_os = "macos")]
fn copy_item(from: &Path, to: &Path) -> Result<()> {
    objc2_foundation::NSFileManager::defaultManager()
        .copyItemAtURL_toURL_error(&*file_url(from)?, &*file_url(to)?)
        .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))
}

#[cfg(not(target_os = "macos"))]
fn copy_item(from: &Path, to: &Path) -> Result<()> {
    Ok(file_ops::copy_new(from, to)?)
}

/// Move `path` to the system's trash; where it went, if the system says.
#[cfg(target_os = "macos")]
fn trash_item(path: &Path) -> Result<Option<PathBuf>> {
    let mut target = None;
    objc2_foundation::NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&*file_url(path)?, Some(&mut target))
        .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
    Ok(target.and_then(|t| t.to_file_path()))
}

#[cfg(target_os = "linux")]
fn trash_item(path: &Path) -> Result<Option<PathBuf>> {
    Ok(Some(file_ops::trash::put(path)?))
}

/// Never reached from a command: [`crate::platform::TRASH`] withholds them.
#[cfg(windows)]
fn trash_item(_: &Path) -> Result<Option<PathBuf>> {
    anyhow::bail!("Omni Pane cannot move items to the Recycle Bin yet")
}

/// A move is one no-clobber rename, which can't cross volumes; say so
/// instead of the raw errno. The source is left untouched.
fn move_error(error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::CrossesDevices {
        anyhow::anyhow!(
            "Can't move to another volume. Hold {} while dragging to copy instead.",
            crate::platform::glyphs("⌥").trim_end_matches('+')
        )
    } else {
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_volume_moves_explain_themselves() {
        let message = move_error(std::io::ErrorKind::CrossesDevices.into()).to_string();
        assert!(message.contains("another volume") && message.contains("copy"));
    }

    #[test]
    fn a_folder_is_never_copied_inside_itself() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (from, to) = (dir.path().join("a"), dir.path().join("a/b/a"));
        fs::create_dir_all(dir.path().join("a/b"))?;
        let Err(error) = Operation::Copy(from.clone(), to.clone()).run() else {
            anyhow::bail!("the folder went inside itself");
        };
        assert!(error.to_string().contains("inside itself"), "{error}");
        assert!(!to.exists());
        // A neighbour whose name merely starts the same is fine.
        fs::create_dir(dir.path().join("ab"))?;
        Operation::Copy(from, dir.path().join("ab/a")).run()?;
        assert!(dir.path().join("ab/a/b").is_dir());
        Ok(())
    }

    /// Needs two volumes: set `OMNI_TEST_VOLUME` to a mounted scratch volume.
    #[test]
    #[ignore = "needs a mounted scratch volume"]
    fn moving_onto_another_volume_loses_nothing() -> Result<()> {
        let volume = PathBuf::from(std::env::var("OMNI_TEST_VOLUME")?);
        let dir = std::env::temp_dir().join(format!("omni-exdev-{}", std::process::id()));
        fs::create_dir_all(dir.join("folder"))?;
        fs::write(dir.join("folder/inside.txt"), "keep")?;
        fs::write(dir.join("file.txt"), "keep")?;
        for name in ["file.txt", "folder"] {
            let (from, to) = (dir.join(name), volume.join(name));
            let Err(error) = Operation::Move(from.clone(), to.clone()).run() else {
                anyhow::bail!("{name} moved across volumes");
            };
            println!("{error}");
            assert!(from.exists() && !to.exists(), "source intact, nothing left");
            Operation::Copy(from.clone(), to.clone()).run()?;
            assert!(from.exists() && to.exists(), "⌥ copy works");
        }
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn copy_name_numbering_is_pure_and_copy_style() {
        use std::ffi::OsStr;
        let name = |p: &str, i: usize| {
            let path = Path::new(p);
            copy_name(path.file_stem().unwrap(), path.extension(), i)
        };
        // First copy appends " copy" before the extension.
        assert_eq!(name("report.txt", 1), OsStr::new("report copy.txt"));
        // Subsequent copies count up.
        assert_eq!(name("report.txt", 2), OsStr::new("report copy 2.txt"));
        assert_eq!(name("report.txt", 10), OsStr::new("report copy 10.txt"));
        // Extensionless files number without a dot.
        assert_eq!(name("Makefile", 1), OsStr::new("Makefile copy"));
        assert_eq!(name("Makefile", 3), OsStr::new("Makefile copy 3"));
        // Multi-dot names treat the last suffix as the extension.
        assert_eq!(name("archive.tar.gz", 1), OsStr::new("archive.tar copy.gz"));
        // Numbering always appends to the full stem, so duplicating a copy
        // nests rather than rebasing (shipped scheme).
        assert_eq!(name("a copy", 2), OsStr::new("a copy copy 2"));
    }

    #[test]
    fn drop_validation_rules() {
        let home = home_dir();
        let root = Path::new("/Users/tester/Projects");
        let roots = vec![root.to_path_buf(), PathBuf::from("/tmp/notes")];
        let folder = root.join("site");
        let nested = folder.join("assets");
        let file = root.join("site/report.txt");
        let target_is_favorite = |d: DropDecision| d == DropDecision::Reorder;

        // $HOME is never movable — but ⌥ copying it out is allowed.
        assert_eq!(
            validate_drop(&home, root, &roots, false, false, true, false),
            DropDecision::Reject("Can't move the home folder")
        );
        assert_eq!(
            validate_drop(&home, root, &roots, false, false, false, true),
            DropDecision::Copy
        );
        // Registered roots are never movable, favorite or not — copies pass.
        assert_eq!(
            validate_drop(root, &nested, &roots, false, false, true, false),
            DropDecision::Reject("Can't move a registered root folder")
        );
        // A root copy into a foreign folder is allowed; into its own
        // descendant the ancestor guard still applies.
        assert_eq!(
            validate_drop(root, &roots[1], &roots, false, false, false, true),
            DropDecision::Copy
        );
        // A folder into itself or any descendant is rejected, move or copy.
        assert_eq!(
            validate_drop(&folder, &folder, &roots, false, false, true, false),
            DropDecision::Reject("Can't move a folder into itself")
        );
        assert_eq!(
            validate_drop(&folder, &nested, &roots, false, false, false, true),
            DropDecision::Reject("Can't move a folder into itself")
        );
        // Normal files and folders move, and ⌥ copies instead.
        assert_eq!(
            validate_drop(&file, &nested, &roots, false, false, true, false),
            DropDecision::Move
        );
        assert_eq!(
            validate_drop(&file, &nested, &roots, false, false, false, true),
            DropDecision::Copy
        );
        assert_eq!(
            validate_drop(&folder, root, &roots, false, false, true, false),
            DropDecision::Move
        );
        // Favorite-to-favorite is a pure ordering decision.
        assert!(target_is_favorite(validate_drop(
            &home, &nested, &roots, true, true, true, false
        )));
        // A favorite source moving into a non-favorite folder still gets
        // validated and can move.
        assert_eq!(
            validate_drop(root, &nested, &roots, true, false, true, false),
            DropDecision::Reject("Can't move a registered root folder")
        );
    }

    #[test]
    fn undo_entry_ids_are_process_unique() {
        // Undo ids come from a process-wide counter, never a per-instance
        // one: every Files surface receives toast undo actions, and two
        // instances both starting at 0 would let one surface undo another's
        // operation. Monotonic ids guarantee only the owner matches.
        let first = crate::files::next_undo_id();
        let second = crate::files::next_undo_id();
        assert!(second > first, "ids must be unique and increasing");
    }

    #[test]
    fn exclusive_operations() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "omni-ops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        for bad in ["", "../escape", "..", ".", "/tmp"] {
            assert!(child(&dir, bad).is_err())
        }
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "source")?;
        fs::write(&b, "existing")?;
        assert!(Operation::Move(a.clone(), b.clone()).run().is_err());
        assert!(Operation::Copy(a.clone(), b.clone()).run().is_err());
        assert!(Operation::Create(b.clone(), false).run().is_err());
        assert!(
            Operation::Copy(dir.clone(), dir.join("nested"))
                .run()
                .is_err()
        );
        assert_eq!(fs::read_to_string(&b)?, "existing");
        let copy = duplicate(&a)?;
        Operation::Copy(a.clone(), copy.clone()).run()?;
        assert_eq!(duplicate(&a)?, dir.join("a copy 2.txt"));
        let undo = Operation::Move(a.clone(), dir.join("moved"))
            .run()?
            .unwrap();
        undo.checked()?.run()?;
        assert_eq!(fs::read_to_string(&a)?, "source");
        assert!(resolve_trash(None).is_none());
        assert!(matches!(
            resolve_trash(Some(&a)),
            Some(Operation::Trash(p)) if p == a
        ));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    fn temp_tree(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omni-batch-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("dest")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("b.txt"), "b").unwrap();
        dir
    }

    #[test]
    fn prune_descendants_drops_subsumed_descendants_and_keeps_prefix_siblings() {
        let dir = |s: &str| PathBuf::from(s);
        // A selected ancestor subsumes its selected descendants.
        assert_eq!(
            prune_descendants(&[dir("/w/dir"), dir("/w/dir/sub"), dir("/w/other.txt")]),
            vec![dir("/w/dir"), dir("/w/other.txt")]
        );
        // Shared string prefixes are not ancestry: /dir2 survives /dir.
        assert_eq!(
            prune_descendants(&[dir("/w/dir"), dir("/w/dir2")]),
            vec![dir("/w/dir"), dir("/w/dir2")]
        );
        // Order-independent: ancestor listed last still subsumes.
        assert_eq!(
            prune_descendants(&[dir("/w/dir/sub/deep"), dir("/w/dir")]),
            vec![dir("/w/dir")]
        );
        // Duplicates collapse.
        assert_eq!(
            prune_descendants(&[dir("/w/a"), dir("/w/a")]),
            vec![dir("/w/a")]
        );
        assert!(prune_descendants(&[]).is_empty());
    }

    #[test]
    #[cfg_attr(windows, ignore = "undoing a copy takes a trash, which is not offered")]
    fn compound_batch_undo_restores_everything() -> Result<()> {
        let dir = temp_tree("undo");
        let dest = dir.join("dest");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        // Duplicates in one batch get distinct names…
        let dup_ops = duplicate_batch(&[a.clone(), a.clone(), b.clone()])?;
        assert_eq!(dup_ops.len(), 3);
        let targets: Vec<PathBuf> = dup_ops
            .iter()
            .map(|op| match op {
                Operation::Copy(_, to) => to.clone(),
                _ => unreachable!(),
            })
            .collect();
        assert_ne!(targets[0], targets[1]);
        assert_ne!(targets[0], targets[2]);
        // …and the batch mixes copies with a move into a subfolder.
        let mut batch = dup_ops.clone();
        batch.push(Operation::Move(b.clone(), dest.join("moved-b.txt")));
        let outcome = run_batch(batch);
        assert!(outcome.failures.is_empty());
        assert_eq!(outcome.succeeded.len(), 4);
        assert!(targets.iter().all(|t| t.exists()));
        assert!(dest.join("moved-b.txt").exists());
        // One compound Undo restores the whole batch without clobbering.
        let undo = Undo::compound(outcome.inverses).checked()?;
        undo.run()?;
        assert!(targets.iter().all(|t| !t.exists()));
        assert!(!dest.join("moved-b.txt").exists());
        assert_eq!(fs::read_to_string(&a)?, "a");
        assert_eq!(fs::read_to_string(&b)?, "b");
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    #[cfg_attr(windows, ignore = "undoing a copy takes a trash, which is not offered")]
    fn batch_partial_failure_keeps_completed_steps_undoable() -> Result<()> {
        let dir = temp_tree("partial");
        let dest = dir.join("dest");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        // Second op fails: destination already exists (RENAME_EXCL).
        fs::write(dest.join("b.txt"), "existing").unwrap();
        let outcome = run_batch(vec![
            Operation::Copy(a.clone(), dest.join("a.txt")),
            Operation::Move(b.clone(), dest.join("b.txt")),
            Operation::Copy(b.clone(), dest.join("b copy.txt")),
        ]);
        assert_eq!(outcome.failures.len(), 1);
        assert_eq!(outcome.failures[0].0, b);
        assert_eq!(outcome.succeeded.len(), 2);
        // One compound undo restores only the completed steps.
        let undo = Undo::compound(outcome.inverses).checked()?;
        undo.run()?;
        assert!(!dest.join("a.txt").exists());
        assert!(!dest.join("b copy.txt").exists());
        assert_eq!(fs::read_to_string(dest.join("b.txt"))?, "existing");
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn delete_confirmation_copy_names_file_then_count() {
        let one = vec![PathBuf::from("/w/report.txt")];
        let (title, body) = delete_confirmation(&one).unwrap();
        assert_eq!(title, "Move to Trash");
        assert!(
            body.contains("report.txt"),
            "singular names the file: {body}"
        );
        let many = vec![
            PathBuf::from("/w/a.txt"),
            PathBuf::from("/w/b.txt"),
            PathBuf::from("/w/sub"),
        ];
        let (_, body) = delete_confirmation(&many).unwrap();
        assert!(body.contains("3"), "plural names the count: {body}");
        assert!(!body.contains("a.txt"));
        // A descendant is pruned before counting: the subsumed pair names
        // the surviving ancestor alone.
        let nested = vec![PathBuf::from("/w/sub"), PathBuf::from("/w/sub/x")];
        let (_, body) = delete_confirmation(&nested).unwrap();
        assert_eq!(body, "Move “sub” to Trash?");
        assert!(delete_confirmation(&[]).is_none());
    }

    #[test]
    fn touched_paths_cover_sources_and_destinations() {
        assert_eq!(
            Operation::Trash(PathBuf::from("/w/a.txt")).touched_paths(),
            vec![PathBuf::from("/w/a.txt")]
        );
        assert_eq!(
            Operation::Create(PathBuf::from("/w/n"), true).touched_paths(),
            vec![PathBuf::from("/w/n")]
        );
        assert_eq!(
            Operation::Move(PathBuf::from("/w/a"), PathBuf::from("/w/b")).touched_paths(),
            vec![PathBuf::from("/w/a"), PathBuf::from("/w/b")]
        );
        let batch = Operation::Batch(vec![
            Operation::Trash(PathBuf::from("/w/a")),
            Operation::Move(PathBuf::from("/t/a"), PathBuf::from("/w/a")),
        ]);
        assert_eq!(
            batch.touched_paths(),
            vec![
                PathBuf::from("/w/a"),
                PathBuf::from("/t/a"),
                PathBuf::from("/w/a")
            ]
        );
    }

    /// The observed data-loss scenario, purely: undoing a Trash restores the
    /// item, which re-arms an older entry whose inverse is a Trash of the
    /// same path; pruning after the restore must drop exactly that entry so
    /// a later `undo.last()` dispatch (⌘Z, row-menu Undo) cannot re-trash.
    #[test]
    fn prune_superseded_drops_entries_touching_restored_paths() {
        let orig = PathBuf::from("/w/beta.txt");
        let trash = PathBuf::from("/Users/x/.Trash/beta.txt");
        // Older entry: inverse of an earlier create — a Trash of the same path.
        let mut entries = vec![(
            1,
            Undo::compound(vec![UndoStep(Operation::Trash(orig.clone()), 1, 1)]),
        )];
        // An unrelated entry must survive.
        entries.push((
            2,
            Undo::compound(vec![UndoStep(
                Operation::Move(PathBuf::from("/w/x"), PathBuf::from("/w/y")),
                2,
                2,
            )]),
        ));
        // The just-executed undo of the trash: its steps touch the trash item
        // and the restored original.
        let touched = Operation::Batch(vec![Operation::Move(trash, orig.clone())]).touched_paths();
        prune_superseded(&mut entries, &touched);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, 2, "only the unrelated entry survives");
        // Pruning again with unrelated paths is a no-op.
        prune_superseded(&mut entries, &[PathBuf::from("/w/other")]);
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn sequencer_supersedes_inflight_op_after_undo_without_touching_fs() -> Result<()> {
        let dir = temp_tree("seq");
        let orig = dir.join("a.txt");
        // The process-wide sequencer, exactly as run() and an accepted undo
        // use them: the op task dispatches first, the undo registers second.
        let ticket = sequencer_dispatch();
        sequencer_note_undo(&[orig.clone()]);
        // The late task must abort before running its filesystem work.
        let ran = std::cell::Cell::new(false);
        let outcome = sequencer_exclusive(ticket, &[orig.clone()], || {
            ran.set(true);
            fs::write(&orig, b"re-trashed").unwrap();
        });
        assert!(outcome.is_err(), "pre-undo dispatch must be superseded");
        assert!(!ran.get(), "superseded task must not touch the filesystem");
        assert_eq!(fs::read_to_string(&orig)?, "a");
        // An op dispatched after the undo proceeds.
        let later = sequencer_dispatch();
        sequencer_exclusive(later, &[orig.clone()], || {}).unwrap();
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn sequencer_undo_task_is_not_superseded_by_its_own_note() {
        let mut seq = OpSequencer::default();
        let path = PathBuf::from("/w/a");
        let note = seq.note_undo(&[path.clone()]);
        let ticket = seq.dispatch();
        assert!(ticket > note);
        assert!(
            seq.observe(ticket, &[path.clone()]),
            "the undo run itself must execute"
        );
        // A second undo of the same paths supersedes the first task.
        seq.note_undo(&[path.clone()]);
        assert!(
            !seq.observe(ticket, &[path.clone()]),
            "later-registered undo wins exclusively"
        );
        // commit() retires records the completed ticket supersedes.
        seq.commit(ticket, &[path]);
        assert!(
            seq.undone.values().all(|&s| s > ticket),
            "only later records survive"
        );
    }
}
