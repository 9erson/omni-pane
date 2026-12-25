//! The palette, the right-click menus, File > Export and the command runner
//! give one answer about a tab (#692). Each test puts a tab in a state and
//! compares what the surfaces offer.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::{Id, Store};

use crate::commands::Command;
use crate::tab_view::TabView;
use crate::viewer_commands::{
    AudioCommand, DocCommand, EpubCommand, ImageViewCommand, PdfCommand, SheetCommand,
    ViewerCommand,
};
use crate::viewer_shell::EXTERNAL_HANDOFF_TAIL;
use crate::{Database, Preferences, Workspace};

pub(crate) struct Harness {
    pub(crate) window: gpui::WindowHandle<gpui_component::Root>,
    pub(crate) workspace: Entity<Workspace>,
}

/// A fresh temp folder holding `files`, canonicalized.
pub(crate) fn folder(tag: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omni-692-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    dir.canonicalize().unwrap()
}

pub(crate) fn open(cx: &mut TestAppContext, paths: Vec<PathBuf>) -> Harness {
    let h = open_unparked(cx, paths);
    cx.run_until_parked();
    h
}

/// The workspace before any background load has had a chance to run.
pub(crate) fn open_unparked(cx: &mut TestAppContext, paths: Vec<PathBuf>) -> Harness {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    Harness { window, workspace }
}

/// Wait for a background worker to bring a view to the state `done` sees.
#[track_caller]
pub(crate) fn wait_until(cx: &mut TestAppContext, done: impl Fn(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(cx) {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
}

impl Harness {
    pub(crate) fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    pub(crate) fn current(&self, cx: &mut TestAppContext) -> Id {
        cx.update(|cx| self.workspace.read(cx).state.current())
    }

    /// The viewer's own rows the palette and menu bar offer for `tab`, plus
    /// the shared rows acting on its file, in registry order.
    pub(crate) fn offered(&self, cx: &mut TestAppContext, tab: Id) -> Vec<Command> {
        self.window
            .update(cx, |_, window, cx| {
                let workspace = self.workspace.read(cx);
                let gate = workspace.command_gate_for(tab, window, cx);
                crate::command_registry::PALETTE_COMMANDS
                    .iter()
                    .map(|spec| spec.command)
                    .filter(|command| gate.allows(command))
                    .collect()
            })
            .unwrap()
    }

    /// The registry rows of `tab`'s context menu, without the external tail
    /// and the key-binding-only rows.
    pub(crate) fn menu(&self, cx: &mut TestAppContext, tab: Id) -> Vec<Command> {
        let rows = cx.update(|cx| self.workspace.read(cx).views[&tab].menu_rows_for_test(cx));
        rows.into_iter()
            .filter(|command| !EXTERNAL_HANDOFF_TAIL.contains(command))
            .filter(|command| crate::command_registry::palette_label(command).is_some())
            .collect()
    }

    /// The menu carries the palette's rows of the viewer's own family, and
    /// every shared row it shows is one the palette offers.
    #[track_caller]
    pub(crate) fn assert_menu_matches(
        &self,
        cx: &mut TestAppContext,
        tab: Id,
        own: impl Fn(&Command) -> bool,
    ) -> Vec<Command> {
        let offered = self.offered(cx, tab);
        if tab == self.current(cx) {
            self.assert_runner_accepts(cx, &offered);
            self.assert_export_menu_matches(cx);
        }
        let menu = self.menu(cx, tab);
        let expected: Vec<_> = offered.iter().copied().filter(|c| own(c)).collect();
        let shown: Vec<_> = menu.iter().copied().filter(|c| own(c)).collect();
        assert_eq!(shown, expected, "menu and palette rows differ");
        for command in &menu {
            assert!(offered.contains(command), "menu alone offers {command:?}");
        }
        menu
    }

    /// File > Export lists exactly the palette's export rows.
    #[track_caller]
    pub(crate) fn assert_export_menu_matches(&self, cx: &mut TestAppContext) {
        let (menu_bar, palette) = self
            .window
            .update(cx, |_, window, cx| {
                let workspace = self.workspace.read(cx);
                let mut menu_bar: Vec<String> = workspace
                    .export_rows(window, cx)
                    .into_iter()
                    .map(|(label, _)| label.to_owned())
                    .collect();
                let mut palette: Vec<String> = workspace
                    .palette_matches(window, cx)
                    .into_iter()
                    .filter(|(_, command)| crate::command_registry::is_export(command))
                    .map(|(label, _)| label)
                    .collect();
                menu_bar.sort();
                palette.sort();
                (menu_bar, palette)
            })
            .unwrap();
        assert_eq!(menu_bar, palette, "File > Export and the palette differ");
    }

    #[track_caller]
    pub(crate) fn assert_runner_accepts(&self, cx: &mut TestAppContext, offered: &[Command]) {
        let refused: Vec<Command> = self
            .window
            .update(cx, |_, window, cx| {
                let workspace = self.workspace.read(cx);
                offered
                    .iter()
                    .copied()
                    .filter(|command| !workspace.accepts(command, None, window, cx))
                    .collect()
            })
            .unwrap();
        assert!(refused.is_empty(), "offered but refused: {refused:?}");
    }

    pub(crate) fn pdf(&self, cx: &mut TestAppContext) -> Entity<crate::pdf::PdfView> {
        cx.update(|cx| {
            let workspace = self.workspace.read(cx);
            let Some(TabView::Pdf(view)) = workspace.views.get(&workspace.state.current()) else {
                panic!("active tab is not a PDF");
            };
            view.clone()
        })
    }
}

pub(crate) fn pdf_bytes() -> Vec<u8> {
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

fn is_pdf(command: &Command) -> bool {
    matches!(command, Command::Viewer(ViewerCommand::Pdf(_)))
}

fn pdf(command: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(command))
}

const MARKUP: [PdfCommand; 4] = [
    PdfCommand::HighlightSelection,
    PdfCommand::UnderlineSelection,
    PdfCommand::StrikeoutSelection,
    PdfCommand::RedactSelection,
];

/// A workspace on a PDF the worker has read, or `None` without PDFium.
pub(crate) fn loaded_pdf(cx: &mut TestAppContext, tag: &str) -> Option<Harness> {
    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return None;
    }
    let dir = folder(tag, &[("a.pdf", &pdf_bytes())]);
    let h = open(cx, vec![dir.join("a.pdf")]);
    let view = h.pdf(cx);
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
    Some(h)
}

fn is_audio(command: &Command) -> bool {
    matches!(
        command,
        Command::Viewer(ViewerCommand::Audio(_)) | Command::MergeAudio | Command::EditAudioMetadata
    )
}

fn is_sheet(command: &Command) -> bool {
    matches!(command, Command::Viewer(ViewerCommand::Sheet(_)))
}

fn audio(command: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(command))
}

