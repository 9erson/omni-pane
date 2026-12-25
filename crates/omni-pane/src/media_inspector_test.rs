//! Windowed Inspector tests (#463): structured groups, the explicit Maps
//! handoff, GPS-only removal to a copy or the original, Keywords saves for
//! images and PDFs, and the live selection readout.

use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use omni_core::Store;
use omni_core::image_keywords::read_keywords;
use omni_core::image_location::position;
use std::path::{Path, PathBuf};

use crate::commands::Command;
use crate::media_inspector::KeywordHost as _;
use crate::tab_view::TabView;
use crate::viewer_commands::{ImageViewCommand, PdfCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

const GEOTAGGED: &[u8] = include_bytes!("../../omni-core/tests/fixtures/geotagged.jpg");

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    path: PathBuf,
}

/// `bytes` opened as the active tab with the Inspector showing.
fn harness(cx: &mut TestAppContext, tag: &str, name: &str, bytes: &[u8]) -> Harness {
    let dir = std::env::temp_dir().join(format!("omni-463-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let open = path.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![open], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.state.set_inspector(true);
            cx.notify();
        })
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace,
        path,
    }
}

impl Harness {
    fn run(&self, cx: &mut TestAppContext, command: ViewerCommand) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.run(Command::Viewer(command), window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn image(&self, cx: &mut TestAppContext, command: ImageViewCommand) {
        self.run(cx, ViewerCommand::Image(command));
    }

    fn with_view<T>(
        &self,
        cx: &mut TestAppContext,
        read: impl FnOnce(&TabView, &gpui::App) -> T,
    ) -> T {
        cx.update(|cx| {
            let workspace = self.workspace.read(cx);
            read(&workspace.views[&workspace.state.current()], cx)
        })
    }

    fn rows(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
        self.with_view(cx, |view, cx| view.inspector_metadata(cx))
    }

    fn value(&self, cx: &mut TestAppContext, label: &str) -> Option<String> {
        self.rows(cx)
            .into_iter()
            .find(|(key, _)| key == label)
            .map(|(_, value)| value)
    }

    fn dirty(&self, cx: &mut TestAppContext) -> bool {
        self.with_view(cx, |view, cx| view.is_dirty(cx))
    }

    fn sibling(&self, name: &str) -> PathBuf {
        self.path.with_file_name(name)
    }
}

fn png_bytes() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(40, 30, image::Rgba([200, 30, 30, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[gpui::test]
fn maps_opens_only_on_the_explicit_command(cx: &mut TestAppContext) {
    let h = harness(cx, "maps", "a.jpg", GEOTAGGED);
    for heading in ["EXIF", "TIFF", "IPTC", "JFIF", "GPS"] {
        assert_eq!(h.value(cx, heading).as_deref(), Some(""), "{heading}");
    }
    assert_eq!(h.value(cx, "Latitude").as_deref(), Some("37.774747°"));
    assert_eq!(cx.opened_url(), None, "showing the Inspector stays local");

    h.image(cx, ImageViewCommand::ShowLocationInMaps);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://maps.apple.com/?ll=37.774747,-122.419197&q=Photo%20Location")
    );
}

#[gpui::test]
fn remove_location_writes_a_copy_or_the_confirmed_original(cx: &mut TestAppContext) {
    let h = harness(cx, "strip", "a.jpg", GEOTAGGED);

    h.image(cx, ImageViewCommand::RemoveLocationInfo);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(std::fs::read(&h.path).unwrap(), GEOTAGGED);

    h.image(cx, ImageViewCommand::RemoveLocationInfo);
    cx.simulate_prompt_answer("Save Copy");
    cx.run_until_parked();
    let copy = std::fs::read(h.sibling("a-no-location.jpg")).unwrap();
    assert_eq!(position(&copy), None);
    assert_eq!(std::fs::read(&h.path).unwrap(), GEOTAGGED);

    h.image(cx, ImageViewCommand::RemoveLocationInfo);
    cx.simulate_prompt_answer("Change Original");
    cx.run_until_parked();
    assert_eq!(std::fs::read(&h.path).unwrap(), copy);
    assert_eq!(h.value(cx, "Latitude"), None);
    assert_eq!(h.value(cx, "Make").as_deref(), Some("\"Canon\""));
    assert!(!h.dirty(cx));
}

#[gpui::test]
fn an_externally_changed_original_is_not_overwritten(cx: &mut TestAppContext) {
    let h = harness(cx, "conflict", "a.jpg", GEOTAGGED);
    h.image(cx, ImageViewCommand::RemoveLocationInfo);
    let mut changed = GEOTAGGED.to_vec();
    changed.extend(b"appended elsewhere");
    std::fs::write(&h.path, &changed).unwrap();
    cx.simulate_prompt_answer("Change Original");
    cx.run_until_parked();
    assert_eq!(std::fs::read(&h.path).unwrap(), changed);
}

#[gpui::test]
fn image_keywords_stay_unsaved_until_save_or_copy(cx: &mut TestAppContext) {
    let original = png_bytes();
    let h = harness(cx, "keywords", "a.png", &original);
    let view = h.with_view(cx, |view, _| match view {
        TabView::Image(view) => view.clone(),
        _ => panic!("not an image"),
    });

    // Type into the Inspector field, as a user would.
    let input = h
        .window
        .update(cx, |_, window, cx| {
            let input = view.update(cx, |view, cx| {
                crate::media_inspector::keyword_input(view, window, cx)
            });
            input.update(cx, |input, cx| input.focus(window, cx));
            input
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.run_until_parked();
    visual.simulate_input("harbor");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(cx.update(|cx| input.read(cx).value().to_string()), "");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.keyword_state().draft.list(), ["harbor"]);
            assert!(!view.add_keyword("a,b", cx));
            assert!(view.add_keyword("gone", cx));
            view.remove_keyword(1, cx);
        })
    });
    assert!(h.dirty(cx), "a keyword draft is unsaved content");
    assert_eq!(std::fs::read(&h.path).unwrap(), original);

