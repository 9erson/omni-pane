//! Windowed tests for File > Export (#657): what the active tab lists, that
//! a submenu item runs through the shared dispatch, and what stays in the
//! Inspector's Transforms.

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::Store;
use std::path::{Path, PathBuf};

use crate::commands::{Command, Run};
use crate::tab_view::TabView;
use crate::viewer_commands::{EpubCommand, ImageViewCommand, SheetCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type Window = gpui::WindowHandle<gpui_component::Root>;

const TIFF: &[u8] = include_bytes!("../../omni-core/tests/fixtures/pages.tiff");

fn animated_gif(path: &Path) {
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

fn setup(cx: &mut TestAppContext) -> (Window, Entity<Workspace>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("omni-export-menu-{}", std::process::id()));
    let dir = dir.join(omni_core_unique());
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255]))
        .save(dir.join("a.png"))
        .unwrap();
    std::fs::write(dir.join("notes.txt"), "text").unwrap();
    std::fs::write(dir.join("pages.tiff"), TIFF).unwrap();
    animated_gif(&dir.join("anim.gif"));
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace, dir)
}

fn omni_core_unique() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .to_string()
}

fn open(window: &Window, workspace: &Entity<Workspace>, path: PathBuf, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.open_path(path, false, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

fn export_labels(
    window: &Window,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Vec<&'static str> {
    window
        .update(cx, |_, window, cx| {
            workspace
                .read(cx)
                .export_rows(window, cx)
                .into_iter()
                .map(|(label, _)| label)
                // #644: every file tab also lists its metadata report,
                // which `metadata_export_test` covers.
                .filter(|label| *label != "Export Metadata as JSON…")
                .collect()
        })
        .unwrap()
}

fn inspector_labels(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Vec<&'static str> {
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let current = ws.state.current();
        let image = match ws.views.get(&current) {
            Some(TabView::Image(view)) => Some(view.read(cx)),
            _ => None,
        };
        crate::inspector::inspector_rows(ws.state.tab(current), None, None, None, image)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    })
}

#[gpui::test]
fn export_rows_follow_the_active_tab(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    open(&window, &workspace, dir.join("a.png"), cx);
    let png = [
        "Export…",
        "Export as PDF…",
        "Convert to JPEG",
        "Convert to WebP",
    ];
    assert_eq!(export_labels(&window, &workspace, cx), png);

    // Get Info binds the Inspector elsewhere; File still follows the tab.
    workspace.update(cx, |ws, cx| ws.bind_inspected(dir.join("notes.txt"), cx));
    assert_eq!(export_labels(&window, &workspace, cx), png);

    std::fs::write(dir.join("memo.rtf"), "{\\rtf1 Hello}").unwrap();
    open(&window, &workspace, dir.join("memo.rtf"), cx);
    assert_eq!(export_labels(&window, &workspace, cx).len(), 5);
}

#[gpui::test]
fn animation_rows_appear_once_frames_load_and_leave_the_inspector(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    open(&window, &workspace, dir.join("anim.gif"), cx);
    assert!(export_labels(&window, &workspace, cx).contains(&"Export Current Frame as PNG"));
    let inspector = inspector_labels(&workspace, cx);
    assert!(inspector.is_empty(), "{inspector:?}");
    let toolbar = window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            ws.tab_toolbar(ws.state.current(), window, cx)
        })
        .unwrap()
        .unwrap();
    assert!(toolbar.tools().iter().any(|t| t.label == "Next Frame"));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn multipage_tiff_lists_page_exports_outside_the_inspector(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    open(&window, &workspace, dir.join("pages.tiff"), cx);
    let exports = export_labels(&window, &workspace, cx);
    assert_eq!(
        exports[..2],
        ["Export Current Page", "Export All Pages"],
        "{exports:?}"
    );
    let inspector = inspector_labels(&workspace, cx);
    assert!(inspector.is_empty(), "{inspector:?}");
    let toolbar = window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            ws.tab_toolbar(ws.state.current(), window, cx)
        })
        .unwrap()
        .unwrap();
    assert!(toolbar.tools().iter().any(|t| t.label == "Next Page"));
}

