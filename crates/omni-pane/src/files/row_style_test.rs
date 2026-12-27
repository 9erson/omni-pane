//! Windowed Explorer row-selection styling tests (#358).
//!
//! Seam: the real `Files` view on both Explorer surfaces (sidebar tree and
//! directory tab) classifies each rendered row through omni-core's pure
//! `explorer_row_style` module. Tests assert the classifier/style contract
//! via `Files::resolved_row_style` and the collapse-to-single
//! `selected_section` sync via the real selection model, over temporary
//! on-disk trees with a seeded Favorites store.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::{ActiveTheme as _, Root};
use omni_core::explorer_row_style::RowSelectionState;
use omni_core::favorites::RowSection;

use super::Files;

struct Host {
    files: Entity<Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

struct Fixture {
    window: gpui::WindowHandle<Root>,
    files: Entity<Files>,
    root: PathBuf,
    sub: PathBuf,
    a: PathBuf,
    b: PathBuf,
    c: PathBuf,
}

/// (root, sub, a.txt, b.txt, c.txt) with `favorites` seeded in the store.
fn setup(tag: &str, favorites: &[PathBuf], cx: &mut TestAppContext) -> Fixture {
    // The Favorites store lives OUTSIDE the browsed root: a store file inside
    // the watched tree would trigger refreshes that reshuffle rows mid-test.
    let base = std::env::temp_dir().join(format!("omni-row-style-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("root/sub")).unwrap();
    std::fs::write(base.join("root/a.txt"), b"a").unwrap();
    std::fs::write(base.join("root/b.txt"), b"b").unwrap();
    std::fs::write(base.join("root/c.txt"), b"c").unwrap();
    let root = omni_core::file_ops::canonical(&base.join("root")).unwrap();
    let sub = root.join("sub");
    let (a, b, c) = (root.join("a.txt"), root.join("b.txt"), root.join("c.txt"));
    let store = base.join("favorites.json");
    omni_core::favorites::Favorites::from_paths(favorites.to_vec())
        .save(&store)
        .unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        super::set_test_state_file(store);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let root0 = root.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root0.clone()], None, window, cx));
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    // Roots start collapsed (#313): expand through the real refresh wiring.
    files.update(cx, |f, cx| {
        f.expanded.insert(root.clone());
        f.refresh(cx);
    });
    cx.run_until_parked();
    Fixture {
        window,
        files,
        root,
        sub,
        a,
        b,
        c,
    }
}

fn row_at(files: &Entity<Files>, cx: &TestAppContext, path: &Path, section: RowSection) -> usize {
    cx.update(|cx| {
        files
            .read(cx)
            .rows
            .iter()
            .position(|r| r.path == path && r.section == section)
            .unwrap_or_else(|| panic!("row {path:?} in {section:?} is rendered"))
    })
}

/// The classifier state of the row at (`path`, `section`).
fn state_of(
    files: &Entity<Files>,
    cx: &TestAppContext,
    path: &Path,
    section: RowSection,
) -> RowSelectionState {
    let i = row_at(files, cx, path, section);
    cx.update(|cx| {
        let f = files.read(cx);
        f.row_selection_state(&f.rows[i])
    })
}

fn y_of(files: &Entity<Files>, cx: &TestAppContext, path: &Path, section: RowSection) -> f32 {
    44.0 + 24.0 * row_at(files, cx, path, section) as f32 + 2.0
}

fn click(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<Files>,
    cx: &mut TestAppContext,
    path: &Path,
    section: RowSection,
    platform: bool,
    shift: bool,
) {
    let y = y_of(files, cx, path, section);
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(gpui::px(60.0), gpui::px(y));
    let mods = gpui::Modifiers {
        platform,
        shift,
        ..Default::default()
    };
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: mods,
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 1,
        modifiers: mods,
    });
    cx.run_until_parked();
}

