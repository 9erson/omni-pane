use std::collections::BTreeMap;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::archive_extract::extract_whole;
use crate::jobs::{JobQueue, JobState, SchedulerPolicy};
use crate::pager::{Request, read};

fn every_format() -> Vec<ArchiveFormat> {
    let mut formats = ArchiveFormat::CONTAINERS.to_vec();
    formats.extend([
        ArchiveFormat::Zip(ZipMethod::Store),
        ArchiveFormat::Zip(ZipMethod::Zstd),
    ]);
    formats
}

fn never() -> bool {
    false
}

/// `project/` with text, binary, an empty file, an empty folder and junk.
fn tree(root: &Path) -> (PathBuf, BTreeMap<String, Vec<u8>>) {
    let project = root.join("project");
    fs::create_dir_all(project.join("deep/er")).unwrap();
    fs::create_dir(project.join("hollow")).unwrap();
    let noise: Vec<u8> = (0..200_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let files = BTreeMap::from([
        ("project/a.txt".to_owned(), b"hello ".repeat(1000)),
        ("project/deep/er/b.bin".to_owned(), noise),
        ("project/empty".to_owned(), Vec::new()),
        ("project/.env".to_owned(), b"hidden".to_vec()),
    ]);
    for (name, bytes) in &files {
        fs::write(root.join(name), bytes).unwrap();
    }
    fs::write(project.join(".DS_Store"), "junk").unwrap();
    fs::write(project.join("deep/._a"), "junk").unwrap();
    (project, files)
}

fn make(dir: &Path, inputs: &[PathBuf], options: &CreateOptions) -> PathBuf {
    let plan = plan(inputs, options, &never).unwrap();
    let out = dir.join(format!("out.{}", options.format.extension()));
    let _ = fs::remove_file(&out);
    let unread = write(&plan.entries, options, &out, &never, &mut |_| {}).unwrap();
    assert!(unread.is_empty(), "{unread:?}");
    out
}

fn unpack(archive: &Path, password: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let dir = tempfile::tempdir().unwrap();
    let run = extract_whole(
        archive,
        dir.path(),
        password,
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(run.failed(), 0, "{:?}", run.outcomes);
    let mut found = BTreeMap::new();
    let mut folders = vec![dir.path().to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(dir.path()).unwrap();
                found.insert(
                    name.to_string_lossy().into_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    found
}

fn listing(archive: &Path, password: Option<&str>) -> String {
    let shown = read(archive, &Request::default(), password, Default::default()).unwrap();
    format!("{} {:?}", shown.text, shown.choices)
}

#[test]
fn every_format_round_trips_through_listing_and_extraction() {
    let root = tempfile::tempdir().unwrap();
    let (project, files) = tree(root.path());
    for format in every_format() {
        for level in [Level::Fast, Level::Balanced, Level::Maximum] {
            let mut options = CreateOptions::new(format);
            options.level = level;
            let out = make(root.path(), &[project.clone()], &options);
            assert_eq!(unpack(&out, None), files, "{format:?} {level:?}");
            let listed = listing(&out, None);
            for name in files.keys() {
                assert!(listed.contains(name.as_str()), "{format:?}: {name}");
            }
            assert!(listed.contains("project/hollow"), "{format:?}");
            assert!(!listed.contains(".DS_Store") && !listed.contains("._a"));
        }
    }
}

#[test]
fn encrypted_zip_and_7z_need_the_password() {
    let root = tempfile::tempdir().unwrap();
    let (project, files) = tree(root.path());
    for format in [
        ArchiveFormat::Zip(ZipMethod::Deflate),
        ArchiveFormat::Zip(ZipMethod::Store),
        ArchiveFormat::Zip(ZipMethod::Zstd),
        ArchiveFormat::SevenZ,
    ] {
        let mut options = CreateOptions::new(format);
        options.password = Some(Secret::from("correct horse"));
        assert!(!format!("{options:?}").contains("correct horse"));
        let out = make(root.path(), &[project.clone()], &options);
        assert!(crate::pager::archive_locked(&out), "{format:?}");
        assert_eq!(unpack(&out, Some("correct horse")), files, "{format:?}");
        assert!(listing(&out, Some("correct horse")).contains("project/a.txt"));
        let dir = tempfile::tempdir().unwrap();
        for wrong in [None, Some("battery staple")] {
            let run = extract_whole(
                &out,
                dir.path(),
                wrong,
                &AtomicBool::new(false),
                &mut |_| {},
            );
            let wrote_content = run.is_ok_and(|run| {
                run.outcomes.iter().any(|o| {
                    matches!(o, crate::archive_extract::Outcome::Written { bytes, .. } if *bytes > 0)
                })
            });
            assert!(!wrote_content, "{format:?} {wrong:?}");
        }
    }
}

#[test]
fn a_password_on_a_tar_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut options = CreateOptions::new(ArchiveFormat::TarGz);
    options.password = Some(Secret::from("x"));
    let out = root.path().join("o.tar.gz");
    assert!(write(&[], &options, &out, &never, &mut |_| {}).is_err());
    assert!(!out.exists());
}

fn names(plan: &Plan) -> Vec<&str> {
    plan.entries.iter().map(|e| e.name.as_str()).collect()
}

#[test]
fn exclusions_follow_the_options() {
    let root = tempfile::tempdir().unwrap();
    let (project, _) = tree(root.path());
    let inputs = [project];
    let mut options = CreateOptions::new(ArchiveFormat::Tar);
    let defaults = plan(&inputs, &options, &never).unwrap();
    assert!(names(&defaults).contains(&"project/.env"));
    assert!(
        !names(&defaults)
            .iter()
            .any(|n| n.contains(".DS_Store") || n.contains("._"))
    );
    options.exclude_hidden = true;
    let visible = plan(&inputs, &options, &never).unwrap();
    assert!(!names(&visible).iter().any(|n| n.contains("/.")));
    options.exclude_hidden = false;
    options.exclude_macos_metadata = false;
    let all = plan(&inputs, &options, &never).unwrap();
    assert!(names(&all).contains(&"project/.DS_Store"));
    assert!(names(&all).contains(&"project/deep/._a"));
}

#[test]
fn links_are_skipped_by_default_and_cycles_terminate() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("p");
    fs::create_dir_all(project.join("sub")).unwrap();
    fs::write(project.join("sub/f"), "x").unwrap();
    symlink("..", project.join("sub/up")).unwrap();
    symlink("sub/f", project.join("alias")).unwrap();
    symlink("loop", project.join("loop")).unwrap();
    let mut options = CreateOptions::new(ArchiveFormat::Tar);
    let skipping = plan(&[project.clone()], &options, &never).unwrap();
    assert_eq!(names(&skipping), ["p/sub/f"]);
    assert_eq!(skipping.skipped.len(), 3);
    options.follow_symlinks = true;
    let following = plan(&[project], &options, &never).unwrap();
    assert_eq!(names(&following), ["p/alias", "p/sub/f"]);
    let reasons: Vec<&str> = following.skipped.iter().map(|s| s.1.as_str()).collect();
    assert!(reasons.contains(&"Link cycle"), "{reasons:?}");
}

#[test]
fn an_archive_too_large_to_open_is_never_published() {
    let root = tempfile::tempdir().unwrap();
    let big = root.path().join("big.bin");
    fs::File::create(&big)
        .unwrap()
        .set_len((128 << 20) + 1)
        .unwrap();
    let wanted = root.path().join("big.zip");
    let options = CreateOptions::new(ArchiveFormat::Zip(ZipMethod::Store));
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = finish(
        &mut queue,
        job(vec![big], wanted.clone(), options, Collision::Refuse),
    );
    let outcomes = format!("{:?}", queue.get(id).unwrap().outcomes());
    assert!(outcomes.contains("128 MiB"), "{outcomes}");
    assert!(!wanted.exists());
    assert_eq!(leftovers(root.path()), ["big.bin"]);
}

#[test]
fn caps_refuse_the_whole_archive() {
    let root = tempfile::tempdir().unwrap();
    let (project, _) = tree(root.path());
    let mut options = CreateOptions::new(ArchiveFormat::Tar);
    options.budget.entries = 2;
    assert!(plan(&[project.clone()], &options, &never).is_err());
    options.budget = Budget {
        entries: 100,
        expanded: 100,
    };
    assert!(plan(&[project], &options, &never).is_err());
}

#[test]
fn roots_are_named_apart_and_nested_picks_are_not_doubled() {
    let root = tempfile::tempdir().unwrap();
    for folder in ["one", "two"] {
        fs::create_dir(root.path().join(folder)).unwrap();
        fs::write(root.path().join(folder).join("same.txt"), folder).unwrap();
    }
    let inputs = [
        root.path().join("one/same.txt"),
        root.path().join("two/same.txt"),
        root.path().join("two"),
    ];
    let options = CreateOptions::new(ArchiveFormat::Tar);
    let planned = plan(&inputs, &options, &never).unwrap();
    assert_eq!(names(&planned), ["same.txt", "two/same.txt"]);
}

#[test]
fn default_names() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("v1.2");
    fs::create_dir(&folder).unwrap();
    let file = root.path().join("notes.md");
    let gz = ArchiveFormat::TarGz;
    assert_eq!(
        default_archive_path(std::slice::from_ref(&folder), gz),
        root.path().join("v1.2.tar.gz")
    );
    assert_eq!(
        default_archive_path(std::slice::from_ref(&file), gz),
        root.path().join("notes.tar.gz")
    );
    assert_eq!(
        default_archive_path(&[folder, file], gz),
        root.path().join("Archive.tar.gz")
    );
}

fn finish(queue: &mut JobQueue, job: Job) -> crate::jobs::JobId {
    let id = queue.enqueue(job, 0);
    for run in queue.start_ready(0) {
        let id = run.id();
        queue.finish(id, run.run(), 1);
    }
    id
}

fn leftovers(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_job_reports_unreadable_files_and_never_replaces() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("p");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("ok"), "fine").unwrap();
    fs::write(folder.join("locked"), "no").unwrap();
    fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0)).unwrap();
    let wanted = root.path().join("p.tar.gz");
    fs::write(&wanted, "mine").unwrap();
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let options = CreateOptions::new(ArchiveFormat::TarGz);
    let id = finish(
        &mut queue,
        job(
            vec![folder],
            wanted.clone(),
            options,
            Collision::NumberFrom(1),
        ),
    );
    let record = queue.get(id).unwrap();
    assert_eq!(record.state(), JobState::Succeeded);
    assert!(record.message().unwrap().contains("1 skipped (locked"));
    assert_eq!(fs::read(&wanted).unwrap(), b"mine");
    let made = root.path().join("p-1.tar.gz");
    assert_eq!(unpack(&made, None).keys().collect::<Vec<_>>(), ["p/ok"]);
    assert_eq!(leftovers(root.path()), ["p", "p-1.tar.gz", "p.tar.gz"]);
}