fn wav_bytes() -> Vec<u8> {
    let samples: Vec<f32> = (0..4000).map(|i| ((i % 100) as f32) / 200.0).collect();
    omni_core::audio_edit::AudioBuffer::new(8000, 1, samples)
        .encode_wav_pcm16()
        .expect("encode wav")
}

#[gpui::test]
fn regression_audio_artwork_and_source_exports_follow_the_file(cx: &mut TestAppContext) {
    let dir = folder("audio", &[("a.wav", &wav_bytes())]);
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("a.wav")]);
    let tab = h.current(cx);
    let view = cx.update(|cx| {
        h.workspace.read(cx).views[&tab]
            .as_audio()
            .expect("audio tab")
            .clone()
    });
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_probed_for_test()));
    let menu = h.assert_menu_matches(cx, tab, is_audio);
    for command in [
        AudioCommand::ExportArtwork,
        AudioCommand::ExtractAac,
        AudioCommand::RemuxM4a,
        AudioCommand::SplitByMarkers,
    ] {
        assert!(
            !menu.contains(&audio(command)),
            "{command:?} for a bare WAV"
        );
    }

    h.run(cx, audio(AudioCommand::AddMarker));
    let menu = h.assert_menu_matches(cx, tab, is_audio);
    assert!(menu.contains(&audio(AudioCommand::SplitByMarkers)));

    for (format, offered) in [
        ("M4A", AudioCommand::ExtractAac),
        ("AAC", AudioCommand::RemuxM4a),
    ] {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.probed_as_for_test(format, "AAC", true, cx)
            })
        });
        cx.run_until_parked();
        let menu = h.assert_menu_matches(cx, tab, is_audio);
        assert!(menu.contains(&audio(offered)), "{offered:?} for {format}");
        assert!(menu.contains(&audio(AudioCommand::ExportArtwork)));
    }
}