#[gpui::test]
fn submenu_items_and_inspector_transforms_run_through_the_shared_dispatch(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    open(&window, &workspace, dir.join("a.png"), cx);
    let image = |command| Command::Viewer(ViewerCommand::Image(command));
    window
        .update(cx, |_, window, cx| {
            let command = image(ImageViewCommand::ConvertToJpeg);
            window.dispatch_action(Box::new(Run { command }), cx);
        })
        .unwrap();
    cx.run_until_parked();
    let files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let (toasts, mru) = workspace.read_with(cx, |ws, _| {
        let toasts: Vec<_> = ws.toasts.toasts().iter().map(|t| t.text.clone()).collect();
        (toasts, ws.command_mru.rank("Convert to JPEG"))
    });
    assert!(
        dir.join("a.jpg").exists(),
        "the menu item converted {files:?} {toasts:?} {mru:?}"
    );

    open(&window, &workspace, dir.join("a.png"), cx);
    assert!(inspector_labels(&workspace, cx).is_empty());
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(image(ImageViewCommand::Resize50), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let siblings: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("a-") && name.ends_with(".png"))
        .collect();
    assert_eq!(siblings.len(), 1, "the transform wrote its copy");
}

#[gpui::test]
fn export_rows_stat_no_selected_path(cx: &mut TestAppContext) {
    use crate::file_target::STATTED;
    let (window, workspace, dir) = setup(cx);
    open(&window, &workspace, dir.clone(), cx);
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let files = ws.views[&ws.state.current()]
                    .as_directory()
                    .expect("directory tab")
                    .clone();
                window.focus(&gpui::Focusable::focus_handle(files.read(cx), cx), cx);
                let paths = ["a.png", "notes.txt"].map(|n| dir.join(n));
                files.update(cx, |files, _| files.select_paths_for_test(&paths));
                assert!(files.read(cx).selected_paths().len() > 1);
            })
        })
        .unwrap();
    let before = STATTED.get();
    assert!(!export_labels(&window, &workspace, cx).is_empty());
    assert_eq!(STATTED.get(), before);

    // The palette still resolves the selection, once per gate.
    window
        .update(cx, |_, window, cx| {
            workspace.read(cx).palette_matches(window, cx)
        })
        .unwrap();
    assert!(STATTED.get() > before);
}

#[gpui::test]
fn content_rows_are_absent_until_the_content_loads(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    // A signature with nothing behind it: the viewer opens and then fails.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00broken";
    let zip: &[u8] = b"PK\x03\x04\x00broken";
    let workbook: &[u8] =
        b"PK\x03\x04\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0[Content_Types].xml";
    for (name, bytes) in [
        ("bad.png", png),
        ("bad.epub", zip),
        ("bad.docx", zip),
        ("bad.xlsx", workbook),
    ] {
        std::fs::write(dir.join(name), bytes).unwrap();
        open(&window, &workspace, dir.join(name), cx);
        workspace.read_with(cx, |ws, _| {
            let view = &ws.views[&ws.state.current()];
            assert!(
                matches!(
                    view,
                    TabView::Image(_) | TabView::Epub(_) | TabView::Doc(_) | TabView::Sheet(_)
                ),
                "{name} opened in another viewer"
            );
        });
        let exports = export_labels(&window, &workspace, cx);
        assert!(
            exports.iter().all(|label| label.starts_with("Convert to")),
            "{name}: {exports:?}"
        );
    }
}