#[gpui::test]
fn sidebar_rows_classify_selection_states(cx: &mut TestAppContext) {
    let f = setup("classify", &[], cx);
    // Seed a favorite (the empty `sub` folder) so the Favorites header and
    // band rows render.
    f.files.update(cx, |files, cx| {
        files.toggle_favorite(&f.sub.clone(), cx);
    });
    cx.run_until_parked();
    // The placeholder row must actually exist: expand the empty `sub`
    // folder through the real refresh wiring.
    f.files.update(cx, |files, cx| {
        files.expanded.insert(f.sub.clone());
        files.refresh(cx);
    });
    cx.run_until_parked();

    // Nothing selected: every rendered row — headers, entries, favorites
    // and the `Empty` placeholder — classifies Unselected.
    let states = cx.update(|cx| {
        let files = f.files.read(cx);
        files
            .rows
            .iter()
            .map(|r| (r.path.clone(), r.section, files.row_selection_state(r)))
            .collect::<Vec<_>>()
    });
    assert!(
        states
            .iter()
            .all(|(_, _, s)| *s == RowSelectionState::Unselected),
        "resting rows stay unselected: {states:?}"
    );
    assert!(
        states
            .iter()
            .any(|(p, s, _)| *p == f.sub && matches!(s, RowSection::Favorite)),
        "the favorites band renders (header row present)"
    );

    // Plain click on the workspace a.txt: only that band lights up Primary.
    click(
        &f.window,
        &f.files,
        cx,
        &f.a,
        RowSection::Entry,
        false,
        false,
    );
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Entry),
        RowSelectionState::Primary,
        "the clicked workspace row is the primary selection"
    );
    assert_eq!(
        state_of(&f.files, cx, &f.b, RowSection::Entry),
        RowSelectionState::Unselected
    );
}

#[gpui::test]
fn duplicate_band_single_select_lights_only_the_survivor_band(cx: &mut TestAppContext) {
    let f = setup("dup-band", &[], cx);
    f.files.update(cx, |files, cx| {
        files.toggle_favorite(&f.a.clone(), cx);
    });
    cx.run_until_parked();

    // Plain click the Favorites-band twin of a.txt.
    click(
        &f.window,
        &f.files,
        cx,
        &f.a,
        RowSection::Favorite,
        false,
        false,
    );
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Favorite),
        RowSelectionState::Primary,
        "the selected Favorites-band row highlights"
    );
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Entry),
        RowSelectionState::Unselected,
        "the duplicate workspace band stays dark on a single select"
    );
}

#[gpui::test]
fn multi_select_distinguishes_primary_from_secondary(cx: &mut TestAppContext) {
    let f = setup("multi", &[], cx);
    click(
        &f.window,
        &f.files,
        cx,
        &f.a,
        RowSection::Entry,
        false,
        false,
    );
    click(
        &f.window,
        &f.files,
        cx,
        &f.b,
        RowSection::Entry,
        true,
        false,
    );
    assert_eq!(
        state_of(&f.files, cx, &f.b, RowSection::Entry),
        RowSelectionState::Primary,
        "the last ⌘-clicked row is the multi-selection primary"
    );
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Entry),
        RowSelectionState::MultiSecondary,
        "the other member is secondary"
    );
    assert_eq!(
        state_of(&f.files, cx, &f.c, RowSection::Entry),
        RowSelectionState::Unselected
    );
}

