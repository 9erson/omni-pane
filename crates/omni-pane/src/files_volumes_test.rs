//! Windowed tests for Mounted Volumes following mounts and unmounts (#658)
//! through a fake volume source. A temp folder stands in for the mount point.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::Root;
use omni_core::favorites::RowSection;
use omni_core::sidebar::Volume;

use crate::files::{self, Files, volumes::VolumeSource};

#[derive(Default)]
struct FakeVolumes {
    mounted: Mutex<Vec<PathBuf>>,
    reads: AtomicUsize,
}

impl VolumeSource for FakeVolumes {
    fn volumes(&self) -> Vec<Volume> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.mounted
            .lock()
            .unwrap()
            .iter()
            .map(|path| Volume {
                path: path.clone(),
                name: "Scratch".into(),
                hidden: false,
            })
            .collect()
    }
}

struct Host {
    files: Entity<Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

fn mount(volume: &Path) {
    std::fs::create_dir_all(volume.join("folder")).unwrap();
}

fn tick(cx: &mut TestAppContext) {
    cx.background_executor
        .advance_clock(Duration::from_millis(2100));
    cx.run_until_parked();
}

fn rows(files: &Entity<Files>, cx: &TestAppContext) -> Vec<(PathBuf, RowSection)> {
    cx.update(|cx| files.read(cx).rows_sections_for_test())
}

#[gpui::test]
fn sidebar_follows_mounts_and_unmounts(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-volumes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let volume = dir.join("volume");
    let root = volume.join("folder");
    mount(&volume);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(dir.join("explorer-state.json"));
    });
    let source = Arc::new(FakeVolumes::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let start = root.clone();
    cx.add_window(move |window, cx| {
        let f = cx.new(|cx| Files::new(vec![start], None, window, cx));
        tx.send(f.clone()).unwrap();
        let host = cx.new(|_| Host { files: f.clone() });
        Root::new(host, window, cx)
    });
    let files = rx.recv().unwrap();
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.set_volume_source_for_test(source.clone(), cx);
            f.set_sidebar_visible(true, cx);
        })
    });
    cx.run_until_parked();
    let has_volume =
        |rows: &[(PathBuf, RowSection)]| rows.contains(&(volume.clone(), RowSection::Volume));
    assert!(!has_volume(&rows(&files, cx)));

    let notified = Rc::new(Cell::new(0));
    let count = notified.clone();
    let _observe = cx.update(|cx| cx.observe(&files, move |_, _| count.set(count.get() + 1)));
    tick(cx);
    assert_eq!(notified.get(), 0, "an unchanged list causes no refresh");

    source.mounted.lock().unwrap().push(volume.clone());
    tick(cx);
    assert!(has_volume(&rows(&files, cx)), "a mount appears");

    // Expand the volume, the folder inside it, and keep both kinds of entry.
    cx.update(|cx| {
        files.update(cx, |f, cx| {
            f.toggle_favorite(&root, cx);
            f.expand_for_test(volume.clone(), cx);
            f.expand_for_test(root.clone(), cx);
            f.select(&volume, RowSection::Volume, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.update(|cx| files.read(cx).watched_for_test().contains(&volume)));
    assert!(
        cx.update(|cx| files.read(cx).folder_count_cached_for_test(&root)),
        "descendant folder count is cached before eject"
    );

    std::fs::remove_dir_all(&volume).unwrap();
    source.mounted.lock().unwrap().clear();
    tick(cx);
    let listed = rows(&files, cx);
    assert!(!has_volume(&listed), "an eject removes the row");
    cx.update(|cx| {
        let f = files.read(cx);
        assert_eq!(f.error_for_test(), None, "quietly");
        assert!(f.expanded_dirs().iter().all(|p| !p.starts_with(&volume)));
        assert!(f.watched_for_test().iter().all(|p| !p.starts_with(&volume)));
        assert!(
            !f.folder_count_cached_for_test(&root),
            "eject drops descendant cached folder counts"
        );
        assert_eq!(f.selected(), None);
        assert_eq!(f.roots(), vec![root.clone()]);
        let missing = f.missing_rows_for_test();
        assert_eq!(
            missing,
            vec![root.clone(), root.clone()],
            "favorite and root"
        );
    });

    mount(&volume);
    source.mounted.lock().unwrap().push(volume.clone());
    tick(cx);
    assert!(has_volume(&rows(&files, cx)));
    assert!(cx.update(|cx| files.read(cx).missing_rows_for_test().is_empty()));

    // Hidden sidebar: no polling at all, even on manual refresh.
    cx.update(|cx| files.update(cx, |f, cx| f.set_sidebar_visible(false, cx)));
    cx.run_until_parked();
    let reads = source.reads.load(Ordering::SeqCst);
    source.mounted.lock().unwrap().clear();
    tick(cx);
    tick(cx);
    cx.update(|cx| files.update(cx, |f, cx| f.refresh(cx)));
    cx.run_until_parked();
    assert_eq!(source.reads.load(Ordering::SeqCst), reads);
    assert!(has_volume(&rows(&files, cx)));
    let _ = std::fs::remove_dir_all(&dir);
}
