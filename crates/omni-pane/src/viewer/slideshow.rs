//! Slideshow: the tab steps through its folder on a timer until any manual
//! navigation or Esc. Neither the mode nor its interval is persisted.

use super::ImageView;
use gpui::{Context, Task, Window};
use omni_core::image_view::{FolderStep, SLIDESHOW_INTERVALS, next_slideshow_interval};
use std::time::Duration;

/// Per-tab slideshow state; a running timer is the running slideshow.
pub(crate) struct Slideshow {
    seconds: u64,
    timer: Option<Task<()>>,
}

impl Default for Slideshow {
    fn default() -> Self {
        Self {
            seconds: SLIDESHOW_INTERVALS[0],
            timer: None,
        }
    }
}

impl ImageView {
    pub(crate) fn slideshow_running(&self) -> bool {
        self.slideshow.timer.is_some()
    }

    pub(crate) fn slideshow_seconds(&self) -> u64 {
        self.slideshow.seconds
    }

    pub(super) fn start_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_folder_neighbor(cx) {
            return;
        }
        self.cancel_crop(cx);
        self.close_resize_dialog(window, cx);
        window.focus(&self.shell.focus);
        let interval = Duration::from_secs(self.slideshow.seconds);
        self.slideshow.timer = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let advanced = this.update_in(cx, |this, window, cx| {
                    let advanced =
                        matches!(this.step_folder(FolderStep::Next, window, cx), Ok(true));
                    if !advanced {
                        this.stop_slideshow(cx);
                    }
                    cx.notify();
                    advanced
                });
                if !matches!(advanced, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Stop a running slideshow; `false` when none was running.
    pub(crate) fn stop_slideshow(&mut self, cx: &mut Context<Self>) -> bool {
        let stopped = self.slideshow.timer.take().is_some();
        if stopped {
            cx.notify();
        }
        stopped
    }

    pub(super) fn cycle_slideshow_interval(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.slideshow.seconds = next_slideshow_interval(self.slideshow.seconds);
        if self.slideshow_running() {
            self.start_slideshow(window, cx);
        }
        cx.notify();
    }
}
