//! Duplicate Tab (#510/#512): adjacent permanent clones.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::{Root, input::Position};
use omni_core::{Id, Resource, Store};

use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

struct Fixture {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: PathBuf,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "omni-duplicate-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(
                Store::open(std::path::Path::new(":memory:")).unwrap(),
            ));
            crate::commands::install(cx);
        });
        let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
        let captured = slot.clone();
        let window = cx.add_window(move |window, cx| {
            let workspace = cx
                .new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
            *captured.borrow_mut() = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        let workspace = slot.borrow().clone().expect("workspace captured");
        cx.run_until_parked();
        Self {
            window,
            workspace,
            dir,
        }
    }

    fn update(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>),
    ) {
        self.window
            .update(cx, |_, w, app| {
                self.workspace.update(app, |ws, cx| f(ws, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn tabs(&self, cx: &mut TestAppContext) -> (Vec<Id>, Id) {
        self.workspace.read_with(cx, |ws, _| {
            let layout = ws.state.layout();
            let pane = layout
                .panes()
                .into_iter()
                .find(|p| p.id == ws.state.active())
                .unwrap();
            (pane.tabs.clone(), ws.state.current())
        })
    }
}

#[gpui::test]
fn an_editor_clone_keeps_draft_baseline_position_and_pin(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);
    let (a, b) = (fx.dir.join("a.txt"), fx.dir.join("b.txt"));
    std::fs::write(&a, "one\ntwo\n").unwrap();
    std::fs::write(&b, "b").unwrap();
    fx.update(cx, |ws, w, cx| {
        ws.open_paths(vec![a.clone(), b.clone()], w, cx)
    });
    let source = fx.tabs(cx).0[0];
    fx.update(cx, |ws, w, cx| {
        ws.run(Command::Activate(source), w, cx);
        ws.run(Command::Pin, w, cx);
        let (input, doc) = ws.editor_tab(source).unwrap();
        ws.rewrite_editor_buffer(doc, "one\ntwo\nthree\n".into(), w, cx);
        input.update(cx, |input, cx| {
            input.set_cursor_position(Position::new(1, 2), w, cx)
        });
    });
    let before = fx.workspace.read_with(cx, |ws, _| {
        (ws.state.recents().to_vec(), ws.state.closed().len())
    });
    fx.update(cx, |ws, w, cx| ws.run(Command::DuplicateTab, w, cx));
    let (tabs, current) = fx.tabs(cx);
    assert_eq!(tabs.len(), 3);
    assert_eq!(tabs[0], source);
    assert_eq!(tabs[1], current, "the clone sits right after its source");
    fx.workspace.read_with(cx, |ws, cx| {
        let tab = ws.state.tab(current).unwrap();
        assert!(tab.pinned && !tab.preview);
        let (input, doc) = ws.editor_tab(current).unwrap();
        let (_, original) = ws.editor_tab(source).unwrap();
        assert_ne!(doc, original);
        assert_eq!(ws.path(current), Some(&a));
        let buffer = ws.buffers.get(doc).unwrap();
        assert_eq!(buffer.text(), "one\ntwo\nthree\n");
        assert_eq!(buffer.saved(), "one\ntwo\n");
        assert_eq!(input.read(cx).cursor(), 6);
        assert_eq!(
            (ws.state.recents().to_vec(), ws.state.closed().len()),
            before
        );
    });
}

#[gpui::test]
fn a_scratch_clone_is_a_new_scratch_with_the_same_text(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);
    let source = fx.tabs(cx).1;
    fx.update(cx, |ws, w, cx| {
        let (_, doc) = ws.editor_tab(source).unwrap();
        ws.rewrite_editor_buffer(doc, "draft".into(), w, cx);
        ws.run(Command::DuplicateTabAt(source), w, cx);
    });
    let (tabs, current) = fx.tabs(cx);
    assert_eq!(tabs, [source, current]);
    fx.workspace.read_with(cx, |ws, _| {
        let (_, doc) = ws.editor_tab(current).unwrap();
        let (_, original) = ws.editor_tab(source).unwrap();
        assert_ne!(doc, original);
        assert_eq!(ws.path(current), None);
        assert_eq!(ws.buffers.text(doc), Some("draft"));
        assert!(matches!(
            ws.state.tab(current).map(|t| &t.resource),
            Some(Resource::Editor(_))
        ));
    });
}

/// #512: every other kind clones its live resource; recents and the closed
/// stack stay untouched.
#[gpui::test]
fn other_kinds_clone_their_live_resource(cx: &mut TestAppContext) {
    use omni_core::{MediaState, viewer::ZoomState};
    let fx = Fixture::new(cx);
    let image = fx.dir.join("dot.png");
    std::fs::write(&image, b"not really a png").unwrap();
    let sound = fx.dir.join("tone.wav");
    std::fs::write(&sound, b"not really a wav").unwrap();
    let resources = [
        Resource::Directory(fx.dir.clone()),
        Resource::Terminal(fx.dir.clone()),
        Resource::Media {
            path: image,
            state: MediaState::Image {
                page: 0,
                view: Default::default(),
                zoom: ZoomState::default(),
                frame: None,
            },
        },
        Resource::Media {
            path: sound,
            state: MediaState::Audio {
                position_ms: 1500,
                speed: 1.5,
            },
        },
    ];
    for resource in resources {
        fx.update(cx, |ws, w, cx| ws.add(resource.clone(), false, w, cx));
        let source = fx.tabs(cx).1;
        let before = fx.workspace.read_with(cx, |ws, cx| {
            (
                ws.views[&source].live_resource(cx),
                ws.state.recents().to_vec(),
                ws.state.closed().len(),
            )
        });
        fx.update(cx, |ws, w, cx| ws.run(Command::DuplicateTab, w, cx));
        let (tabs, current) = fx.tabs(cx);
        let at = tabs.iter().position(|&t| t == source).unwrap();
        assert_eq!(tabs[at + 1], current, "{resource:?}");
        fx.workspace.read_with(cx, |ws, cx| {
            let tab = ws.state.tab(current).unwrap();
            assert!(!tab.preview);
            assert_ne!(current, source);
            assert_eq!(
                ws.views[&current].live_resource(cx),
                before.0,
                "{resource:?}"
            );
            assert_eq!(ws.state.recents(), before.1);
            assert_eq!(ws.state.closed().len(), before.2);
        });
    }
}

/// Saving one of two tabs holding the same edits must not raise the
/// changed-on-disk prompt in the other: only its baseline moved.
#[gpui::test]
fn saving_the_source_settles_an_identical_dirty_clone(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);
    let path = fx.dir.join("shared.txt");
    std::fs::write(&path, "one").unwrap();
    fx.update(cx, |ws, w, cx| ws.open_paths(vec![path.clone()], w, cx));
    let source = fx.tabs(cx).1;
    fx.update(cx, |ws, w, cx| {
        let (_, doc) = ws.editor_tab(source).unwrap();
        ws.rewrite_editor_buffer(doc, "two".into(), w, cx);
        ws.run(Command::DuplicateTab, w, cx);
    });
    let clone = fx.tabs(cx).1;
    fx.update(cx, |ws, w, cx| {
        ws.save(source, false, false, w, cx).detach()
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(1100));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        cx.run_until_parked();
        if fx.workspace.read_with(cx, |ws, cx| !ws.dirty(clone, cx)) {
            break;
        }
    }
    assert!(!cx.has_pending_prompt());
    fx.workspace.read_with(cx, |ws, cx| {
        let (_, doc) = ws.editor_tab(clone).unwrap();
        assert_eq!(ws.buffers.text(doc), Some("two"));
        assert!(!ws.dirty(clone, cx));
    });
}

/// Clones never overwrite each other's divergent edits on save.
#[gpui::test]
fn saving_a_divergent_clone_refuses_to_overwrite_the_source(cx: &mut TestAppContext) {
    let fx = Fixture::new(cx);
    let path = fx.dir.join("diverge.txt");
    std::fs::write(&path, "base").unwrap();
    fx.update(cx, |ws, w, cx| ws.open_paths(vec![path.clone()], w, cx));
    let source = fx.tabs(cx).1;
    fx.update(cx, |ws, w, cx| ws.run(Command::DuplicateTab, w, cx));
    let clone = fx.tabs(cx).1;
    fx.update(cx, |ws, w, cx| {
        for (tab, text) in [(source, "from source"), (clone, "from clone")] {
            let (_, doc) = ws.editor_tab(tab).unwrap();
            ws.rewrite_editor_buffer(doc, text.into(), w, cx);
            ws.save(tab, false, false, w, cx).detach();
        }
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "from source");
    fx.workspace.read_with(cx, |ws, cx| {
        let (_, doc) = ws.editor_tab(clone).unwrap();
        assert_eq!(ws.buffers.text(doc), Some("from clone"));
        assert!(ws.dirty(clone, cx), "the clone keeps its edits");
    });
}