#[gpui::test]
fn svg_vector_pdf_is_an_export(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    std::fs::write(
        dir.join("logo.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>",
    )
    .unwrap();
    open(&window, &workspace, dir.join("logo.svg"), cx);
    let label = "Export SVG as Vector PDF…";
    assert!(export_labels(&window, &workspace, cx).contains(&label));
    let inspector = inspector_labels(&workspace, cx);
    assert!(!inspector.contains(&label), "{inspector:?}");
}

/// Parks until `ready`, giving real worker threads time to answer.
fn wait_for(
    cx: &mut TestAppContext,
    what: &str,
    mut ready: impl FnMut(&mut TestAppContext) -> bool,
) {
    for _ in 0..200 {
        cx.run_until_parked();
        if ready(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

#[gpui::test]
fn pdf_rows_appear_once_the_document_loads_and_leave_the_inspector(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("bad.pdf"), "not a pdf").unwrap();
    std::fs::write(
        dir.join("doc.pdf"),
        crate::pdf::form_window_tests::build_form_test_pdf(),
    )
    .unwrap();

    open(&window, &workspace, dir.join("bad.pdf"), cx);
    assert!(export_labels(&window, &workspace, cx).is_empty());

    open(&window, &workspace, dir.join("doc.pdf"), cx);
    wait_for(cx, "the PDF", |cx| {
        !export_labels(&window, &workspace, cx).is_empty()
    });
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Export Current Page as PNG",
            "Export All Pages as PNG",
            "Export Page Range as PDF…",
            "Export Rotated PDF Copy…",
            "Export Page Range as PNG…",
            "Export Page Range as JPEG…",
            "Export Page Range as WebP…",
            "Export Pages as Multi-Page TIFF…",
            "Extract Embedded Images…",
            "Export PDF as Markdown…",
            "Export as PDF/A-2b…",
            "Export PDF as DOCX…",
            "Export PDF Tables as XLSX…",
            "Export PDF Tables as CSV…",
            "Export PDF Text as TXT…",
            "Export PDF Annotations as Markdown…",
        ]
    );
    let inspector = inspector_labels(&workspace, cx);
    assert!(!inspector.contains(&"Merge PDF Copies…"), "{inspector:?}");
    assert!(!inspector.contains(&"Edit Permissions…"), "{inspector:?}");
    assert!(!inspector.contains(&"Review PDF OCR…"), "{inspector:?}");
    assert!(inspector.iter().all(|label| !label.starts_with("Export")));
}

fn choose_from_submenu(window: &Window, command: Command, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(Run { command }), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn document_and_book_rows_follow_the_format(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    let mut file = std::fs::File::create(dir.join("note.docx")).unwrap();
    crate::docx_edit::simplified_copy(&mut file, "Hello Omni").unwrap();
    drop(file);
    std::fs::write(dir.join("note.rtf"), "{\\rtf1 Hello}").unwrap();
    crate::epub_dispatch_test::write_epub(&dir.join("book.epub"));

    open(&window, &workspace, dir.join("note.docx"), cx);
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Export as EPUB…",
            "Extract Document Text…",
            "Save Simplified Copy of Word Document…",
            "Export Document as PDF…",
            "Export Document as Markdown…",
            "Export Document as HTML…",
            "Export Document Tables as CSV…",
            "Export Word Media as ZIP…",
        ]
    );
    assert!(!inspector_labels(&workspace, cx).contains(&"Convert…"));
    let has_convert = window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            ws.tab_toolbar(ws.state.current(), window, cx)
                .is_some_and(|tb| tb.tools().iter().any(|t| t.command == Command::Convert))
        })
        .unwrap();
    assert!(has_convert);
    open(&window, &workspace, dir.join("note.rtf"), cx);
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Extract Document Text…",
            "Export Document as PDF…",
            "Export Document as Markdown…",
            "Export Document as HTML…",
            "Export Document Tables as CSV…",
        ]
    );

    open(&window, &workspace, dir.join("book.epub"), cx);
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Export Book as PDF…",
            "Export as Rich Formatted PDF…",
            "Export Book as Text…",
            "Export Book as Markdown…",
            "Export Chapter as Text…",
            "Export Chapter as Markdown…",
        ]
    );
    assert_eq!(inspector_labels(&workspace, cx), ["Convert…"]);

    let out = dir.join("book-out.pdf");
    let chosen = out.clone();
    choose_from_submenu(
        &window,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
        cx,
    );
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_for(cx, "the book PDF", |_| out.exists());
}