#[gpui::test]
fn spreadsheet_menu_matches_in_every_state(cx: &mut TestAppContext) {
    let dir = folder(
        "sheet",
        &[
            ("a.csv", b"Name,Qty\nWidget,4\n"),
            ("bad.xlsx", b"not a book"),
        ],
    );
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("a.csv")]);
    let tab = h.current(cx);
    let view = cx.update(|cx| {
        h.workspace.read(cx).views[&tab]
            .as_sheet()
            .expect("sheet tab")
            .clone()
    });
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
    let export = Command::Viewer(ViewerCommand::Sheet(SheetCommand::ExportCopy));
    let loaded = h.assert_menu_matches(cx, tab, is_sheet);
    assert!(loaded.contains(&export));
    h.run(
        cx,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    h.assert_menu_matches(cx, tab, is_sheet);

    cx.update(|cx| view.update(cx, |view, cx| view.unload_for_test(cx)));
    cx.run_until_parked();
    let loading = h.assert_menu_matches(cx, tab, is_sheet);
    assert!(!loading.contains(&export));

    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                workspace.open_paths(vec![dir.join("bad.xlsx")], window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let failed = h.current(cx);
    assert_ne!(failed, tab);
    let menu = h.assert_menu_matches(cx, failed, is_sheet);
    assert!(!menu.contains(&export));
}

#[gpui::test]
fn video_menu_matches_the_palette(cx: &mut TestAppContext) {
    let clip = include_bytes!("../../omni-core/src/video_convert/testdata/clip.mp4");
    let dir = folder("video", &[("clip.mp4", clip), ("bad.mkv", b"nope")]);
    cx.executor().allow_parking();
    for name in ["clip.mp4", "bad.mkv"] {
        let h = open(cx, vec![dir.join(name)]);
        let tab = h.current(cx);
        let menu = h.assert_menu_matches(cx, tab, |command| {
            matches!(command, Command::Viewer(ViewerCommand::Video(_)))
        });
        assert!(!menu.is_empty(), "{name}");
    }
}

fn is_image(command: &Command) -> bool {
    matches!(command, Command::Viewer(ViewerCommand::Image(_)))
}

fn is_doc(command: &Command) -> bool {
    matches!(command, Command::Viewer(ViewerCommand::Doc(_)))
}

fn animated_gif(path: &std::path::Path) {
    use image::{Delay, Frame, Rgba, RgbaImage};
    let file = std::fs::File::create(path).unwrap();
    let frames = [[255, 0, 0, 255], [0, 255, 0, 255]].map(|color| {
        Frame::from_parts(
            RgbaImage::from_pixel(4, 4, Rgba(color)),
            0,
            0,
            Delay::from_numer_denom_ms(60_000, 1),
        )
    });
    image::codecs::gif::GifEncoder::new(file)
        .encode_frames(frames)
        .unwrap();
}

#[gpui::test]
fn image_menu_follows_the_images_format_and_pages(cx: &mut TestAppContext) {
    let dir = folder(
        "image",
        &[(
            "scan.tiff",
            include_bytes!("../../omni-core/tests/fixtures/pages.tiff"),
        )],
    );
    animated_gif(&dir.join("a.gif"));
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
        .save(dir.join("still.png"))
        .unwrap();
    std::fs::write(dir.join("bad.png"), b"nope").unwrap();
    cx.executor().allow_parking();
    let next_frame = Command::Viewer(ViewerCommand::Image(ImageViewCommand::NextFrame));
    let next_page = Command::Viewer(ViewerCommand::Image(ImageViewCommand::NextPage));
    for (name, animated, paged) in [
        ("a.gif", true, false),
        ("scan.tiff", false, true),
        ("still.png", false, false),
        ("bad.png", false, false),
    ] {
        let h = open(cx, vec![dir.join(name)]);
        let tab = h.current(cx);
        if name != "bad.png" {
            wait_until(cx, |cx| {
                h.offered(cx, tab)
                    .contains(&Command::Viewer(ViewerCommand::Image(
                        ImageViewCommand::Export,
                    )))
            });
        }
        let menu = h.assert_menu_matches(cx, tab, is_image);
        assert_eq!(menu.contains(&next_frame), animated, "{name}");
        assert_eq!(menu.contains(&next_page), paged, "{name}");
        let offered = h.offered(cx, tab);
        assert_eq!(
            menu.contains(&Command::Convert),
            offered.contains(&Command::Convert),
            "{name}"
        );
        if name == "still.png" {
            assert!(menu.contains(&Command::Convert));
        }
    }
}

#[gpui::test]
fn regression_convert_is_offered_for_odt_and_rtf_and_edits_only_in_edit_mode(
    cx: &mut TestAppContext,
) {
    let dir = folder("doc", &[("bad.docx", b"nope")]);
    cx.executor().allow_parking();
    let bold = Command::Viewer(ViewerCommand::Doc(DocCommand::Bold));
    for name in ["a.docx", "a.odt", "a.rtf", "bad.docx"] {
        let path = dir.join(name);
        if name != "bad.docx" {
            crate::doc_edit_test::write_document(&path, &["alpha"]);
        }
        let h = open(cx, vec![path]);
        let tab = h.current(cx);
        if name != "bad.docx" {
            let view = cx.update(|cx| {
                h.workspace.read(cx).views[&tab]
                    .as_doc()
                    .expect("doc tab")
                    .clone()
            });
            wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
        }
        let menu = h.assert_menu_matches(cx, tab, is_doc);
        assert!(menu.contains(&Command::Convert), "{name}");
        assert!(!menu.contains(&bold), "{name} in preview");
        if name != "bad.docx" {
            h.run(
                cx,
                Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit)),
            );
            let menu = h.assert_menu_matches(cx, tab, is_doc);
            assert!(menu.contains(&bold), "{name} in Edit mode");
        }
    }
}

