//! Windowed tests for the wrap control in the SVG and 3D source editors
//! (#772): the toolbar and ⌘K offer the shared Toggle Word Wrap command only
//! while the tab's source editor is open, it wraps the source, and toggling
//! never touches the source text, drafts or previews.

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::{Id, Store};

use crate::commands::Command;
use crate::toolbar::test_support::ToolbarExt as _;
use crate::viewer::ImageView;
use crate::viewer_commands::{ImageViewCommand, Model3dCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

fn workspace_window(
    cx: &mut TestAppContext,
    name: &str,
    bytes: &[u8],
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    Entity<Workspace>,
    std::path::PathBuf,
) {
    // A named folder without a cleanup guard: the fixture outlives the
    // test process, so the watcher never sees it vanish.
    let dir = std::env::temp_dir().join(format!(
        "omni-source-wrap-{}-{}",
        name,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    let path = path.canonicalize().unwrap();
    let path_for_window = path.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path_for_window],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    (window, workspace, path)
}

fn current_tab(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Id {
    cx.update(|cx| workspace.read(cx).state.current())
}

/// Let the tab's load and the source split's background reads land.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(50));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn run(
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
    command: Command,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn toolbar_commands(
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
    tab: Id,
    cx: &mut TestAppContext,
) -> Vec<Command> {
    window
        .update(cx, |_, window, cx| {
            workspace
                .read(cx)
                .tab_toolbar(tab, window, cx)
                .map(|toolbar| toolbar.commands())
                .unwrap_or_default()
        })
        .unwrap()
}

fn wrap_offered(
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
    tab: Id,
    cx: &mut TestAppContext,
) -> (bool, bool) {
    window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            let toolbar = ws.tab_toolbar(tab, window, cx);
            let on = toolbar
                .as_ref()
                .is_some_and(|toolbar| toolbar.is_on(Command::ToggleWordWrap));
            let offered = ws
                .command_gate_for(tab, window, cx)
                .allows(&Command::ToggleWordWrap);
            (offered, on)
        })
        .unwrap()
}

const WRAP: Command = Command::ToggleWordWrap;

/// Read a snapshot of the image view's state.
fn image<T>(
    view: &Entity<ImageView>,
    f: impl FnOnce(&ImageView) -> T,
    cx: &mut TestAppContext,
) -> T {
    cx.update(|cx| f(view.read(cx)))
}

/// Read a snapshot of the 3D view's state.
fn model<T>(
    view: &Entity<crate::model3d::ModelView>,
    f: impl FnOnce(&crate::model3d::ModelView) -> T,
    cx: &mut TestAppContext,
) -> T {
    cx.update(|cx| f(view.read(cx)))
}

/// #772: an SVG tab offers the control only while its source editor is
/// open, and toggling wraps the source without touching anything else.
#[gpui::test]
fn svg_source_wrap_follows_the_split_and_toggles_only_drawing(cx: &mut TestAppContext) {
    let svg = b"<svg viewBox=\"0 0 12 12\" width=\"12\" height=\"12\">\
<rect width=\"6\" height=\"6\" fill=\"red\"/></svg>";
    let (window, workspace, path) = workspace_window(cx, "shape.svg", svg);
    settle(cx);
    let tab = current_tab(&workspace, cx);
    let view = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(crate::TabView::Image(view)) => view.clone(),
        _ => panic!("an SVG tab is an image tab"),
    });

    // Source closed: the toolbar has no wrap control and ⌘K agrees.
    assert!(
        !toolbar_commands(&window, &workspace, tab, cx).contains(&WRAP),
        "no wrap control while the source is closed"
    );
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(!offered && !on);

    // Open the source editor: offered and on — the source starts wrapped.
    run(
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::ToggleSvgSource)),
        cx,
    );
    settle(cx);
    assert!(
        image(&view, ImageView::svg_split_open, cx),
        "the split is open"
    );
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && on, "open source offers the control, on");

    // Toggling unwraps only the drawing: no text, no draft, no stale
    // preview, no tab dirty flag.
    let source_before = cx
        .update(|cx| view.read(cx).svg_draft(cx))
        .unwrap_or_default();
    let stale_before = image(&view, ImageView::svg_preview_is_stale, cx);
    run(&window, &workspace, WRAP, cx);
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && !on, "the toggle reports off");
    assert!(!image(&view, ImageView::svg_source_wrap, cx));
    assert_eq!(
        cx.update(|cx| view.read(cx).svg_draft(cx))
            .unwrap_or_default(),
        source_before,
        "the source text is untouched"
    );
    assert_eq!(
        image(&view, ImageView::svg_preview_is_stale, cx),
        stale_before,
        "the preview is not re-run"
    );
    assert!(
        !image(&view, ImageView::is_dirty, cx),
        "no draft or unsaved edit"
    );

    // Close and reopen the source in the same tab: the tab keeps its
    // choice, and the toolbar stays in agreement.
    run(
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::ToggleSvgSource)),
        cx,
    );
    settle(cx);
    assert!(!toolbar_commands(&window, &workspace, tab, cx).contains(&WRAP));
    let (offered, _) = wrap_offered(&window, &workspace, tab, cx);
    assert!(!offered);
    run(
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::ToggleSvgSource)),
        cx,
    );
    settle(cx);
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && !on, "the tab keeps its own unwrapped choice");
    assert!(!image(&view, ImageView::svg_source_wrap, cx));
}

