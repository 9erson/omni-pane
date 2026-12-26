//! Quitting the app. The menu, ⌘Q, the palette and macOS itself (Dock → Quit,
//! logout) all end in [`request`], which asks once for every window.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui::{AnyWindowHandle, App, AsyncApp, PromptLevel, Window};
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use omni_core::exit_risk::ExitRisk;

use crate::Workspace;
use crate::jobs::JobManager;

thread_local! {
    /// The quit was confirmed or had nothing to protect, so macOS may proceed.
    static APPROVED: Cell<bool> = const { Cell::new(false) };
    /// What [`should_terminate`] reaches the app through.
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    static WINDOWS: RefCell<Vec<AnyWindowHandle>> = const { RefCell::new(Vec::new()) };
}

const TERMINATE_CANCEL: usize = 0;
const TERMINATE_NOW: usize = 1;

/// Quit, asking first when that would lose edits, stop a running terminal or
/// cancel background jobs. Call with no window borrowed.
pub(crate) fn request(cx: &mut App) {
    let jobs = JobManager::global(cx);
    if jobs.read(cx).quit_pending {
        return;
    }
    let mut risk = ExitRisk::default();
    let mut asking = None;
    let active = cx.active_window();
    for handle in cx.windows() {
        let Ok(Some(own)) = handle.update(cx, |_, w, cx| window_risk(w, cx)) else {
            continue;
        };
        risk = risk.merge(own);
        if asking.is_none() || active == Some(handle) {
            asking = Some(handle);
        }
    }
    let active_count = jobs.read(cx).active_count();
    let Some(window) = asking.filter(|_| risk.any() || active_count > 0) else {
        approve(cx);
        return;
    };
    let (title, detail, confirm) = if active_count > 0 {
        let (title, detail) = omni_core::jobs::quit_prompt_copy(active_count, risk);
        (title, detail, ["Wait", "Cancel Jobs & Quit"])
    } else {
        let title = "Quit Omni Pane?".to_owned();
        (title, risk.detail(), ["Cancel", "Quit"])
    };
    let Ok(response) = window.update(cx, |_, w, cx| {
        w.activate_window();
        w.prompt(PromptLevel::Warning, &title, Some(&detail), &confirm, cx)
    }) else {
        return;
    };
    jobs.update(cx, |jobs, _| jobs.quit_pending = true);
    // App-scoped: closing the asking window must not abandon the quit after
    // jobs were cancelled. Each window persists in `on_app_quit`.
    cx.spawn(async move |cx| {
        if !matches!(response.await, Ok(1)) {
            let _ = jobs.update(cx, |jobs, _| jobs.quit_pending = false);
            return;
        }
        let _ = jobs.update(cx, |jobs, cx| jobs.cancel_all(cx));
        const POLL_MS: u64 = 25;
        const MAX_WAIT_MS: u64 = 1_500;
        let mut waited = 0u64;
        while waited < MAX_WAIT_MS && jobs.read_with(cx, |j, _| j.has_active()) {
            cx.background_executor()
                .timer(Duration::from_millis(POLL_MS))
                .await;
            waited += POLL_MS;
        }
        cx.update(|cx| approve(cx));
    })
    .detach();
}

fn approve(cx: &mut App) {
    APPROVED.set(true);
    cx.quit();
}

/// Whether a quit went through; test platforms do not exit.
#[cfg(test)]
pub(crate) fn approved() -> bool {
    APPROVED.get()
}

fn window_risk(w: &mut Window, cx: &mut App) -> Option<ExitRisk> {
    let root = w.root::<gpui_component::Root>().flatten()?;
    let workspace = root.read(cx).view().clone().downcast::<Workspace>().ok()?;
    Some(workspace.read(cx).exit_risk(cx))
}

/// Dock → Quit and logout ask AppKit to terminate without going through a
/// command, and GPUI's app delegate has no say in that. Give it one. Call
/// before the application runs.
pub(crate) fn install_delegate_hook() {
    let Some(class) = AnyClass::get(c"GPUIApplicationDelegate") else {
        return;
    };
    let hook: unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize =
        should_terminate;
    // SAFETY: the encoding matches `should_terminate` and the signature AppKit
    // declares: an NSUInteger reply to one object argument.
    unsafe {
        objc2::ffi::class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
                Imp,
            >(hook),
            c"Q@:@".as_ptr(),
        );
    }
}

/// Let the delegate hook reach the app.
pub(crate) fn attach(cx: &App) {
    APP.set(Some(cx.to_async()));
}

pub(crate) fn track_window(window: AnyWindowHandle) {
    WINDOWS.with_borrow_mut(|all| all.push(window));
}

unsafe extern "C-unwind" fn should_terminate(
    _: *mut AnyObject,
    _: Sel,
    _: *mut AnyObject,
) -> usize {
    let app = APP.with_borrow(|app| app.clone());
    let Some(mut app) = app.filter(|_| !APPROVED.get()) else {
        return TERMINATE_NOW;
    };
    // A clean app answers at once: refusing, even briefly, would abort a
    // logout. AppKit may also ask while GPUI holds the app, and then the
    // answer has to wait for `request`.
    let mut ask = false;
    let mut windows = WINDOWS.take();
    windows.retain(|window| {
        match window.update(&mut app, |_, w, cx| {
            window_risk(w, cx).unwrap_or_default().any()
                || JobManager::global(cx).read(cx).active_count() > 0
        }) {
            Ok(at_risk) => {
                ask |= at_risk;
                true
            }
            Err(error) => {
                let borrowed = error.is::<std::cell::BorrowMutError>();
                ask |= borrowed;
                borrowed
            }
        }
    });
    WINDOWS.set(windows);
    if !ask {
        return TERMINATE_NOW;
    }
    app.spawn(async move |cx| cx.update(request)).detach();
    TERMINATE_CANCEL
}

#[cfg(test)]
#[path = "quit_test.rs"]
mod tests;