/// One second of silent 8 kHz mono PCM.
fn wav_bytes() -> Vec<u8> {
    let data = vec![0u8; 16_000];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend([16, 0, 0, 0, 1, 0, 1, 0]);
    wav.extend(8_000u32.to_le_bytes());
    wav.extend(16_000u32.to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    wav
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn audio_rows_are_limited_to_what_the_source_supports(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("tone.wav"), wav_bytes()).unwrap();
    for (name, container) in [("tone.m4a", "m4af"), ("tone.aac", "adts")] {
        let status = std::process::Command::new("/usr/bin/afconvert")
            .args(["-f", container, "-d", "aac"])
            .arg(dir.join("tone.wav"))
            .arg(dir.join(name))
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
    }
    let common = [
        "Export Audio to WAV",
        "Export Audio to FLAC",
        "Export Audio to AAC in M4A",
        "Export Audio to MP3",
        "Export Audio to Opus",
    ];
    let tagged = ["Export Audio Tags as JSON"];
    for (name, extra) in [
        ("tone.wav", None),
        ("tone.m4a", Some("Extract AAC Stream")),
        ("tone.aac", Some("Remux AAC to M4A")),
    ] {
        let expected: Vec<_> = common.into_iter().chain(extra).chain(tagged).collect();
        open(&window, &workspace, dir.join(name), cx);
        wait_for(cx, name, |cx| {
            export_labels(&window, &workspace, cx) == expected
        });
        assert!(inspector_labels(&workspace, cx).is_empty());
        let toolbar_labels: Vec<String> = window
            .update(cx, |_, window, cx| {
                let ws = workspace.read(cx);
                ws.tab_toolbar(ws.state.current(), window, cx)
                    .map(|tb| tb.tools().into_iter().map(|t| t.label.clone()).collect())
                    .unwrap_or_default()
            })
            .unwrap();
        assert!(toolbar_labels.contains(&"Edit a WAV Copy".to_owned()));
        assert!(toolbar_labels.contains(&"Copy Audio Technical Details".to_owned()));
        // Raw AAC streams carry no tags the editor writes.
        assert_eq!(
            toolbar_labels.contains(&"Edit Audio Metadata…".to_owned()),
            name != "tone.aac"
        );
    }
}

#[gpui::test]
fn editor_rows_follow_the_language_and_leave_the_inspector(cx: &mut TestAppContext) {
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("readme.md"), "# Title").unwrap();
    std::fs::write(dir.join("page.html"), "<p>hi</p>").unwrap();
    std::fs::write(dir.join("data.json"), "[{\"a\":1}]").unwrap();
    std::fs::write(
        dir.join("huge.txt"),
        "x\n".repeat(omni_core::buffers::MAX_EDITABLE_BYTES / 2 + 1),
    )
    .unwrap();

    const EPUB: &str = "Export as EPUB…";
    const CODE: &str = "Export Source as Markdown Code Block…";
    const PDF: &str = "Export as PDF…";
    const TEXT: [&str; 3] = [
        "Export Text with LF…",
        "Export Text with CRLF…",
        "Export Text as UTF-16 LE…",
    ];
    for (name, specific, pdf) in [
        ("notes.txt", &[CODE][..], PDF),
        (
            "readme.md",
            &["Export Markdown as HTML…", "Export Markdown as Plain Text…"],
            "Export Markdown as PDF…",
        ),
        (
            "page.html",
            &[
                "Export HTML as Plain Text…",
                "Export HTML as Markdown…",
                CODE,
            ],
            "Export HTML as PDF…",
        ),
        (
            "data.json",
            &[
                CODE,
                "Export JSON Array as JSON Lines…",
                "Export Records as CSV…",
                "Export Records as TSV…",
                "Export JSON as YAML…",
                "Export JSON as TOML…",
            ],
            PDF,
        ),
    ] {
        open(&window, &workspace, dir.join(name), cx);
        let capture: &[&str] = if name.ends_with(".md") || name.ends_with(".html") {
            &["Capture Page Screenshot…"]
        } else {
            &[]
        };
        assert_eq!(
            export_labels(&window, &workspace, cx),
            [
                if name.ends_with(".json") {
                    &[][..]
                } else {
                    &[EPUB][..]
                },
                specific,
                &TEXT[..],
                &[pdf],
                capture,
            ]
            .concat(),
            "{name}"
        );
        let inspector = cx.update(|cx| {
            let ws = workspace.read(cx);
            let tab = ws.state.tab(ws.state.current());
            let path = dir.join(name);
            let language = omni_core::languages::current_language(Some(&path));
            crate::inspector::inspector_rows(
                tab,
                Some(&language),
                Some(&language),
                Some(&path),
                None,
            )
        });
        assert!(
            inspector
                .iter()
                .all(|(label, _)| !label.starts_with("Export")),
            "{name}: {inspector:?}"
        );
    }

    // The paged view has no buffer to export from.
    open(&window, &workspace, dir.join("huge.txt"), cx);
    assert!(export_labels(&window, &workspace, cx).is_empty());
}

