//! macOS AppKit local event monitor bridging trackpad magnify (pinch) gestures
//! into Omni Pane's viewer command dispatch. GPUI reports pinches
//! too, but not smart magnify; nothing in the app listens to GPUI's, so each
//! gesture applies once.

use crate::Workspace;
use crate::commands::Command;
use crate::tab_capabilities::ZoomGesture;
use futures::{StreamExt, channel::mpsc};
use gpui::{Context, Window};
use std::{cell::RefCell, ptr::NonNull};

struct MonitorState {
    _token: objc2::rc::Retained<objc2::runtime::AnyObject>,
    senders: Vec<mpsc::UnboundedSender<ZoomGesture>>,
}

thread_local! {
    static MONITOR: RefCell<Option<MonitorState>> = const { RefCell::new(None) };
}

pub(crate) fn broadcast(gesture: ZoomGesture) {
    MONITOR.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state
                .senders
                .retain(|tx| tx.unbounded_send(gesture).is_ok());
        }
    });
}

fn ensure_monitor() {
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};
    MONITOR.with(|slot| {
        if slot.borrow().is_some() {
            return;
        }
        let block = block2::RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
            let ptr = event.as_ptr();
            // Safety: AppKit passes a valid NSEvent pointer for the duration of the monitor block.
            let ev = unsafe { event.as_ref() };
            match ev.r#type() {
                NSEventType::Magnify => {
                    let delta = ev.magnification();
                    let factor = (1.0 + delta).max(0.01);
                    if factor.is_finite() && (factor - 1.0).abs() >= 1e-4 {
                        broadcast(ZoomGesture::Magnify(factor));
                    }
                }
                NSEventType::SmartMagnify => broadcast(ZoomGesture::SmartMagnify),
                _ => {}
            }
            ptr
        });
        let mask = NSEventMask::Magnify | NSEventMask::SmartMagnify;
        // Safety: installed on the main thread; block lives inside the monitor token.
        let token = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
        if let Some(token) = token {
            *slot.borrow_mut() = Some(MonitorState {
                _token: token,
                senders: Vec::new(),
            });
        }
    });
}

/// Ask the active view for its own zoom verb: pinch zooms continuously and
/// smart magnify returns to the viewer's resting zoom (#217). Views that do
/// not zoom answer nothing, so the gesture is a benign no-op.
fn dispatch_gesture(
    this: &mut Workspace,
    gesture: ZoomGesture,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !w.is_window_active() {
        return;
    }
    let cmd = match this.score_view(this.state.current()) {
        Some(pages) => crate::tab_capabilities::ViewerVerbs::zoom_command(pages, gesture),
        None => this
            .active_view()
            .and_then(|view| view.zoom_command(gesture)),
    };
    let Some(cmd) = cmd else {
        return;
    };
    this.run(Command::Viewer(cmd), w, cx);
}

/// Register a window's `Workspace` with the shared AppKit magnify monitor.
/// The channel automatically unregisters when the window closes and drops its task.
pub(super) fn register(w: &mut Window, cx: &mut Context<Workspace>) {
    ensure_monitor();
    let (tx, mut rx) = mpsc::unbounded();
    MONITOR.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.senders.push(tx);
        }
    });
    cx.spawn_in(w, async move |weak, cx| {
        while let Some(gesture) = rx.next().await {
            let ok = weak
                .update_in(cx, |this, w, cx| {
                    dispatch_gesture(this, gesture, w, cx);
                })
                .is_ok();
            if !ok {
                break;
            }
        }
    })
    .detach();
}
