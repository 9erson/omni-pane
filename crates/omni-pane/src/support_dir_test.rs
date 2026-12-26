//! Test builds must never read or write the user's real app data.

#[test]
fn unredirected_stores_stay_out_of_the_real_home() {
    let real = std::env::home_dir().expect("home folder");
    let real = real.join("Library/Application Support");

    for path in [
        crate::support(),
        crate::settings_file(),
        crate::presets_ui::presets_file(),
        crate::files::signatures_dir(),
        crate::files::reader_prefs_dir(),
        crate::files::pins_file(),
        crate::files::explorer_state_file(),
    ] {
        assert!(!path.starts_with(&real), "{}", path.display());
    }
}