#[gpui::test]
fn directory_terminal_and_model_rows_follow_their_state(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("tri.obj"), "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
    std::fs::write(dir.join("broken.obj"), "f 1 2 3\n").unwrap();

    open(&window, &workspace, dir.clone(), cx);
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Export Folder Listing as CSV…",
            "Export Folder Listing as JSON…",
        ]
    );
    assert!(inspector_labels(&workspace, cx).is_empty());

    open(&window, &workspace, dir.join("broken.obj"), cx);
    assert!(export_labels(&window, &workspace, cx).is_empty());
    open(&window, &workspace, dir.join("tri.obj"), cx);
    wait_for(cx, "the model frame", |cx| {
        export_labels(&window, &workspace, cx) == ["Export Mesh As…", "Export Snapshot as PNG"]
    });

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Terminal, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert!(export_labels(&window, &workspace, cx).is_empty());
    let terminal = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.views[&ws.state.current()]
            .as_terminal()
            .expect("terminal tab")
            .clone()
    });
    terminal.update(cx, |terminal, _| terminal.write_for_test("echo omni\n"));
    wait_for(cx, "selected output", |cx| {
        terminal.update(cx, |terminal, cx| terminal.select_all_for_test(cx));
        !export_labels(&window, &workspace, cx).is_empty()
    });
    assert_eq!(
        export_labels(&window, &workspace, cx),
        [
            "Export Terminal Selection as Text…",
            "Export Terminal Selection as Markdown…",
        ]
    );
}

#[gpui::test]
fn the_spreadsheet_row_opens_the_export_panel_and_never_closes_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("data.csv"), "a,b\n1,2\n").unwrap();
    open(&window, &workspace, dir.join("data.csv"), cx);
    assert_eq!(
        export_labels(&window, &workspace, cx),
        ["Export Spreadsheet Copy…"]
    );
    let sheet = cx.update(|cx| {
        let ws = workspace.read(cx);
        match &ws.views[&ws.state.current()] {
            TabView::Sheet(view) => view.clone(),
            _ => panic!("not a spreadsheet"),
        }
    });
    let command = Command::Viewer(ViewerCommand::Sheet(SheetCommand::ExportCopy));
    assert!(!sheet.read_with(cx, |sheet, _| sheet.export_panel_open()));
    for attempt in ["first run", "already open"] {
        choose_from_submenu(&window, command, cx);
        assert!(
            sheet.read_with(cx, |sheet, _| sheet.export_panel_open()),
            "{attempt}"
        );
    }
}

/// #595: the verb each tab offers, and an export of the unsaved draft that
/// leaves the file, the dirty state and an existing PDF alone.
#[cfg(target_os = "macos")]
#[gpui::test]
fn web_pdf_exports_the_live_draft_beside_the_source(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    for (name, label) in [
        ("notes.txt", "Export as PDF…"),
        ("page.html", "Export HTML as PDF…"),
        ("readme.md", "Export Markdown as PDF…"),
    ] {
        std::fs::write(dir.join(name), "saved text").unwrap();
        open(&window, &workspace, dir.join(name), cx);
        let exports = export_labels(&window, &workspace, cx);
        let offered: Vec<_> = exports.iter().filter(|l| l.ends_with("as PDF…")).collect();
        assert_eq!(offered, [&label], "{name}");
    }

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let TabView::Editor(input) = &ws.views[&ws.state.current()] else {
                    panic!("not an editor");
                };
                input.clone().update(cx, |input, cx| {
                    input.replace("unsaved draft ", window, cx);
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    std::fs::write(dir.join("readme.pdf"), "keep me").unwrap();
    choose_from_submenu(
        &window,
        Command::ExportWebPdf(crate::web_pdf::Surface::Markdown),
        cx,
    );
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no options sheet");
                };
                let keys: Vec<_> = sheet.schema.fields.iter().map(|f| f.key).collect();
                assert_eq!(keys, ["paper", "orientation", "margins", "pages"]);
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    wait_for(cx, "the PDF", |_| dir.join("readme-1.pdf").exists());

    let seen = crate::web_pdf::seen::DOCUMENTS.lock().unwrap();
    let (_, html) = seen
        .iter()
        .find(|(root, _)| *root == dir)
        .expect("a render");
    assert!(html.contains("unsaved draft"), "{html}");
    let read = |name| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("readme.md"), "saved text");
    assert_eq!(read("readme.pdf"), "keep me");
}