/// The rows a viewer's menu carries of its own: its sub-enum, or the shared
/// verbs named for its kind of file.
fn own_rows(kind: &str) -> impl Fn(&Command) -> bool {
    move |command| match kind {
        "font" => matches!(
            command,
            Command::Viewer(ViewerCommand::Font(_)) | Command::ExportFont | Command::SubsetFont
        ),
        "slides" => matches!(
            command,
            Command::Viewer(ViewerCommand::Slides(_))
                | Command::ExportSlidesMarkdown
                | Command::ExportSlidesText
                | Command::ExportSlidesMedia
                | Command::ExportSlidesPdf
                | Command::ExportSlidesImages
        ),
        "epub" => matches!(command, Command::Viewer(ViewerCommand::Epub(_))),
        "3d" => matches!(
            command,
            Command::Viewer(ViewerCommand::Model3d(_)) | Command::ExportMesh
        ),
        "score" => matches!(
            command,
            Command::Viewer(ViewerCommand::Score(_))
                | Command::PreviewScore
                | Command::EditScoreSource
                | Command::SplitScore
                | Command::ExtractScore
                | Command::ExportScorePdf
                | Command::ExportScoreMidi
                | Command::ExportScoreMxl
                | Command::TransposeScore
                | Command::ExtractScorePart
                | Command::ExplodeScore
                | Command::ImplodeScore
        ),
        "archive" => crate::command_registry::PALETTE_COMMANDS
            .iter()
            .any(|spec| {
                spec.scope == crate::command_registry::CommandScope::ArchiveListing
                    && spec.command == *command
            }),
        other => panic!("unknown kind {other}"),
    }
}

const CUBE: &[u8] = b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n";