    h.image(cx, ImageViewCommand::SaveCopy);
    let copy = std::fs::read(h.sibling("a-keywords.png")).unwrap();
    assert_eq!(read_keywords(&copy), ["harbor"]);
    assert_eq!(std::fs::read(&h.path).unwrap(), original);
    assert!(h.dirty(cx));

    h.image(cx, ImageViewCommand::SaveEdits);
    assert_eq!(read_keywords(&std::fs::read(&h.path).unwrap()), ["harbor"]);
    assert!(!h.dirty(cx));

    // A later pixel save re-encodes, and must not drop the saved keywords.
    h.image(cx, ImageViewCommand::RotateViewCw);
    h.image(cx, ImageViewCommand::SaveEdits);
    let saved = std::fs::read(&h.path).unwrap();
    assert_eq!(image::load_from_memory(&saved).unwrap().width(), 30);
    assert_eq!(read_keywords(&saved), ["harbor"]);
}

#[gpui::test]
fn a_keyword_draft_never_follows_the_tab_to_another_image(cx: &mut TestAppContext) {
    let h = harness(cx, "step", "a.png", &png_bytes());
    std::fs::write(h.sibling("b.png"), png_bytes()).unwrap();
    let view = h.with_view(cx, |view, _| match view {
        TabView::Image(view) => view.clone(),
        _ => panic!("not an image"),
    });
    cx.update(|cx| view.update(cx, |view, cx| assert!(view.add_keyword("harbor", cx))));

    h.image(cx, ImageViewCommand::NextImage);
    assert_eq!(h.value(cx, "Name").as_deref(), Some("a.png"));
    assert!(h.dirty(cx));
}

#[gpui::test]
fn the_crop_rectangle_reads_out_live(cx: &mut TestAppContext) {
    let h = harness(cx, "selection", "a.png", &png_bytes());
    assert_eq!(h.value(cx, "Selection"), None);
    h.image(cx, ImageViewCommand::Crop);
    assert_eq!(
        h.value(cx, "Selection").as_deref(),
        Some("40 × 30 px at 0, 0")
    );
}

fn pdf_bytes() -> Vec<u8> {
    let mut pdf = String::from("%PDF-1.7\n");
    let mut offsets = String::new();
    for (i, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources <<>> >>",
    ]
    .iter()
    .enumerate()
    {
        offsets.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 4\n0000000000 65535 f \n{offsets}trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
    pdf.into_bytes()
}

/// Every PDF test shares one PDFium worker, which may be busy with another's.
#[track_caller]
fn wait_until(cx: &mut TestAppContext, done: impl Fn(&mut TestAppContext) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done(cx) {
        assert!(std::time::Instant::now() < deadline, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn pdf_security_rows_and_keyword_save(cx: &mut TestAppContext) {
    let original = pdf_bytes();
    let h = harness(cx, "pdf", "a.pdf", &original);
    wait_until(cx, |cx| h.value(cx, "PDF Security").is_some());
    assert_eq!(h.value(cx, "PDF Security").as_deref(), Some(""));
    assert_eq!(h.value(cx, "Encryption").as_deref(), Some("None"));
    assert_eq!(h.value(cx, "Printing").as_deref(), Some("Allowed"));

    let view = h.with_view(cx, |view, _| match view {
        TabView::Pdf(view) => view.clone(),
        _ => panic!("not a PDF"),
    });
    cx.update(|cx| view.update(cx, |view, cx| assert!(view.add_keyword("tax", cx))));
    assert!(h.dirty(cx));
    assert_eq!(std::fs::read(&h.path).unwrap(), original);

    h.run(cx, ViewerCommand::Pdf(PdfCommand::SaveCopy));
    wait_until(cx, |_| h.sibling("a-keywords.pdf").exists());
    let copy = std::fs::read(h.sibling("a-keywords.pdf")).unwrap();
    assert_eq!(omni_core::pdf_keywords::read_keywords(&copy), ["tax"]);
    assert_eq!(std::fs::read(&h.path).unwrap(), original);

    h.run(cx, ViewerCommand::Pdf(PdfCommand::SaveDocument));
    wait_until(cx, |cx| !h.dirty(cx));
    let saved = std::fs::read(&h.path).unwrap();
    assert_eq!(omni_core::pdf_keywords::read_keywords(&saved), ["tax"]);
    assert!(!h.dirty(cx));
}