#[test]
fn cancelling_mid_write_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (project, _) = tree(root.path());
    for format in every_format() {
        let stage_dir = tempfile::tempdir().unwrap();
        let options = CreateOptions::new(format);
        let planned = plan(&[project.clone()], &options, &never).unwrap();
        // Cancel once content has started to flow.
        let started = AtomicUsize::new(0);
        let result = write(
            &planned.entries,
            &options,
            &stage_dir.path().join("partial"),
            &|| started.load(Ordering::Relaxed) > 0,
            &mut |_| {
                started.fetch_add(1, Ordering::Relaxed);
            },
        );
        assert!(result.unwrap_err().contains("Cancelled"), "{format:?}");
    }
    let wanted = root.path().join("never.zip");
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let options = CreateOptions::new(ArchiveFormat::Zip(ZipMethod::Deflate));
    let id = queue.enqueue(job(vec![project], wanted, options, Collision::Refuse), 0);
    let runs = queue.start_ready(0);
    queue.cancel(id, 0);
    for run in runs {
        queue.finish(id, run.run(), 1);
    }
    assert_eq!(queue.get(id).unwrap().state(), JobState::Cancelled);
    assert_eq!(leftovers(root.path()), ["project"]);
}

#[test]
fn a_packed_batch_writes_one_zip_and_nothing_else() {
    use crate::convert::{
        BatchRequest, BatchSource, FormatId, OperationKind, OutputPolicy, plan_batch,
    };
    let root = tempfile::tempdir().unwrap();
    let inputs = root.path().join("in");
    fs::create_dir(&inputs).unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::new(4, 4).save(inputs.join(name)).unwrap();
    }
    fs::write(inputs.join("broken.png"), "not an image").unwrap();
    let sources: Vec<BatchSource> = ["a.png", "b.png", "broken.png"]
        .iter()
        .map(|n| BatchSource::probe(&inputs.join(n)))
        .collect();
    let request = BatchRequest {
        operation: OperationKind::Convert,
        target: Some(FormatId::Jpeg),
        values: Default::default(),
        output: OutputPolicy::Sibling,
    };
    let plan = plan_batch(
        &sources,
        &request,
        &crate::tools::ToolCapabilities::default(),
    );
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let id = finish(
        &mut queue,
        plan.into_packed_job(crate::tools::registry()).unwrap(),
    );
    let record = queue.get(id).unwrap();
    assert_eq!(record.state(), JobState::CompletedWithErrors);
    assert_eq!(
        leftovers(&inputs),
        ["Converted.zip", "a.png", "b.png", "broken.png"]
    );
    let packed = unpack(&inputs.join("Converted.zip"), None);
    assert_eq!(packed.keys().collect::<Vec<_>>(), ["a.jpg", "b.jpg"]);
}