#[gpui::test]
fn the_remaining_viewer_menus_match_loading_loaded_and_failed(cx: &mut TestAppContext) {
    let font = omni_core::fonts::fixtures::minimal_ttf("Omni");
    let deck = omni_core::slides::fixtures::pptx();
    let packed = crate::score_test::packed();
    // A container with no package document.
    let hollow = {
        use std::io::Write as _;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("mimetype", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"application/epub+zip").unwrap();
        zip.finish().unwrap().into_inner()
    };
    let archive = include_bytes!("../../omni-core/src/pager/fixtures/basic.rar");
    let dir = folder(
        "rest",
        &[
            ("face.ttf", &font),
            ("bad.ttf", b"not a font"),
            ("deck.pptx", &deck),
            ("bad.pptx", b"nope"),
            ("cube.obj", CUBE),
            ("bad.glb", b"nope"),
            ("hymn.musicxml", crate::score_test::SCORE.as_bytes()),
            ("hymn.mxl", &packed),
            ("junk.musicxml", b"not a score"),
            ("bad.epub", &hollow),
            ("sample.rar", archive),
        ],
    );
    crate::epub_dispatch_test::write_epub(&dir.join("book.epub"));
    cx.executor().allow_parking();
    for (name, kind) in [
        ("face.ttf", "font"),
        ("bad.ttf", "font"),
        ("deck.pptx", "slides"),
        ("bad.pptx", "slides"),
        ("book.epub", "epub"),
        ("bad.epub", "epub"),
        ("cube.obj", "3d"),
        ("bad.glb", "3d"),
        ("hymn.musicxml", "score"),
        ("hymn.mxl", "score"),
        ("junk.musicxml", "score"),
        ("sample.rar", "archive"),
    ] {
        let h = open_unparked(cx, vec![dir.join(name)]);
        let tab = h.current(cx);
        h.assert_menu_matches(cx, tab, own_rows(kind));
        // Let the loaders, some of them on real threads, finish.
        for _ in 0..50 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let menu = h.assert_menu_matches(cx, tab, own_rows(kind));
        let offered = h.offered(cx, tab);
        match name {
            "hymn.musicxml" => {
                assert!(menu.contains(&Command::PreviewScore));
                assert!(!menu.contains(&Command::ExtractScore));
            }
            "hymn.mxl" => {
                assert!(menu.contains(&Command::ExtractScore));
                assert!(!menu.contains(&Command::PreviewScore));
            }
            "sample.rar" => {
                assert!(!menu.is_empty());
                assert!(
                    !offered
                        .iter()
                        .any(crate::command_registry::requires_loaded_view)
                );
            }
            "cube.obj" => assert!(menu.contains(&Command::ExportMesh)),
            "bad.glb" => assert!(!menu.contains(&Command::ExportMesh)),
            _ => {}
        }
    }
}

#[gpui::test]
fn book_copy_selection_needs_a_live_selection_everywhere(cx: &mut TestAppContext) {
    let dir = folder("copy", &[]);
    crate::epub_dispatch_test::write_epub(&dir.join("book.epub"));
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("book.epub")]);
    let tab = h.current(cx);
    let view = cx.update(|cx| {
        h.workspace.read(cx).views[&tab]
            .as_epub()
            .expect("book tab")
            .clone()
    });
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
    let copy = Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection));
    assert!(
        !h.assert_menu_matches(cx, tab, own_rows("epub"))
            .contains(&copy)
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.epub_selection_set_for_test();
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert!(
        h.assert_menu_matches(cx, tab, own_rows("epub"))
            .contains(&copy)
    );
}

#[gpui::test]
fn regression_pdf_text_markup_needs_a_selection_everywhere(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "markup") else {
        return;
    };
    let tab = h.current(cx);
    let menu = h.assert_menu_matches(cx, tab, is_pdf);
    for command in MARKUP {
        assert!(
            !menu.contains(&pdf(command)),
            "{command:?} without a selection"
        );
    }
    assert!(menu.contains(&pdf(PdfCommand::DeletePages)));

    let view = h.pdf(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.seed_selection_for_test(0, "hello", 0.0, 0.45);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let menu = h.assert_menu_matches(cx, tab, is_pdf);
    for command in MARKUP {
        assert!(menu.contains(&pdf(command)), "{command:?} with a selection");
    }
}

#[gpui::test]
fn protected_pdf_hides_page_edits_and_a_shortcut_says_why(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "protected") else {
        return;
    };
    let tab = h.current(cx);
    let view = h.pdf(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();
    let menu = h.assert_menu_matches(cx, tab, is_pdf);
    for command in [
        PdfCommand::DeletePages,
        PdfCommand::RotatePagesLeft,
        PdfCommand::AddStickyNote,
    ] {
        assert!(
            !menu.contains(&pdf(command)),
            "{command:?} on a protected PDF"
        );
    }

    h.run(cx, pdf(PdfCommand::HighlightSelection));
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).edit_status_for_test(),
            Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER)
        );
    });
}

