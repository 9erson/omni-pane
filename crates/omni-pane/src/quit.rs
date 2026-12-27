//! Quitting the app. The menu, ⌘Q, the palette and macOS itself (Dock → Quit,
//! logout) all end in [`request`], which asks once for every window.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, AsyncApp, Entity, PromptLevel, Window};
#[cfg(target_os = "macos")]
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
#[cfg(target_os = "macos")]
use objc2::sel;
use omni_core::exit_risk::ExitRisk;

use crate::Workspace;
use crate::jobs::JobManager;

thread_local! {
    /// The quit was confirmed or had nothing to protect, so macOS may proceed.
    static APPROVED: Cell<bool> = const { Cell::new(false) };
    /// What [`should_terminate`] reaches the app through.
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
    static ASKING: Cell<Option<Asking>> = const { Cell::new(None) };
    static WINDOWS: RefCell<Vec<AnyWindowHandle>> = const { RefCell::new(Vec::new()) };
}

/// A quit prompt nobody answered, and since when.
#[derive(Clone, Copy)]
struct Asking {
    window: AnyWindowHandle,
    since: Instant,
}

/// AppKit puts the sheet up a moment after the prompt is asked for.
const SHEET_DELAY: Duration = Duration::from_secs(1);

impl Asking {
    /// Whether the user can no longer answer: the sheet is gone, or never
    /// came up, and no reply arrived.
    fn lost(self, cx: &mut App) -> bool {
        self.since.elapsed() > SHEET_DELAY
            && !self
                .window
                .update(cx, |_, w, _| shows_sheet(w))
                .unwrap_or(false)
    }
}

/// Whether a sheet is attached to the window. AppKit shows one at a time, and
/// a second one asked for meanwhile can raise or never be answered.
pub(crate) fn shows_sheet(w: &Window) -> bool {
    // GPUI test windows panic on raw window access.
    #[cfg(test)]
    {
        let _ = w;
        tests::SHEET.get()
    }
    #[cfg(all(target_os = "macos", not(test)))]
    return crate::ui::native_window_view(w)
        .and_then(|view| view.window())
        .is_some_and(|window| window.attachedSheet().is_some());
    // GPUI draws its own prompts here, and a second one replaces the first.
    #[cfg(all(not(target_os = "macos"), not(test)))]
    w.has_active_prompt()
}

#[cfg(target_os = "macos")]
const TERMINATE_CANCEL: usize = 0;
#[cfg(target_os = "macos")]
const TERMINATE_NOW: usize = 1;

/// What a quit asks.
#[derive(Clone, Copy, PartialEq)]
enum Question {
    /// Save the viewers' edits, stop, or lose them.
    Save,
    /// Quit all the same, or stop.
    Leave,
}

struct Prompt {
    question: Question,
    window: AnyWindowHandle,
    title: String,
    detail: String,
    answers: [&'static str; 3],
}

impl Prompt {
    /// What still has to be asked; `None` when nothing is at stake. Once the
    /// user has `answered` for the open windows, only running jobs are left.
    fn due(answered: bool, cx: &mut App) -> Option<Self> {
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
        if answered {
            risk = ExitRisk::default();
        }
        let active_count = JobManager::global(cx).read(cx).active_count();
        let window = asking.filter(|_| risk.any() || active_count > 0)?;
        let (question, title, detail, answers) = if risk.discarded {
            let title = "Save changes before quitting?".to_owned();
            let answers = ["Save", "Cancel", "Discard"];
            (Question::Save, title, risk.detail(), answers)
        } else if active_count > 0 {
            let (title, detail) = omni_core::jobs::quit_prompt_copy(active_count, risk);
            (
                Question::Leave,
                title,
                detail,
                ["Wait", "Cancel Jobs & Quit", ""],
            )
        } else {
            let title = "Quit Omni Pane?".to_owned();
            (
                Question::Leave,
                title,
                risk.detail(),
                ["Cancel", "Quit", ""],
            )
        };
        Some(Self {
            question,
            window,
            title,
            detail,
            answers,
        })
    }

    /// Put the question up. `None` while another sheet holds the window.
    fn ask(
        &self,
        behind_sheet: bool,
        cx: &mut App,
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        let answers = match self.question {
            Question::Save => &self.answers[..],
            Question::Leave => &self.answers[..2],
        };
        let response = self
            .window
            .update(cx, |_, w, cx| {
                w.activate_window();
                (behind_sheet || !shows_sheet(w)).then(|| {
                    w.prompt(
                        PromptLevel::Warning,
                        &self.title,
                        Some(&self.detail),
                        answers,
                        cx,
                    )
                })
            })
            .ok()
            .flatten()?;
        ASKING.set(Some(Asking {
            window: self.window,
            since: Instant::now(),
        }));
        Some(response)
    }
}

/// Quit, asking first when that would lose edits, stop a running terminal or
/// cancel background jobs. Call with no window borrowed.
pub(crate) fn request(cx: &mut App) {
    let jobs = JobManager::global(cx);
    if jobs.read(cx).quit_pending && !ASKING.get().is_some_and(|asking| asking.lost(cx)) {
        return;
    }
    let Some(mut prompt) = Prompt::due(false, cx) else {
        approve(cx);
        return;
    };
    // A question already there comes first; the user can quit again once it
    // is answered.
    let Some(mut response) = prompt.ask(false, cx) else {
        return;
    };
    jobs.update(cx, |jobs, _| jobs.quit_pending = true);
    // App-scoped: closing the asking window must not abandon the quit after
    // jobs were cancelled. Each window persists in `on_app_quit`.
    cx.spawn(async move |cx| {
        loop {
            let answer = response.await;
            ASKING.set(None);
            let go = match (prompt.question, answer) {
                (Question::Save, Ok(0)) => save_all(cx).await,
                (Question::Save, Ok(2)) | (Question::Leave, Ok(1)) => true,
                _ => false,
            };
            if !go {
                let _ = jobs.update(cx, |jobs, _| jobs.quit_pending = false);
                return;
            }
            if prompt.question == Question::Leave {
                break;
            }
            // Jobs still running need their own answer.
            let Some(next) = cx.update(|cx| Prompt::due(true, cx)) else {
                break;
            };
            let Some(asked) = cx.update(|cx| next.ask(true, cx)) else {
                let _ = jobs.update(cx, |jobs, _| jobs.quit_pending = false);
                return;
            };
            (prompt, response) = (next, asked);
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

/// Save the viewers of every window; `false` as soon as one stays unsaved,
/// with its window in front.
async fn save_all(cx: &mut AsyncApp) -> bool {
    for window in cx.update(|cx| cx.windows()) {
        let saving = window.update(cx, |_, w, cx| {
            Some(workspace(w, cx)?.update(cx, |ws, cx| ws.save_viewers(w, cx)))
        });
        let Ok(Some(saving)) = saving else { continue };
        if !saving.await {
            let _ = window.update(cx, |_, w, _| w.activate_window());
            return false;
        }
    }
    true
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

pub(crate) fn workspace(w: &mut Window, cx: &mut App) -> Option<Entity<Workspace>> {
    let root = w.root::<gpui_component::Root>().flatten()?;
    root.read(cx).view().clone().downcast::<Workspace>().ok()
}

fn window_risk(w: &mut Window, cx: &mut App) -> Option<ExitRisk> {
    Some(workspace(w, cx)?.read(cx).exit_risk(cx))
}

/// Dock → Quit and logout ask AppKit to terminate without going through a
/// command, and GPUI's app delegate has no say in that. Give it one. Call
/// before the application runs.
#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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