#[test]
fn numbered_names_keep_compound_tar_extensions() {
    let root = tempfile::tempdir().unwrap();
    let staged = root.path().join("s");
    fs::write(&staged, "x").unwrap();
    let wanted = root.path().join("a.tar.zst");
    fs::write(&wanted, "mine").unwrap();
    let made = crate::jobs::publish_no_clobber(&staged, &wanted, Collision::NumberFrom(1)).unwrap();
    assert_eq!(made, root.path().join("a-1.tar.zst"));
}

/// #614: whatever Create Archive accepts must open again, including past the
/// 64 MiB an ordinary preview would hold in memory.
#[test]
fn an_archive_over_64_mib_expanded_lists_previews_and_extracts() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("big");
    fs::create_dir(&folder).unwrap();
    let block = vec![0u8; 33 << 20];
    fs::write(folder.join("one.bin"), &block).unwrap();
    fs::write(folder.join("two.bin"), &block).unwrap();
    fs::write(folder.join("z-note.txt"), "after the bulk").unwrap();
    for format in ArchiveFormat::CONTAINERS {
        let mut options = CreateOptions::new(format);
        options.level = Level::Fast;
        let out = make(root.path(), &[folder.clone()], &options);
        let listed = listing(&out, None);
        assert!(listed.contains("big/two.bin"), "{format:?}: {listed}");
        let request = Request {
            mode: crate::pager::Mode::Archive(Some("big/z-note.txt".into())),
            ..Request::default()
        };
        let shown = read(&out, &request, None, Default::default()).unwrap();
        assert_eq!(shown.text, "after the bulk", "{format:?}");
        let found = unpack(&out, None);
        assert_eq!(found["big/two.bin"].len(), block.len(), "{format:?}");
    }
}
