//! Directory-tab header sorting over a real listing (#503).

use super::listing::{DirSource, FsDirSource, sort_rows};
use omni_core::directory_columns::{ColumnSort, DirectoryColumn};

#[test]
fn a_real_listing_sorts_by_captured_size_and_returns_to_name_order() {
    let dir = std::env::temp_dir().join(format!("omni-sort-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    for (file, len) in [("file10.txt", 1), ("file2.txt", 300), ("a.md", 20)] {
        std::fs::write(dir.join(file), vec![b'x'; len]).unwrap();
    }
    let mut rows = FsDirSource.read_dir(&dir, false, true).unwrap();
    let names = |rows: &[super::listing::Row]| {
        rows.iter()
            .map(|r| crate::name(&r.path))
            .collect::<Vec<_>>()
    };
    let by_name = names(&rows);
    assert_eq!(by_name, ["folder", "a.md", "file2.txt", "file10.txt"]);
    let mut sort = ColumnSort::default();
    sort.click(DirectoryColumn::Size);
    sort_rows(&mut rows, sort);
    assert_eq!(names(&rows), ["folder", "file10.txt", "a.md", "file2.txt"]);
    sort_rows(&mut rows, ColumnSort::default());
    assert_eq!(names(&rows), by_name);
    let _ = std::fs::remove_dir_all(&dir);
}
