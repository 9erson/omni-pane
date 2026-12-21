//! macOS AppKit local event monitor bridging trackpad magnify (pinch) gestures
//! into Omni Pane's viewer command dispatch. gpui 0.2.2 does not translate
//! `NSEventTypeMagnify` or `NSEventTypeSmartMagnify` into GPUI events.

use crate::Workspace;
use crate::commands::Command;
use crate::viewer_commands::{
    DocCommand, ImageViewCommand, PdfCommand, SheetCommand, ViewerCommand,
};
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

/// Pure gesture-to-command mapping (issue #217): pinch zooms the active
/// viewer tab continuously; smart magnify resets Image/PDF to Fit and
/// Spreadsheet/Word to 100% actual size. `None` for non-zoomable kinds
/// (Audio) and for no viewer tab at all — a benign no-op at the call site.
fn gesture_command(gesture: Gesture, kind: Option<ViewerKind>) -> Option<ViewerCommand> {
    match (gesture, kind) {
        (Gesture::Magnify(factor), Some(ViewerKind::Image)) => {
            Some(ViewerCommand::Image(ImageViewCommand::ZoomBy(factor)))
        }
        (Gesture::Magnify(factor), Some(ViewerKind::Pdf)) => {
            Some(ViewerCommand::Pdf(PdfCommand::ZoomBy(factor)))
        }
        (Gesture::Magnify(factor), Some(ViewerKind::Sheet)) => {
            Some(ViewerCommand::Sheet(SheetCommand::ZoomBy(factor)))
        }
        (Gesture::Magnify(factor), Some(ViewerKind::Doc)) => {
            Some(ViewerCommand::Doc(DocCommand::ZoomBy(factor)))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Image)) => {
            Some(ViewerCommand::Image(ImageViewCommand::ZoomFit))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Pdf)) => {
            Some(ViewerCommand::Pdf(PdfCommand::ZoomFit))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Sheet)) => {
            Some(ViewerCommand::Sheet(SheetCommand::ZoomActual))
        }
        (Gesture::SmartMagnify, Some(ViewerKind::Doc)) => {
            Some(ViewerCommand::Doc(DocCommand::ZoomActual))
        }
        _ => None,
    }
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
    let Some(cmd) = gesture_command(gesture, kind) else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer_commands::{AudioCommand, ImageViewCommand};

    #[test]
    fn magnify_maps_to_continuous_zoom_by_per_zoomable_kind() {
        for (kind, expected) in [
            (
                ViewerKind::Image,
                ViewerCommand::Image(ImageViewCommand::ZoomBy(1.25)),
            ),
            (
                ViewerKind::Pdf,
                ViewerCommand::Pdf(PdfCommand::ZoomBy(1.25)),
            ),
            (
                ViewerKind::Sheet,
                ViewerCommand::Sheet(SheetCommand::ZoomBy(1.25)),
            ),
            (
                ViewerKind::Doc,
                ViewerCommand::Doc(DocCommand::ZoomBy(1.25)),
            ),
        ] {
            assert_eq!(
                gesture_command(Gesture::Magnify(1.25), Some(kind)),
                Some(expected)
            );
        }
    }

    #[test]
    fn smart_magnify_maps_to_fit_for_image_pdf_and_actual_for_sheet_doc() {
        for (kind, expected) in [
            (
                ViewerKind::Image,
                ViewerCommand::Image(ImageViewCommand::ZoomFit),
            ),
            (ViewerKind::Pdf, ViewerCommand::Pdf(PdfCommand::ZoomFit)),
            (
                ViewerKind::Sheet,
                ViewerCommand::Sheet(SheetCommand::ZoomActual),
            ),
            (ViewerKind::Doc, ViewerCommand::Doc(DocCommand::ZoomActual)),
        ] {
            assert_eq!(
                gesture_command(Gesture::SmartMagnify, Some(kind)),
                Some(expected)
            );
        }
    }

    #[test]
    fn non_zoomable_kinds_and_missing_tabs_are_noops() {
        // Audio is not zoomable; no tab at all is also a no-op.
        let audio = gesture_command(
            Gesture::Magnify(1.5),
            Some(ViewerCommand::Audio(AudioCommand::PlayPause).kind()),
        );
        assert_eq!(audio, None);
        assert_eq!(
            gesture_command(Gesture::SmartMagnify, Some(ViewerKind::Audio)),
            None
        );
        assert_eq!(gesture_command(Gesture::Magnify(1.5), None), None);
        assert_eq!(gesture_command(Gesture::SmartMagnify, None), None);
    }
}