#[gpui::test]
fn pdf_menus_match_while_loading_and_after_a_failure(cx: &mut TestAppContext) {
    let dir = folder(
        "pdf-states",
        &[("a.pdf", &pdf_bytes()), ("bad.pdf", b"%PDF-1.7")],
    );
    cx.executor().allow_parking();
    let h = open_unparked(cx, vec![dir.join("a.pdf")]);
    let tab = h.current(cx);
    let loading = h.assert_menu_matches(cx, tab, is_pdf);
    assert!(!loading.contains(&pdf(PdfCommand::DeletePages)));
    assert!(!loading.contains(&pdf(PdfCommand::ExportText)));

    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return;
    }
    let h = open(cx, vec![dir.join("bad.pdf")]);
    let tab = h.current(cx);
    let view = h.pdf(cx);
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).has_failed_for_test()));
    let failed = h.assert_menu_matches(cx, tab, is_pdf);
    assert!(!failed.contains(&pdf(PdfCommand::DeletePages)));
}

#[gpui::test]
fn compare_menu_matches(cx: &mut TestAppContext) {
    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return;
    }
    let dir = folder(
        "compare",
        &[
            ("a.pdf", &pdf_bytes()),
            ("b.pdf", &pdf_bytes()),
            ("c.txt", b"c"),
        ],
    );
    let h = open(cx, vec![dir.join("c.txt")]);
    let pair = vec![dir.join("a.pdf"), dir.join("b.pdf")];
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                workspace.run_with_targets(Command::ComparePdfs, Some(pair), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let tab = h.current(cx);
    let menu = h.assert_menu_matches(cx, tab, |command| {
        matches!(command, Command::Viewer(ViewerCommand::Compare(_)))
    });
    assert!(!menu.is_empty());
}

#[gpui::test]
fn media_menus_match_before_loading_and_after_a_failure(cx: &mut TestAppContext) {
    let wav = wav_bytes();
    let clip = include_bytes!("../../omni-core/src/video_convert/testdata/clip.mp4");
    let dir = folder(
        "early",
        &[
            ("a.wav", &wav),
            ("bad.wav", b"nope"),
            ("clip.mp4", clip),
            ("bad.png", b"nope"),
            ("bad.docx", b"nope"),
            ("a.pdf", &pdf_bytes()),
            ("bad.pdf", b"%PDF-1.7"),
            ("c.txt", b"c"),
        ],
    );
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
        .save(dir.join("still.png"))
        .unwrap();
    crate::doc_edit_test::write_document(&dir.join("a.docx"), &["alpha"]);
    cx.executor().allow_parking();
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..50 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    type Own = fn(&Command) -> bool;
    let video: Own = |c| matches!(c, Command::Viewer(ViewerCommand::Video(_)));
    for (name, own) in [
        ("a.wav", is_audio as Own),
        ("bad.wav", is_audio),
        ("clip.mp4", video),
        ("still.png", is_image),
        ("bad.png", is_image),
        ("a.docx", is_doc),
        ("bad.docx", is_doc),
    ] {
        let h = open_unparked(cx, vec![dir.join(name)]);
        let tab = h.current(cx);
        h.assert_menu_matches(cx, tab, own);
        settle(cx);
        h.assert_menu_matches(cx, tab, own);
    }

    if !crate::pdf::engine_available_for_test() {
        eprintln!("skipped: no PDFium library");
        return;
    }
    let compare: Own = |c| matches!(c, Command::Viewer(ViewerCommand::Compare(_)));
    for second in ["a.pdf", "bad.pdf"] {
        let h = open(cx, vec![dir.join("c.txt")]);
        let pair = vec![dir.join("a.pdf"), dir.join(second)];
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |workspace, cx| {
                    workspace.run_with_targets(Command::ComparePdfs, Some(pair), window, cx)
                })
            })
            .unwrap();
        let tab = h.current(cx);
        h.assert_menu_matches(cx, tab, compare);
        settle(cx);
        h.assert_menu_matches(cx, tab, compare);
    }
}

#[gpui::test]
fn opening_a_menu_during_a_view_update_reads_no_workspace(cx: &mut TestAppContext) {
    let dir = folder("reentry", &[("a.pdf", &pdf_bytes())]);
    let h = open(cx, vec![dir.join("a.pdf")]);
    let view = h.pdf(cx);
    cx.update(|cx| {
        h.workspace.update(cx, |_, cx| {
            view.update(cx, |view, _| {
                assert!(!view.menu_state().entries().is_empty());
            })
        })
    });
}

