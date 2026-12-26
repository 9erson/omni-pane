//! Native macOS Share Sheet (#464).
//!
//! `Command::Share` hands the resolved file targets to the system
//! `NSSharingServicePicker` — the picker owns the actual sharing (AirDrop,
//! Mail, Messages, …); this module never performs a network call itself.
//! Presentation follows the established deferred-popup hygiene
//! ([`crate::native_menu::present_deferred`]): the presenting task yields
//! one tick, then shows the picker with no GPUI `App` borrow held, because
//! the popover runs its own tracking loop on the main thread while GPUI
//! tasks keep polling (the #274/#337 re-entrancy constraint).
//! Under `cfg(test)` the AppKit stage is skipped and the handoff is
//! recorded in a fixture, so windowed dispatch tests prove the target
//! resolution without opening a real share popover.

use std::path::PathBuf;

use gpui::Context;

/// Present the system share picker over `files`, deferred: the window is
/// captured up front, the task yields one tick, and the picker shows with
/// no GPUI borrow held. Under `cfg(test)` nothing is presented — the call
/// is recorded in the fixture instead.
pub(crate) fn share_files<E: 'static>(
    files: Vec<PathBuf>,
    w: &mut gpui::Window,
    cx: &mut Context<E>,
) {
    #[cfg(test)]
    {
        let _ = (w, cx);
        fixture::record_shared(&files);
        return;
    }
    #[cfg(not(test))]
    {
        #[cfg(target_os = "macos")]
        {
            share_files_deferred(files, w, cx);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (files, w, cx);
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn share_files_deferred<E: 'static>(
    files: Vec<PathBuf>,
    w: &mut gpui::Window,
    cx: &mut Context<E>,
) {
    // Captured before the spawn: the platform window stays valid while the
    // popover tracks, exactly like the native menu presenter. No host
    // window (never in practice) is a quiet no-op.
    let Some(window_ns) = crate::ui::native_window_view(w).and_then(|v| v.window()) else {
        return;
    };
    cx.spawn(async move |_, cx| {
        // One-tick yield so this poll is a fresh main-queue block: the
        // presenting update's borrow is already released (the #274/#337
        // hygiene shared with the native menu presenter).
        cx.background_executor()
            .timer(std::time::Duration::from_millis(1))
            .await;
        unsafe {
            present_picker_main_thread(&files, &window_ns);
        }
    })
    .detach();
}

/// Build an `NSSharingServicePicker` over `files` using `alloc` +
/// `initWithItems:` (AppKit has no `pickerWithItems:` class factory method).
/// Returns `None` if any path cannot form a file URL or initialization fails.
#[cfg(target_os = "macos")]
fn build_picker(files: &[PathBuf]) -> Option<objc2::rc::Retained<objc2::runtime::AnyObject>> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSArray, NSURL};

    let urls = files
        .iter()
        .map(NSURL::from_file_path)
        .collect::<Option<Vec<_>>>()?;
    let items = NSArray::from_retained_slice(&urls);
    // SAFETY: `alloc` returns a `+1` uninitialized instance and
    // `initWithItems:` consumes it and returns a `+1` initialized picker (or
    // nil on failure).
    unsafe {
        let allocated: *mut AnyObject = msg_send![class!(NSSharingServicePicker), alloc];
        if allocated.is_null() {
            return None;
        }
        let initialized: *mut AnyObject = msg_send![allocated, initWithItems: &*items];
        Retained::from_raw(initialized)
    }
}

#[cfg(all(target_os = "macos", not(test)))]
thread_local! {
    // AppKit does not retain the picker while its popover tracks, so keep the
    // most recently presented picker alive until the next share replaces it.
    static ACTIVE_PICKER: std::cell::RefCell<
        Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Build and present the picker over the file URLs. A missing class or
/// non-representable path is a quiet no-op (the system picker owns any
/// user-visible failure from there on).
#[cfg(all(target_os = "macos", not(test)))]
unsafe fn present_picker_main_thread(
    files: &[PathBuf],
    window: &objc2::rc::Retained<objc2_app_kit::NSWindow>,
) {
    use objc2::msg_send;

    let Some(picker) = build_picker(files) else {
        return;
    };
    let Some(content) = window.contentView() else {
        return;
    };
    // Retain before presenting so the picker cannot be deallocated mid-show.
    ACTIVE_PICKER.with_borrow_mut(|slot| {
        *slot = Some(picker.clone());
    });
    // Anchor over the whole content view: the picker popover clamps itself
    // on screen and follows the window, and no trigger geometry is needed.
    unsafe {
        let _: () = msg_send![&*picker,
            showRelativeToRect: objc2_foundation::NSRect::ZERO,
            ofView: &*content,
            preferredEdge: objc2_foundation::NSRectEdge::MaxY];
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    use std::path::PathBuf;

    // Thread-local, not static: windowed dispatch runs on the spawning
    // test thread, and parallel plain tests must never cross-contaminate.
    thread_local! {
        static SHARED: std::cell::RefCell<Vec<Vec<PathBuf>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(crate) fn reset() {
        SHARED.with_borrow_mut(Vec::clear);
    }

    pub(crate) fn shared() -> Vec<Vec<PathBuf>> {
        SHARED.with_borrow(Vec::clone)
    }

    pub(crate) fn record_shared(files: &[PathBuf]) {
        SHARED.with_borrow_mut(|v| v.push(files.to_vec()));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    pub(crate) fn picker_init(_mtm: objc2::MainThreadMarker) {
        let picker = build_picker(&[PathBuf::from("/tmp/omni-share-init.txt")])
            .expect("NSSharingServicePicker initializes via alloc + initWithItems:");
        let _ = picker;
    }

    #[test]
    fn the_fixture_records_each_dispatch_handoff() {
        fixture::reset();
        fixture::record_shared(&[PathBuf::from("/tmp/a.md")]);
        fixture::record_shared(&[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")]);
        let shared = fixture::shared();
        assert_eq!(shared.len(), 2);
        assert_eq!(shared[1].len(), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sharing_service_picker_initializes_on_main_thread() {
        crate::main_thread_test::on_main_thread("share_picker_init");
    }
}