#[gpui::test]
fn command_toggle_down_to_one_syncs_selected_section(cx: &mut TestAppContext) {
    // A plain click on the Favorites band records `Favorite`; ⌘-clicking a
    // workspace-only row moves the primary there; toggling it back off
    // collapses to the duplicated survivor path — the highlight must never
    // disappear, and `selected_section` must name the lit band.
    let f = setup("toggle-collapse", &[], cx);
    f.files.update(cx, |files, cx| {
        files.toggle_favorite(&f.a.clone(), cx);
    });
    cx.run_until_parked();
    click(
        &f.window,
        &f.files,
        cx,
        &f.a,
        RowSection::Favorite,
        false,
        false,
    );
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Favorite),
        RowSelectionState::Primary
    );
    // ⌘-click the workspace-only b.txt: multi-selection, primary moves there.
    click(
        &f.window,
        &f.files,
        cx,
        &f.b,
        RowSection::Entry,
        true,
        false,
    );
    assert_eq!(
        state_of(&f.files, cx, &f.b, RowSection::Entry),
        RowSelectionState::Primary
    );
    // Toggle b.txt back off: the lone survivor is a.txt, which renders in
    // both bands. Exactly one band stays highlighted and the mirror names it.
    click(
        &f.window,
        &f.files,
        cx,
        &f.b,
        RowSection::Entry,
        true,
        false,
    );
    let fav = state_of(&f.files, cx, &f.a, RowSection::Favorite);
    let ws = state_of(&f.files, cx, &f.a, RowSection::Entry);
    assert!(
        matches!(
            (fav, ws),
            (RowSelectionState::Primary, RowSelectionState::Unselected)
                | (RowSelectionState::Unselected, RowSelectionState::Primary)
        ),
        "exactly one band highlights the lone survivor: {fav:?}/{ws:?}"
    );
    cx.update(|cx| {
        let files = f.files.read(cx);
        let expected = if fav == RowSelectionState::Primary {
            RowSection::Favorite
        } else {
            RowSection::Entry
        };
        assert_eq!(
            files.selected_section, expected,
            "selected_section names the highlighted band"
        );
    });
}

#[gpui::test]
fn refresh_pruning_to_one_survivor_keeps_it_highlighted(cx: &mut TestAppContext) {
    let f = setup("prune-survivor", &[], cx);
    f.files.update(cx, |files, cx| {
        files.toggle_favorite(&f.a.clone(), cx);
    });
    cx.run_until_parked();
    // Select {a, b, c} through the real test seam (a multi-selection), then
    // delete b.txt and c.txt externally: the refresh prunes the selection
    // down to the single a.txt survivor in the workspace band.
    f.files.update(cx, |files, _cx| {
        files.select_paths_for_test(&[f.a.clone(), f.b.clone(), f.c.clone()]);
    });
    std::fs::remove_file(&f.b).unwrap();
    std::fs::remove_file(&f.c).unwrap();
    f.files.update(cx, |files, cx| {
        if let Ok(mut cache) = files.cache.lock() {
            cache.invalidate(&f.root.clone());
        }
        files.refresh(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let files = f.files.read(cx);
        assert_eq!(files.selection.len(), 1, "only the survivor remains");
        assert_eq!(
            files.selected_section,
            RowSection::Entry,
            "the survivor's band stays recorded"
        );
    });
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Entry),
        RowSelectionState::Primary,
        "the lone surviving row keeps its highlight"
    );
}

