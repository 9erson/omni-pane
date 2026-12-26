//! #416 password recovery card: verify/refuse/retry flow, session-scoped
//! password, no leaks into toasts or request state, and the auto-offer
//! when a listing or an extraction run hits encrypted entries.

use crate::text_input::SetText as _;
use crate::{Database, Preferences, Workspace, commands::Command};
use gpui::{AppContext, TestAppContext};
use gpui_component::Root;
use omni_core::{Session, Store};
use std::{fs, path::Path};

const SEVENZ_ENCRYPTED: &[u8] = include_bytes!("../../omni-core/src/pager/testdata/encrypted.7z");

/// A 7z whose header (names, sizes) is itself encrypted, so a listing
/// cannot even open without the password.
fn header_encrypted_sevenz(path: &Path) {
    use sevenz_rust2::{ArchiveWriter, Password, encoder_options::AesEncoderOptions};
    let mut writer = ArchiveWriter::create(path).unwrap();
    writer.set_content_methods(vec![
        AesEncoderOptions::new(Password::from("secret")).into(),
    ]);
    writer
        .push_archive_entry(
            sevenz_rust2::ArchiveEntry::new_file("vault.txt"),
            Some(b"hush hush".as_slice()),
        )
        .unwrap();
    writer.finish().unwrap();
}

fn setup(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-{tag}-{}-{}",
        std::process::id(),
        crate::epoch_ms()
    ));
    fs::create_dir(&dir).unwrap();
    dir
}