/// #772: a raster image never shows the control.
#[gpui::test]
fn a_raster_image_never_offers_wrap(cx: &mut TestAppContext) {
    let mut png = Vec::with_capacity(128);
    let (width, height) = (2u32, 2u32);
    let ihdr = ihdr_chunk(width, height);
    let idat = idat_chunk(width, height);
    png.extend(b"\x89PNG\r\n\x1a\n");
    png.extend(&ihdr);
    png.extend(&idat);
    png.extend(&crc(b"IEND"));
    png.extend(b"IEND");
    let (window, workspace, _path) = workspace_window(cx, "dot.png", &png);
    settle(cx);
    let tab = current_tab(&workspace, cx);
    assert!(
        !toolbar_commands(&window, &workspace, tab, cx).contains(&WRAP),
        "a raster image has no wrap control"
    );
    let (offered, _) = wrap_offered(&window, &workspace, tab, cx);
    assert!(!offered, "⌘K does not offer it either");
}

/// #772: a 3D tab offers the control only while its source editor is open,
/// for both source-editor kinds.
#[gpui::test]
fn model3d_source_wrap_follows_the_split(cx: &mut TestAppContext) {
    let obj = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n";
    let (window, workspace, path) = workspace_window(cx, "tri.obj", obj);
    settle(cx);
    let tab = current_tab(&workspace, cx);
    let view = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(crate::TabView::Model3d(view)) => view.clone(),
        _ => panic!("an OBJ tab is a 3D tab"),
    });

    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(
        !offered && !on,
        "no wrap control while the source is closed"
    );
    assert!(!toolbar_commands(&window, &workspace, tab, cx).contains(&WRAP));

    run(
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit)),
        cx,
    );
    settle(cx);
    assert!(
        model(&view, crate::model3d::ModelView::source_split_open, cx),
        "the split is open"
    );
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && on, "the plain multi-line source starts wrapped");

    run(&window, &workspace, WRAP, cx);
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && !on);
    assert!(!model(&view, crate::model3d::ModelView::source_wrap, cx));
    assert!(
        !cx.update(|cx| view.read(cx).is_dirty(cx)),
        "no draft or unsaved edit"
    );
}

/// #772: the grammar-matched (highlighted) source editor kind behaves the
/// same, gated per file.
#[gpui::test]
fn model3d_highlighted_source_offers_wrap_open_and_a_glb_never_does(cx: &mut TestAppContext) {
    let mtlx = b"<materialx version=\"1.38\">\n  <standard_surface name=\"S\" type=\"surfaceshader\">\n    <input name=\"base_color\" type=\"color3\" value=\"0.9, 0.02, 0.02\" />\n  </standard_surface>\n</materialx>\n";
    let (window, workspace, _path) = workspace_window(cx, "paint.mtlx", mtlx);
    settle(cx);
    let tab = current_tab(&workspace, cx);
    let view = cx.update(|cx| match workspace.read(cx).views.get(&tab) {
        Some(crate::TabView::Model3d(view)) => view.clone(),
        _ => panic!("an MTLX tab is a 3D tab"),
    });

    let (offered, _) = wrap_offered(&window, &workspace, tab, cx);
    assert!(!offered, "closed source, no control");
    run(
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Model3d(Model3dCommand::ToggleSourceSplit)),
        cx,
    );
    settle(cx);
    assert!(model(
        &view,
        crate::model3d::ModelView::source_split_open,
        cx
    ));
    let (offered, on) = wrap_offered(&window, &workspace, tab, cx);
    assert!(offered && on, "the highlighted source starts wrapped");
    run(&window, &workspace, WRAP, cx);
    assert!(!model(&view, crate::model3d::ModelView::source_wrap, cx));

    // A binary 3D format with no source editor never offers the control —
    // judged from the tab's own file, the same gate everywhere.
    use crate::command_registry::command_applies;
    use omni_core::{MediaState, Resource, Tab, ViewerKind};
    let dir = std::env::temp_dir().join(format!("omni-wrap-glb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let glb = dir.join("scene.glb");
    std::fs::write(&glb, b"glTF\x02\0\0\0").unwrap();
    let glb_tab = Tab {
        resource: Resource::Media {
            path: glb,
            state: MediaState::for_kind(ViewerKind::Model3d),
        },
        pinned: false,
        preview: false,
    };
    assert!(!command_applies(
        &crate::command_registry::TabQuery::tab(Some(&glb_tab)),
        &WRAP
    ));
}

/// Minimal PNG chunks so the fixture needs no image writer.
fn crc(payload: &[u8]) -> [u8; 4] {
    let mut table = [0u32; 256];
    for n in 0..256u32 {
        let mut c = n;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        table[n as usize] = c;
    }
    let mut c = 0xffff_ffffu32;
    for &b in payload {
        c = table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    (c ^ 0xffff_ffff).to_be_bytes()
}

fn chunk(kind: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(data);
    out.extend(&crc(&[kind, data].concat()));
    out
}

fn ihdr_chunk(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend(width.to_be_bytes());
    data.extend(height.to_be_bytes());
    data.extend([8, 2, 0, 0, 0]); // 8-bit truecolor
    chunk(b"IHDR", &data)
}

fn idat_chunk(width: u32, height: u32) -> Vec<u8> {
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0); // filter: none
        for _ in 0..width {
            raw.extend([255, 0, 0]);
        }
    }
    let mut z = Vec::with_capacity(raw.len() + 5);
    z.push(0x78);
    z.push(0x01);
    let a = raw.len() as u16;
    z.extend((a).to_le_bytes());
    z.extend((!a).to_le_bytes());
    z.extend(&raw);
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    z.extend(((s2 << 16) | s1).to_be_bytes());
    chunk(b"IDAT", &z)
}
