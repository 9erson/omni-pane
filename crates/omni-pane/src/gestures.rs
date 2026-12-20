//! macOS AppKit local event monitor bridging trackpad magnify (pinch) gestures
//! into Omni Pane's viewer command dispatch. gpui 0.2.2 does not translate
//! `NSEventTypeMagnify` or `NSEventTypeSmartMagnify` into GPUI events.

use crate::Workspace;
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, PdfCommand, ViewerCommand};
use futures::{StreamExt, channel::mpsc};
use gpui::{Context, Window};
use omni_core::{Resource, ViewerKind};
use std::{cell::RefCell, ptr::NonNull};

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Magnify(f64),
    SmartMagnify,
}

struct MonitorState {
    _token: objc2::rc::Retained<objc2::runtime::AnyObject>,
    senders: Vec<mpsc::UnboundedSender<Gesture>>,
}

thread_local! {
    static MONITOR: RefCell<Option<MonitorState>> = const { RefCell::new(None) };
}

fn broadcast(gesture: Gesture) {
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
                        broadcast(Gesture::Magnify(factor));
                    }
                }
                NSEventType::SmartMagnify => broadcast(Gesture::SmartMagnify),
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

fn dispatch_gesture(
    this: &mut Workspace,
    gesture: Gesture,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !w.is_window_active() {
        return;
    }
    let kind = this
        .state
        .tab(this.state.current())
        .and_then(|tab| match &tab.resource {
            Resource::Media { state, .. } => Some(state.kind()),
            _ => None,
        });
    let cmd = match (gesture, kind) {
        (Gesture::Magnify(factor), Some(ViewerKind::Image)) => {
            Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomBy(factor)))
        }
        (Gesture::Magnify(factor), Some(ViewerKind::Pdf)) => {
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ZoomBy(factor)))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Image)) => {
            Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomFit))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Pdf)) => {
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ZoomFit))
        }
        _ => return,
    };
    this.run(cmd, w, cx);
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