#[gpui::test]
fn directory_tab_marquee_committing_one_row_syncs_selection(cx: &mut TestAppContext) {
    let f = setup("marquee-single", &[], cx);
    // Enter the directory tab surface through real navigation.
    f.files
        .update(cx, |files, cx| files.navigate(f.root.clone(), cx));
    cx.run_until_parked();
    // Select b.txt through the real seam, then commit a marquee over a.txt's
    // row: the multi-selection collapses to the single a.txt survivor.
    f.files.update(cx, |files, cx| {
        files.select(&f.b.clone(), RowSection::Entry, cx);
    });
    let a_index = row_at(&f.files, cx, &f.a, RowSection::Entry);
    f.files.update(cx, |files, cx| {
        files.apply_marquee(a_index..a_index + 1, &[], false, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let files = f.files.read(cx);
        assert_eq!(files.selection.len(), 1);
        assert_eq!(files.selected_section, RowSection::Entry);
    });
    assert_eq!(
        state_of(&f.files, cx, &f.a, RowSection::Entry),
        RowSelectionState::Primary,
        "the marquee-committed survivor highlights"
    );
    assert_eq!(
        state_of(&f.files, cx, &f.b, RowSection::Entry),
        RowSelectionState::Unselected
    );
}

#[gpui::test]
fn directory_tab_rows_resolve_theme_aware_styles(cx: &mut TestAppContext) {
    let f = setup("tab-styles", &[], cx);
    f.files
        .update(cx, |files, cx| files.navigate(f.root.clone(), cx));
    cx.run_until_parked();
    // Single-select a.txt through the real seam (click geometry is covered
    // by the existing click tests; this test pins the resolved styles).
    f.files.update(cx, |files, cx| {
        files.select(&f.a.clone(), RowSection::Entry, cx);
    });
    cx.run_until_parked();

    cx.update(|cx| {
        use omni_core::explorer_row_style::Rgb;
        let muted_rgba = cx.theme().muted_foreground.to_rgb();
        let muted = Rgb::new(muted_rgba.r, muted_rgba.g, muted_rgba.b);
        let files = f.files.read(cx);
        let i = files
            .rows
            .iter()
            .position(|r| r.path == f.a && r.section == RowSection::Entry)
            .unwrap();
        let selected = files.resolved_row_style(&files.rows[i], cx);
        let j = files
            .rows
            .iter()
            .position(|r| r.path == f.b && r.section == RowSection::Entry)
            .unwrap();
        let unselected = files.resolved_row_style(&files.rows[j], cx);
        // The selected row carries an opaque primary-tinted fill and a
        // secondary fg distinct from the ambient muted color; the unselected
        // row keeps the ambient background and muted chrome.
        assert!(selected.bg.is_some(), "selected rows render a fill");
        assert_eq!(
            unselected.bg, None,
            "unselected rows stay on the ambient bg"
        );
        assert_ne!(
            selected.secondary_fg, muted,
            "selected metadata cells leave the muted color"
        );
        assert_eq!(
            unselected.secondary_fg, muted,
            "unselected metadata cells keep muted_foreground"
        );
        assert!(selected.star_fg.is_some(), "selected rows tint the star");
        assert_eq!(unselected.star_fg, None);
    });
}

#[gpui::test]
fn no_accent_edge_border_reaches_rendered_row_styles(cx: &mut TestAppContext) {
    // Selection styling must come from the seam's opaque primary-tinted
    // blends — never from an accent-edge bar, a border, or a raw token
    // substitution. `ResolvedRowStyle` structurally carries no border field
    // (the literal construction pins that), and the selected row's fill is
    // asserted to be exactly the theme `bg`+`primary` blend at the seam's
    // weight, which no accent/background token equals in general.
    let _ = omni_core::explorer_row_style::ResolvedRowStyle {
        bg: None,
        hover_bg: omni_core::explorer_row_style::Rgb::new(0.0, 0.0, 0.0),
        fg: omni_core::explorer_row_style::Rgb::new(0.0, 0.0, 0.0),
        secondary_fg: omni_core::explorer_row_style::Rgb::new(0.0, 0.0, 0.0),
        star_fg: None,
        weight: omni_core::explorer_row_style::LabelWeight::Regular,
        said_open: false,
    };
    let f = setup("no-accent-edge", &[], cx);
    f.files
        .update(cx, |files, cx| files.navigate(f.root.clone(), cx));
    cx.run_until_parked();
    f.files.update(cx, |files, cx| {
        files.select(&f.a.clone(), RowSection::Entry, cx);
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let theme = crate::files::view::theme_palette(cx);
        let (rest_t, hover_t) = if theme.is_dark {
            (0.34, 0.39)
        } else {
            (0.26, 0.31)
        };
        let expected_rest = theme.bg.blend(theme.primary, rest_t);
        let expected_hover = theme.bg.blend(theme.primary, hover_t);
        let files = f.files.read(cx);
        let i = files
            .rows
            .iter()
            .position(|r| r.path == f.a && r.section == RowSection::Entry)
            .unwrap();
        assert_eq!(
            files.row_selection_state(&files.rows[i]),
            RowSelectionState::Primary,
            "the clicked row is primary"
        );
        let style = files.resolved_row_style(&files.rows[i], cx);
        assert_eq!(
            style.bg,
            Some(expected_rest),
            "the selected fill is the seam blend, not a token"
        );
        assert_eq!(
            style.hover_bg, expected_hover,
            "the selected hover deepens via the seam blend"
        );
        // A genuine mix is distinct from both raw tokens, so no accent-edge
        // or background token substitution could satisfy the assertions.
        assert_ne!(style.bg, Some(theme.bg));
        assert_ne!(style.hover_bg, theme.primary);
    });
}
