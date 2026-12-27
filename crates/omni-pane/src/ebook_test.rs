//! Windowed tests for e-book creation, rich EPUB PDF, FB2 and comics (#635).

use std::cell::RefCell;
use std::io::Write as _;
use std::path::Path;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::FormatId;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::tab_view::TabView;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn harness(cx: &mut TestAppContext, name: &str, bytes: &[u8]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        dir,
    }
}

impl Harness {
    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn confirm(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.convert_sheet_run(window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!cx.update(|cx| JobManager::global(cx).read(cx).has_active()));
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

    fn selected(&self, cx: &mut TestAppContext) -> Option<FormatId> {
        cx.update(|cx| match self.workspace.read(cx).overlay() {
            Some(Overlay::Convert(sheet)) => sheet.selected_target,
            _ => panic!("ConvertSheet did not open"),
        })
    }
}

fn cbz() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, width) in [("2.png", 20), ("10.png", 30)] {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, 8, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&png.into_inner()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn image(command: ImageViewCommand) -> Command {
    Command::Viewer(ViewerCommand::Image(command))
}

#[gpui::test]
fn comics_page_read_only_and_export(cx: &mut TestAppContext) {
    let bytes = cbz();
    let h = harness(cx, "a.cbz", &bytes);
    let view = cx.update(|cx| {
        let ws = h.workspace.read(cx);
        let Some(TabView::Image(view)) = ws.views.get(&ws.state.current()) else {
            panic!("a comic opens in the image viewer");
        };
        view.clone()
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.page_count(), Some(2));
        assert!(view.shows_tiff_rail());
        assert!(!view.offers(ImageViewCommand::RotateViewCw, cx));
        assert!(view.offers(ImageViewCommand::NextPage, cx));
    });
    h.run(cx, image(ImageViewCommand::RotateViewCw));
    assert!(!cx.update(|cx| view.read(cx).is_dirty()));
    h.run(cx, image(ImageViewCommand::NextPage));
    cx.update(|cx| {
        assert_eq!(view.read(cx).pixel_job().unwrap().dimensions, (30, 8));
    });

    h.run(cx, image(ImageViewCommand::ExportAllPages));
    let first = image::open(h.dir.path().join("a-001.png")).unwrap();
    assert_eq!(first.width(), 20);
    assert!(h.dir.path().join("a-002.png").exists());

    h.run(cx, image(ImageViewCommand::ExportAsPdf));
    assert_eq!(h.selected(cx), Some(FormatId::Pdf));
    h.confirm(cx);
    let pdf = std::fs::read(h.dir.path().join("a.pdf")).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    assert_eq!(std::fs::read(h.dir.path().join("a.cbz")).unwrap(), bytes);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn markdown_exports_as_epub_and_the_book_exports_rich_pdf(cx: &mut TestAppContext) {
    let h = harness(
        cx,
        "draft.md",
        "# Uno 漢字\n\ntext\n\n# Dos\n\nmore\n".as_bytes(),
    );
    assert!(h.offers(cx, "Export as EPUB…"));
    h.run(cx, Command::ExportEpub);
    assert_eq!(h.selected(cx), Some(FormatId::Epub));
    h.confirm(cx);
    let path = h.dir.path().join("draft.epub");
    let book = omni_core::pager::epub_book(&path, &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(book.title.as_deref(), Some("draft"));
    assert_eq!(book.chapters.len(), 2);

    let epub = std::fs::read(path).unwrap();
    let h = harness(cx, "book.epub", &epub);
    assert!(h.offers(cx, "Export as Rich Formatted PDF…"));
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Epub(
            crate::viewer_commands::EpubCommand::ExportRichPdf,
        )),
    );
    assert_eq!(h.selected(cx), Some(FormatId::Pdf));
    h.confirm(cx);
    assert!(h.dir.path().join("book.pdf").exists());
    let seen = crate::web_pdf::seen::DOCUMENTS.lock().unwrap();
    assert!(
        seen.iter()
            .any(|(_, html)| html.contains("<h1>Uno 漢字</h1>"))
    );
}

#[gpui::test]
fn fictionbooks_open_in_the_book_reader(cx: &mut TestAppContext) {
    let fb2 = "<?xml version=\"1.0\"?><FictionBook><description><title-info><book-title>Saga</book-title></title-info></description><body><section><title><p>One</p></title><p>Words</p></section></body></FictionBook>";
    let h = harness(cx, "saga.fb2", fb2.as_bytes());
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        let Some(TabView::Epub(view)) = ws.views.get(&ws.state.current()) else {
            panic!("FB2 opens in the EPUB reader");
        };
        assert!(view.read(cx).reader().is_some());
    });
    assert!(h.offers(cx, "Export as EPUB…"));
    h.run(cx, Command::ExportEpub);
    h.confirm(cx);
    assert!(h.dir.path().join("saga.epub").exists());
}