#[gpui::test]
fn password_card_verifies_refuses_and_unlocks_the_tab(cx: &mut TestAppContext) {
    setup(cx);
    let dir = temp_dir("unlock");
    let path = dir.join("vault.7z");
    fs::write(&path, SEVENZ_ENCRYPTED).unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay().is_none());
                ws.run(Command::UnlockArchive, w, cx);
                let crate::commands::Overlay::Password(sheet) = ws.overlay().expect("card opens")
                else {
                    panic!("the password overlay is open");
                };
                assert!(!sheet.verifying);
                // A wrong password refuses honestly and keeps the card open.
                sheet
                    .input
                    .update(cx, |input, cx| input.set_text("wrong", w, cx));
                ws.password_verify_clicked(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let crate::commands::Overlay::Password(sheet) =
                    ws.overlay().expect("card stays open on a refusal")
                else {
                    panic!("the password overlay is open");
                };
                assert_eq!(sheet.attempts, 1);
                assert!(!sheet.verifying);
                // The tried password never leaks into toasts.
                assert!(!ws.toasts.toasts().iter().any(|t| t.text.contains("wrong")));
                // The verified password unlocks the tab's session.
                sheet
                    .input
                    .update(cx, |input, cx| input.set_text("secret", w, cx));
                ws.password_verify_clicked(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(
                    ws.overlay().is_none(),
                    "the card closes once the password verifies"
                );
                assert!(
                    !ws.toasts.toasts().iter().any(|t| t.text.contains("secret")),
                    "the password itself is never reported"
                );
                // The decrypted member joins the selectable slice.
                let view = ws.archive_listing_active(cx).unwrap();
                assert_eq!(view.read(cx).password.as_deref(), Some("secret"));
                assert!(view.update(cx, |view, _| {
                    view.archive_selectable()
                        .contains(&std::path::PathBuf::from("vault.txt"))
                }));
                // Unlocked extraction: the encrypted member is written.
                ws.run(Command::ExtractHere, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read(dir.join("vault.txt")).unwrap(), b"hush hush");
}

#[gpui::test]
fn encrypted_skips_and_locked_listings_offer_the_password_card(cx: &mut TestAppContext) {
    setup(cx);
    let dir = temp_dir("unlock-offer");
    let path = dir.join("vault.7z");
    fs::write(&path, SEVENZ_ENCRYPTED).unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();

    // An extraction run that hits encrypted entries without a session
    // password offers the card once it reports the skips.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::ExtractHere, w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, _cx| {
                assert!(
                    ws.toasts
                        .toasts()
                        .iter()
                        .any(|t| t.text.contains("Encrypted")),
                    "the run reports the encrypted skip honestly"
                );
                assert!(
                    matches!(ws.overlay(), Some(crate::commands::Overlay::Password(_))),
                    "the encrypted skip offers the unlock card"
                );
            })
        })
        .unwrap();

    // A listing that cannot open because the header is encrypted offers the
    // card on its own; cancelling backs out cleanly and verifying the right
    // password reloads a decrypted, selectable listing.
    let locked = dir.join("locked.7z");
    header_encrypted_sevenz(&locked);
    let capture = std::rc::Rc::new(std::cell::RefCell::new(None));
    let hold = capture.clone();
    let locked_window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![locked], w, cx));
        *hold.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    cx.run_until_parked();
    locked_window
        .update(cx, |_, w, cx| {
            let workspace = capture.borrow().clone().unwrap();
            workspace.update(cx, |ws, cx| {
                assert!(
                    matches!(ws.overlay(), Some(crate::commands::Overlay::Password(_))),
                    "a locked listing offers the card automatically"
                );
                ws.password_cancelled(w, cx);
                assert!(ws.overlay().is_none());
            })
        })
        .unwrap();
    locked_window
        .update(cx, |_, w, cx| {
            let workspace = capture.borrow().clone().unwrap();
            workspace.update(cx, |ws, cx| {
                ws.run(Command::UnlockArchive, w, cx);
                let crate::commands::Overlay::Password(sheet) = ws.overlay().unwrap() else {
                    panic!("the card is open");
                };
                sheet
                    .input
                    .update(cx, |input, cx| input.set_text("secret", w, cx));
                ws.password_verify_clicked(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    locked_window
        .update(cx, |_, _, cx| {
            let workspace = capture.borrow().clone().unwrap();
            workspace.update(cx, |ws, cx| {
                assert!(ws.overlay().is_none());
                let view = ws.archive_listing_active(cx).expect("the listing reloaded");
                assert_eq!(view.read(cx).password.as_deref(), Some("secret"));
                assert!(view.update(cx, |view, _| {
                    view.archive_selectable()
                        .contains(&std::path::PathBuf::from("vault.txt"))
                }));
            })
        })
        .unwrap();
}

#[gpui::test]
fn password_card_reads_its_message_and_announces_a_wrong_password(cx: &mut TestAppContext) {
    use crate::accessibility_tree::{AccessibilityTree, open_workspace};
    use gpui::Role;
    let dir = temp_dir("spoken");
    let path = dir.join("vault.7z");
    fs::write(&path, SEVENZ_ENCRYPTED).unwrap();
    let (window, workspace) = open_workspace(vec![path], cx);
    let update = |cx: &mut TestAppContext, command: Command| {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| ws.run(command, w, cx))
            })
            .unwrap()
    };
    AccessibilityTree::connect(window, cx);
    update(cx, Command::UnlockArchive);
    let tree = AccessibilityTree::read(window, cx);
    assert!(tree.node(Role::Dialog, "Archive Password").contains_focus());
    let dialog = tree.within(Role::Dialog, "Archive Password");
    dialog.assert_actionable_nodes_are_named();
    assert!(dialog.all(Role::Label).iter().any(|text| {
        text.name()
            .is_some_and(|name| name.starts_with("This archive has encrypted entries"))
    }));
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Password(sheet)) = ws.overlay() else {
                    panic!("the card is open");
                };
                let input = sheet.input.clone();
                input.update(cx, |input, cx| input.set_text("wrong", w, cx));
                ws.password_verify_clicked(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    let tree = AccessibilityTree::read(window, cx);
    assert!(tree.all(Role::Status).iter().any(|status| {
        status
            .property("value")
            .as_str()
            .is_some_and(|said| !said.is_empty())
    }));
    assert!(
        tree.all(Role::PasswordInput)
            .iter()
            .chain(&tree.all(Role::TextInput))
            .any(|field| {
                field
                    .name()
                    .is_some_and(|name| name.starts_with("Archive password, "))
            }),
        "{}",
        tree.outline()
    );
}

/// Spec #773: the password card uses the shared labelled buttons — Cancel
/// first and Unlock last — and while the check runs, Unlock reads
/// "Verifying…" and takes no second press.
#[gpui::test]
fn the_password_card_uses_the_shared_action_row(cx: &mut TestAppContext) {
    use gpui::Role;

    setup(cx);
    let dir = temp_dir("unlock-row");
    let path = dir.join("vault.7z");
    fs::write(&path, SEVENZ_ENCRYPTED).unwrap();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
    let capture = slot.clone();
    let window = cx.add_window(move |w, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], w, cx));
        *capture.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, w, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();
    crate::accessibility_tree::AccessibilityTree::connect(window, cx);

    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(Command::UnlockArchive, w, cx);
                let crate::commands::Overlay::Password(sheet) = ws.overlay().expect("card opens")
                else {
                    panic!("the password overlay is open");
                };
                sheet
                    .input
                    .update(cx, |input, cx| input.set_text("secret", w, cx));
                // The in-flight state the async check sets, without the
                // check itself completing: the render must gate on it.
                let crate::commands::Overlay::Password(sheet) = ws.overlay_mut().unwrap() else {
                    panic!("the overlay stays open while verifying");
                };
                sheet.verifying = true;
                cx.notify();
            });
        })
        .unwrap();
    let tree = crate::accessibility_tree::AccessibilityTree::read(window, cx);
    assert!(
        tree.find(Role::Dialog, "Archive Password").is_some(),
        "dialog: {}",
        tree.outline()
    );
    let dialog = tree.within(Role::Dialog, "Archive Password");
    let cancel = dialog.node(Role::Button, "Cancel");
    assert!(cancel.offers(gpui::AccessibleAction::Click));
    let unlock = dialog.node(Role::Button, "Verifying…");
    assert!(
        !unlock.offers(gpui::AccessibleAction::Click),
        "verifying takes no second press"
    );
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.password_cancelled(w, cx));
        })
        .unwrap();
}
