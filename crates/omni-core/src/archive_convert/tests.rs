use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::archive_create::{self, ArchiveFormat, CreateOptions, ZipMethod};
use crate::archive_extract::extract_whole;
use crate::convert::{
    BatchRequest, BatchSource, FormatId, OperationKind, OptionValue, OptionValues, OutputPolicy,
    Secret, SourceInfo, batch_targets, plan_batch,
};
use crate::jobs::{Job, JobItemOutcome, JobQueue};
use crate::tools::ToolCapabilities;

const TARGETS: [FormatId; 7] = [
    FormatId::Zip,
    FormatId::SevenZ,
    FormatId::Tar,
    FormatId::TarGz,
    FormatId::TarBz2,
    FormatId::TarXz,
    FormatId::TarZst,
];

fn convert_job(sources: &[PathBuf], target: FormatId, values: &[(&'static str, &str)]) -> Job {
    let sources: Vec<_> = sources.iter().map(|p| BatchSource::probe(p)).collect();
    let values: OptionValues = values
        .iter()
        .map(|(key, text)| (key.to_string(), OptionValue::Secret(Secret::from(*text))))
        .collect();
    plan_batch(
        &sources,
        &BatchRequest {
            operation: OperationKind::Convert,
            target: Some(target),
            values,
            output: OutputPolicy::Sibling,
        },
        &ToolCapabilities::default(),
    )
    .into_job(crate::tools::registry())
}

fn run(job: Job) -> Vec<JobItemOutcome> {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    for run in queue.start_ready(0) {
        let report = run.run();
        queue.finish(id, report, 0);
    }
    queue.get(id).unwrap().outcomes().to_vec()
}

fn outputs(outcomes: &[JobItemOutcome]) -> Vec<PathBuf> {
    outcomes
        .iter()
        .filter_map(|o| match o {
            JobItemOutcome::Written { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

fn reasons(outcomes: &[JobItemOutcome]) -> String {
    outcomes
        .iter()
        .filter_map(|o| match o {
            JobItemOutcome::Skipped { reason, .. } => Some(reason.clone()),
            JobItemOutcome::Failed { message, .. } => Some(message.clone()),
            JobItemOutcome::Written { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every path under the unpacked archive; folders end in `/`.
fn unpack(archive: &Path, password: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let dir = tempfile::tempdir().unwrap();
    let run = extract_whole(
        archive,
        dir.path(),
        password,
        &Default::default(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(run.failed(), 0, "{:?}", run.outcomes);
    let mut found = BTreeMap::new();
    let mut folders = vec![dir.path().to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir.path()).unwrap().to_string_lossy();
            if path.is_dir() {
                folders.push(path.clone());
            } else {
                found.insert(name.into_owned(), fs::read(&path).unwrap());
            }
        }
    }
    found
}

/// An archive of `project/` in `format`, holding junk files and an empty folder.
fn source(dir: &Path, format: ArchiveFormat, password: Option<&str>) -> PathBuf {
    let work = tempfile::tempdir().unwrap();
    let project = work.path().join("project");
    fs::create_dir_all(project.join("deep")).unwrap();
    fs::create_dir(project.join("hollow")).unwrap();
    fs::write(project.join("a.txt"), b"hello ".repeat(500)).unwrap();
    fs::write(project.join("deep/b.bin"), [0u8, 1, 2, 255]).unwrap();
    fs::write(project.join(".DS_Store"), "kept").unwrap();
    fs::write(project.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(project.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut options = CreateOptions::new(format);
    options.exclude_macos_metadata = false;
    options.password = password.map(Secret::from);
    let out = dir.join(format!("bundle.{}", format.extension()));
    let plan = archive_create::plan(&[project], &options, &|| false).unwrap();
    archive_create::write(&plan.entries, &options, &out, &|| false, &mut |_| {}).unwrap();
    out
}

fn expected() -> Vec<&'static str> {
    vec![
        "project/.DS_Store",
        "project/a.txt",
        "project/deep/b.bin",
        "project/run.sh",
    ]
}

#[test]
fn every_container_repacks_into_every_other_keeping_payloads() {
    for format in ArchiveFormat::CONTAINERS {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path(), format, None);
        let before = fs::read(&input).unwrap();
        let info = SourceInfo::from_path(&input).unwrap();
        let offered: Vec<_> = batch_targets(
            &[BatchSource::probe(&input)],
            OperationKind::Convert,
            &ToolCapabilities::default(),
        )
        .iter()
        .map(|t| t.target)
        .collect();
        assert!(!offered.contains(&info.format), "{format:?}");
        for target in TARGETS {
            if target == info.format {
                continue;
            }
            assert!(offered.contains(&target));
            let outcomes = run(convert_job(std::slice::from_ref(&input), target, &[]));
            assert_eq!(outcomes.len(), 1, "{format:?}->{target:?}: {outcomes:?}");
            let output = &outputs(&outcomes)[0];
            assert_eq!(
                output.file_name().unwrap().to_string_lossy(),
                format!("bundle.{}", target.extension())
            );
            let found = unpack(output, None);
            assert_eq!(found.keys().collect::<Vec<_>>(), expected());
            assert_eq!(found, unpack(&input, None));
            fs::remove_file(output).unwrap();
        }
        assert_eq!(fs::read(&input).unwrap(), before);
        assert_eq!(listing(dir.path()).len(), 1, "no stage left behind");
    }
}

#[test]
fn folders_and_permissions_survive_and_existing_files_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let input = source(dir.path(), ArchiveFormat::TarXz, None);
    fs::write(dir.path().join("bundle.tar.gz"), "mine").unwrap();
    let outcomes = run(convert_job(&[input], FormatId::TarGz, &[]));
    let output = &outputs(&outcomes)[0];
    assert_eq!(output.file_name().unwrap(), "bundle-1.tar.gz");
    assert_eq!(fs::read(dir.path().join("bundle.tar.gz")).unwrap(), b"mine");
    let into = tempfile::tempdir().unwrap();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        fs::File::open(output).unwrap(),
    ));
    tar.unpack(into.path()).unwrap();
    assert!(into.path().join("project/hollow").is_dir());
    let mode = |name: &str| {
        fs::metadata(into.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("project/run.sh"), 0o755);
}

#[test]
fn hostile_and_irregular_entries_are_reported_and_never_escape() {
    let dir = tempfile::tempdir().unwrap();
    let inside = dir.path().join("inside");
    fs::create_dir(&inside).unwrap();
    let input = inside.join("evil.tar.bz2");
    let mut tar = tar::Builder::new(bzip2::write::BzEncoder::new(
        fs::File::create(&input).unwrap(),
        bzip2::Compression::fast(),
    ));
    let mut add = |name: &str, kind: tar::EntryType, body: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(kind);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        if kind == tar::EntryType::Symlink {
            header.set_link_name("/etc/passwd").unwrap();
        }
        header.set_cksum();
        tar.append(&header, body).unwrap();
    };
    add("./", tar::EntryType::Directory, b"");
    add("./ok.txt", tar::EntryType::Regular, b"fine");
    add("../escaped.txt", tar::EntryType::Regular, b"out");
    add("/abs.txt", tar::EntryType::Regular, b"out");
    add("link", tar::EntryType::Symlink, b"");
    tar.into_inner().unwrap().finish().unwrap();

    let outcomes = run(convert_job(&[input], FormatId::Zip, &[]));
    let output = &outputs(&outcomes)[0];
    assert_eq!(unpack(output, None).keys().collect::<Vec<_>>(), ["ok.txt"]);
    let reasons = reasons(&outcomes);
    for wanted in [
        "../escaped.txt: Unsafe path",
        "/abs.txt: Unsafe path",
        "link: Not a regular file",
    ] {
        assert!(reasons.contains(wanted), "{reasons}");
    }
    assert_eq!(listing(dir.path()), ["inside"]);
    assert_eq!(listing(&inside), ["evil.tar.bz2", "evil.zip"]);
}

#[test]
fn rar_and_single_streams_repack() {
    let dir = tempfile::tempdir().unwrap();
    let rar = dir.path().join("basic5.rar");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pager/fixtures");
    fs::copy(fixtures.join("basic5.rar"), &rar).unwrap();
    let stream = dir.path().join("notes.txt.zst");
    fs::write(&stream, zstd::encode_all(&b"one file"[..], 3).unwrap()).unwrap();
    let outcomes = run(convert_job(&[rar, stream], FormatId::Zip, &[]));
    let made = outputs(&outcomes);
    assert_eq!(made.len(), 2, "{outcomes:?}");
    assert_eq!(unpack(&made[0], None)["docs/note.txt"], b"hello rar\n");
    assert_eq!(unpack(&made[1], None)["notes.txt"], b"one file");
}

#[test]
fn passwords_open_sources_and_lock_targets() {
    for format in [
        ArchiveFormat::Zip(ZipMethod::Deflate),
        ArchiveFormat::SevenZ,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path(), format, Some("open sesame"));
        for (given, wanted) in [("", "Password required"), ("nope", "Wrong password")] {
            let values = [("source_password", given)];
            let outcomes = run(convert_job(
                std::slice::from_ref(&input),
                FormatId::Tar,
                &values,
            ));
            assert!(reasons(&outcomes).contains(wanted), "{outcomes:?}");
            assert_eq!(listing(dir.path()).len(), 1);
        }
        let values = [("source_password", "open sesame"), ("password", "new one")];
        let target = match format {
            ArchiveFormat::SevenZ => FormatId::Zip,
            _ => FormatId::SevenZ,
        };
        let outcomes = run(convert_job(&[input], target, &values));
        let output = &outputs(&outcomes)[0];
        assert!(crate::pager::archive_locked(output));
        assert_eq!(unpack(output, Some("new one")).len(), 4);
    }
}

#[test]
fn an_expansion_bomb_stops_at_the_cap_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("bomb.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&input).unwrap());
    for index in 0..=crate::archive_extract::DEFAULT_ENTRIES {
        zip.start_file(format!("{index}"), zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
    let outcomes = run(convert_job(&[input], FormatId::Tar, &[]));
    assert!(outputs(&outcomes).is_empty());
    assert_eq!(listing(dir.path()), ["bomb.zip"]);
}

#[test]
fn cancelling_mid_repack_leaves_only_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("many.zip");
    let mut zip = zip::ZipWriter::new(fs::File::create(&input).unwrap());
    for index in 0..2000 {
        zip.start_file(format!("{index}"), zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
    let mut queue = JobQueue::default();
    let id = queue.enqueue(convert_job(&[input], FormatId::Tar, &[]), 0);
    let run = queue.start_ready(0).remove(0);
    let flag = queue.cancel_flag(id).unwrap();
    let worker = std::thread::spawn(move || run.run());
    // The stage beside the source appears once the repack is under way.
    while listing(dir.path()).len() == 1 && !worker.is_finished() {
        std::thread::yield_now();
    }
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    queue.finish(id, worker.join().unwrap(), 0);
    assert_eq!(listing(dir.path()), ["many.zip"]);
}