/// #633: the screenshot sheet shoots the unsaved draft and leaves the file,
/// and an existing picture, alone.
#[cfg(target_os = "macos")]
#[gpui::test]
fn capture_shoots_the_live_draft_beside_the_source(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("shot.md"), "saved text").unwrap();
    open(&window, &workspace, dir.join("shot.md"), cx);
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let TabView::Editor(input) = &ws.views[&ws.state.current()] else {
                    panic!("not an editor");
                };
                input.clone().update(cx, |input, cx| {
                    input.replace("unshot draft ", window, cx);
                });
            })
        })
        .unwrap();
    cx.run_until_parked();
    std::fs::write(dir.join("shot.png"), "keep me").unwrap();
    choose_from_submenu(&window, Command::CapturePage, cx);
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no options sheet");
                };
                let keys: Vec<_> = sheet.schema.fields.iter().map(|f| f.key).collect();
                assert_eq!(keys, ["area", "scale", "window"]);
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    wait_for(cx, "the screenshot", |_| dir.join("shot-1.png").exists());

    let seen = crate::web_pdf::seen::DOCUMENTS.lock().unwrap();
    assert!(
        seen.iter()
            .any(|(root, html)| *root == dir && html.contains("unshot draft"))
    );
    let read = |name| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("shot.md"), "saved text");
    assert_eq!(read("shot.png"), "keep me");
}

/// #642: the palette command takes an address in the sheet, refuses other
/// schemes, keeps it across targets and offers nothing that would store it.
#[cfg(target_os = "macos")]
#[gpui::test]
fn capture_website_takes_an_address_and_publishes_beside_nothing(cx: &mut TestAppContext) {
    use omni_core::convert::{FormatId, OptionValue};
    cx.executor().allow_parking();
    let (window, workspace, dir) = setup(cx);
    std::fs::write(dir.join("example.test.png"), "keep me").unwrap();
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::CaptureWebsite, window, cx);
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no options sheet");
                };
                assert!(sheet.field_inputs.contains_key("url"));
                assert!(!sheet.can_run(), "an empty address ran");
            })
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay_mut() else {
                    panic!("no options sheet");
                };
                // Keep the test's file out of the real Downloads folder.
                sheet.source.base_path = dir.join("Website.html");
                ws.convert_set_value("url", OptionValue::Text("javascript:alert(1)".into()), cx);
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no options sheet");
                };
                assert!(sheet.error_for("url").is_some());
                assert!(!sheet.can_run());
                let address = "https://example.test/a?token=1";
                ws.convert_set_value("url", OptionValue::Text(address.into()), cx);
                ws.convert_select_target(FormatId::Png, window, cx);
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("no options sheet");
                };
                assert!(sheet.can_run(), "{:?}", sheet.errors);
                assert_eq!(sheet.preview_name(), Some("example.test-1.png"));
            })
        })
        .unwrap();
    cx.run_until_parked();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    assert!(visual.debug_bounds("convert-target-png").is_some());
    assert!(visual.debug_bounds("convert-presets").is_none());
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.convert_sheet_run(window, cx))
        })
        .unwrap();
    wait_for(cx, "the capture", |_| {
        dir.join("example.test-1.png").exists()
    });
    let kept = std::fs::read_to_string(dir.join("example.test.png")).unwrap();
    assert_eq!(kept, "keep me");
}
