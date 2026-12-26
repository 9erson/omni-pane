//! Explorer baselines that live in the bin-only app crate: a 30k-entry
//! directory-tab open (listing read + default sort) and git status badge
//! refresh against a real temp work tree. Run with
//! `cargo test -p omni-pane perf_baseline -- --nocapture`.

use std::fs;
use std::process::Command;
use std::time::Instant;

fn bench(name: &'static str, warmup: usize, samples: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        f();
        times.push(start.elapsed().as_secs_f64() * 1_000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let min = times[0];
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    println!("perf {name} median_ms={median:.2} p95_ms={p95:.2} min_ms={min:.2} samples={samples}");
}

fn run_git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "perf")
        .env("GIT_AUTHOR_EMAIL", "perf@example.invalid")
        .env("GIT_COMMITTER_NAME", "perf")
        .env("GIT_COMMITTER_EMAIL", "perf@example.invalid")
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn perf_baseline_dir_tab_open_30k_entries() {
    let dir = std::env::temp_dir().join(format!("omni-perf-dir30k-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture dir");
    // 29,000 files + 1,000 folders = 30,000 entries; content is a fixed
    // 4 KiB so the size column has real values.
    let blob = vec![b'x'; 4096];
    for i in 0..29_000u32 {
        fs::write(dir.join(format!("file-{i:05}.txt")), &blob).expect("write entry");
    }
    for i in 0..1_000u32 {
        fs::create_dir_all(dir.join(format!("folder-{i:04}"))).expect("create folder");
    }

    use super::listing::{DirSource as _, FsDirSource, populate_row_details, sort_rows};
    let rows = FsDirSource.read_dir(&dir, false, true).expect("read dir");
    assert_eq!(rows.len(), 30_000, "fixture entry count");
    bench("dir_tab_open_30k_entries_names_only", 1, 5, || {
        let rows = FsDirSource.read_dir(&dir, false, false).expect("read dir");
        assert_eq!(rows.len(), 30_000, "entry count");
    });
    bench("dir_tab_open_30k_entries_hydrate_details", 1, 5, || {
        let mut rows = FsDirSource.read_dir(&dir, false, false).expect("read dir");
        populate_row_details(&mut rows);
        assert_eq!(rows.len(), 30_000, "entry count");
    });
    bench("dir_tab_open_30k_entries", 1, 5, || {
        let mut rows = FsDirSource.read_dir(&dir, false, true).expect("read dir");
        assert_eq!(rows.len(), 30_000, "entry count");
        sort_rows(
            &mut rows,
            omni_core::directory_columns::ColumnSort::default(),
        );
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn perf_baseline_explorer_git_badges() {
    let dir = std::env::temp_dir().join(format!("omni-perf-git-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture dir");
    run_git(&dir, &["init", "--quiet"]);
    let blob = vec![b'x'; 512];
    for i in 0..500u32 {
        fs::write(dir.join(format!("tracked-{i:03}.txt")), &blob).expect("write tracked");
    }
    run_git(&dir, &["add", "-A"]);
    run_git(&dir, &["commit", "--quiet", "-m", "perf fixture"]);
    // 300 modifications + 200 untracked files: a busy work tree.
    for i in 0..300u32 {
        fs::write(dir.join(format!("tracked-{i:03}.txt")), &blob).expect("modify tracked");
    }
    for i in 0..200u32 {
        fs::write(dir.join(format!("untracked-{i:03}.txt")), &blob).expect("write untracked");
    }

    let roots = [dir.clone()];
    let first = super::git_status::badges_for_roots(&roots);
    assert!(first.is_some(), "git available and repo detected");
    let badges = first.expect("badges");
    assert!(!badges.is_empty(), "fixture has status entries");

    bench("explorer_git_badges_500files", 1, 5, || {
        let badges = super::git_status::badges_for_roots(&roots).expect("badges");
        assert!(!badges.is_empty(), "badges present");
    });

    let _ = fs::remove_dir_all(&dir);
}
