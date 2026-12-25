//! Windowed tests for `Generate Thumbnail…` and `Create Contact Sheet…`
//! (#643): gating, the Explorer selection and viewer paths, and the job.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::OptionValue;
use omni_core::jobs::JobState;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
    _temp: tempfile::TempDir,
}

/// A blank PDF with `pages` square pages.
fn pdf(pages: usize) -> Vec<u8> {
    let kids: String = (0..pages).map(|i| format!("{} 0 R ", i + 3)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>"),
    ];
    objects.extend((0..pages).map(|_| {
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources <<>> >>".to_owned()
    }));
    let mut out = String::from("%PDF-1.7\n");
    let mut offsets = String::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let (xref, size) = (out.len(), objects.len() + 1);
    out.push_str(&format!("xref\n0 {size}\n0000000000 65535 f \n{offsets}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
    out.into_bytes()
}

/// A workspace showing `open` (`""` for the folder itself).
fn harness(cx: &mut TestAppContext, open: &str) -> Harness {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    image::RgbaImage::from_pixel(60, 40, image::Rgba([1, 2, 3, 255]))
        .save(dir.join("photo.png"))
        .unwrap();
    std::fs::write(dir.join("doc.pdf"), pdf(3)).unwrap();
    std::fs::write(
        dir.join("clip.mp4"),
        include_bytes!("../../omni-core/src/video_convert/testdata/clip.mp4"),
    )
    .unwrap();
    std::fs::write(dir.join("notes.txt"), "plain").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let shown = if open.is_empty() {
        dir.clone()
    } else {
        dir.join(open)
    };
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), vec![shown], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        dir,
        _temp: temp,
    }
}

impl Harness {
    fn select(&self, cx: &mut TestAppContext, names: &[&str]) {
        let paths: Vec<PathBuf> = names.iter().map(|n| self.dir.join(n)).collect();
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab")
                .clone();
            files.update(cx, |files, _| files.select_paths_for_test(&paths));
        });
        cx.run_until_parked();
    }

    fn offers(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .iter()
                    .any(|(l, _)| l == label)
            })
            .unwrap()
    }

    /// Run `command`, set `values` on the sheet, submit, and return the
    /// finished job's state.
    fn submit(
        &self,
        cx: &mut TestAppContext,
        command: Command,
        values: &[(&'static str, OptionValue)],
    ) -> JobState {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| {
                    ws.run(command, window, cx);
                    assert!(matches!(ws.overlay(), Some(Overlay::Convert(_))));
                    for (key, value) in values {
                        ws.convert_set_value(key, value.clone(), cx);
                    }
                    ws.convert_sheet_run(window, cx);
                    assert!(ws.overlay().is_none(), "the sheet refused to run");
                })
            })
            .unwrap();
        cx.run_until_parked();
        let jobs = cx.update(JobManager::global);
        cx.update(|cx| {
            let record = jobs.read(cx).queue().recent().next().expect("finished job");
            record.state()
        })
    }

    fn size(&self, name: &str) -> (u32, u32) {
        image::image_dimensions(self.dir.join(name)).unwrap()
    }

    fn bytes(&self) -> Vec<Vec<u8>> {
        ["photo.png", "doc.pdf", "clip.mp4"]
            .map(|n| std::fs::read(self.dir.join(n)).unwrap())
            .to_vec()
    }
}

#[gpui::test]
fn a_mixed_selection_gets_one_thumbnail_each(cx: &mut TestAppContext) {
    let h = harness(cx, "");
    h.select(cx, &["notes.txt"]);
    assert!(!h.offers(cx, "Generate Thumbnail…"));
    h.select(cx, &["photo.png", "doc.pdf", "clip.mp4", "notes.txt"]);
    assert!(h.offers(cx, "Generate Thumbnail…"));
    assert!(h.offers(cx, "Create Contact Sheet…"));
    let originals = h.bytes();

    let state = h.submit(cx, Command::GenerateThumbnail, &[]);
    assert_eq!(state, JobState::Succeeded);
    // macOS decodes the video; PDFs need the bundled pdfium.
    if cfg!(target_os = "macos") {
        for name in ["photo", "doc", "clip"] {
            assert_eq!(h.size(&format!("{name}-thumbnail.png")), (400, 300));
        }
    }
    assert_eq!(h.bytes(), originals);
}

#[gpui::test]
fn a_pdf_tab_sheets_its_pages_and_reports_truncation(cx: &mut TestAppContext) {
    let h = harness(cx, "doc.pdf");
    assert!(h.offers(cx, "Create Contact Sheet…"));
    let state = h.submit(
        cx,
        Command::CreateContactSheet,
        &[
            ("max_tiles", OptionValue::Int(2)),
            ("labels", OptionValue::Bool(false)),
        ],
    );
    assert_eq!(state, JobState::Succeeded);
    // Two 240×180 tiles with 12 px around each.
    assert_eq!(h.size("doc-contact-sheet.png"), (516, 204));
    let jobs = cx.update(JobManager::global);
    let message = cx.update(|cx| {
        let record = jobs.read(cx).queue().recent().next().unwrap();
        record.message().map(str::to_owned)
    });
    assert!(
        message.unwrap_or_default().contains("Showing 2 of 3"),
        "truncation is announced"
    );
}

#[gpui::test]
fn an_image_tab_thumbnail_takes_the_form_size_without_overwriting(cx: &mut TestAppContext) {
    let h = harness(cx, "photo.png");
    std::fs::write(h.dir.join("photo-thumbnail.png"), "mine").unwrap();
    let state = h.submit(
        cx,
        Command::GenerateThumbnail,
        &[
            ("width", OptionValue::Int(32)),
            ("height", OptionValue::Int(32)),
        ],
    );
    assert_eq!(state, JobState::Succeeded);
    assert_eq!(h.size("photo-thumbnail-1.png"), (32, 32));
    assert_eq!(
        std::fs::read(h.dir.join("photo-thumbnail.png")).unwrap(),
        b"mine"
    );
}