#[gpui::test]
fn an_explicit_target_is_judged_instead_of_the_tab(cx: &mut TestAppContext) {
    let dir = folder("explicit", &[("a.txt", b"a")]);
    let h = open(cx, vec![dir.join("a.txt")]);
    h.run(cx, Command::NewTab);
    let (file, folder) = (dir.join("a.txt"), dir.clone());
    h.window
        .update(cx, |_, window, cx| {
            let workspace = h.workspace.read(cx);
            let accepts = |targets: Option<&[PathBuf]>| {
                workspace.accepts(&Command::Share, targets, window, cx)
            };
            assert!(!accepts(None), "an unsaved buffer has nothing to share");
            assert!(accepts(Some(std::slice::from_ref(&file))));
            assert!(!accepts(Some(std::slice::from_ref(&folder))));
        })
        .unwrap();
}

#[gpui::test]
fn inspector_actions_follow_the_gate(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "inspector") else {
        return;
    };
    let watermark = ("Add Watermark…", pdf(PdfCommand::AddWatermark));
    let offered = |h: &Harness, cx: &mut TestAppContext| {
        h.window
            .update(cx, |_, window, cx| {
                !h.workspace
                    .read(cx)
                    .inspector_actions(vec![watermark], window, cx)
                    .is_empty()
            })
            .unwrap()
    };
    assert!(offered(&h, cx));
    let view = h.pdf(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();
    assert!(!offered(&h, cx));
}

#[gpui::test]
fn regression_a_background_pane_menu_reflects_its_own_tab(cx: &mut TestAppContext) {
    let Some(h) = loaded_pdf(cx, "background") else {
        return;
    };
    let background = h.current(cx);
    h.run(cx, Command::SplitRight);
    let foreground = h.current(cx);
    assert_ne!(background, foreground);
    let view = h.pdf(cx);
    wait_until(cx, |cx| cx.update(|cx| view.read(cx).is_loaded()));
    cx.update(|cx| view.update(cx, |view, cx| view.protect_for_test(cx)));
    cx.run_until_parked();

    let behind = h.assert_menu_matches(cx, background, is_pdf);
    assert!(behind.contains(&pdf(PdfCommand::DeletePages)));
    let front = h.assert_menu_matches(cx, foreground, is_pdf);
    assert!(!front.contains(&pdf(PdfCommand::DeletePages)));
}

/// The other pane's selection is left behind once a background tab's row
/// runs, so its menu is not judged by it.
#[gpui::test]
fn regression_a_background_menu_ignores_the_active_listings_selection(cx: &mut TestAppContext) {
    let dir = folder("selection", &[("x.txt", b"x"), ("y.txt", b"y")]);
    animated_gif(&dir.join("a.gif"));
    let h = open(cx, vec![dir.join("a.gif")]);
    let background = h.current(cx);
    let before = h.menu(cx, background);
    assert!(before.contains(&Command::GenerateThumbnail));

    h.run(cx, Command::SplitRight);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |workspace, cx| {
                let listing = omni_core::Resource::Directory(dir.clone());
                workspace.add(listing, false, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let listing = h.current(cx);
    let files = cx.update(|cx| {
        let view = &h.workspace.read(cx).views[&listing];
        view.as_directory().expect("a listing").clone()
    });
    cx.update(|cx| {
        files.update(cx, |files, cx| {
            files.select_paths_for_test(&[dir.join("x.txt"), dir.join("y.txt")]);
            cx.notify();
        });
        h.workspace.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(h.workspace.read(cx).multi_selection(cx).len(), 2));

    assert_eq!(h.menu(cx, background), before);
    assert!(
        h.offered(cx, background)
            .contains(&Command::GenerateThumbnail)
    );
}

#[gpui::test]
fn regression_an_unsaved_imports_menu_has_no_path_rows(cx: &mut TestAppContext) {
    let dir = folder("import", &[("seed.txt", b"seed")]);
    let h = open(cx, vec![dir.join("seed.txt")]);
    crate::clipboard_import::pasteboard_fixture(vec![(
        "public.png".to_owned(),
        b"\x89PNG\r\n\x1a\npixels".to_vec(),
    )]);
    h.run(cx, Command::NewFromClipboard);
    let tab = h.current(cx);
    cx.update(|cx| assert!(h.workspace.read(cx).is_import(tab)));

    let menu = h.assert_menu_matches(cx, tab, is_image);
    assert!(!menu.contains(&Command::EditMetadata));
}
