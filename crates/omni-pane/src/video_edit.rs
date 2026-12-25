//! Shell half of the #627 video verbs: trim markers on the active video tab
//! and the `ConvertSheet` entry points they pre-fill.

use gpui::{Context, Window};
use omni_core::convert::{FormatId, OperationKind, OptionValue, OptionValues};

use crate::Workspace;
use crate::viewer_commands::VideoCommand;

impl Workspace {
    /// Run a trim, extract or capture verb. `false` leaves transport verbs to
    /// the video view.
    pub(crate) fn run_video_edit(
        &mut self,
        command: VideoCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !command.edits_file() {
            return false;
        }
        let Some(view) = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_video())
            .cloned()
        else {
            return true;
        };
        match command {
            VideoCommand::SetTrimStart | VideoCommand::SetTrimEnd => {
                let start = command == VideoCommand::SetTrimStart;
                let at = view.update(cx, |view, cx| view.mark_trim(start, cx));
                let edge = if start { "start" } else { "end" };
                self.report_toast(
                    format!(
                        "Trim {edge} set at {}",
                        omni_core::viewer::format_audio_time(at)
                    ),
                    cx,
                );
            }
            VideoCommand::ClearTrim => {
                view.update(cx, |view, cx| view.clear_trim(cx));
                self.report_toast("Trim range cleared", cx);
            }
            VideoCommand::Trim => self.open_convert_sheet(OperationKind::Trim, window, cx),
            VideoCommand::ExtractAudio => {
                self.open_convert_sheet(OperationKind::Convert, window, cx);
                self.convert_select_target(FormatId::M4a, window, cx);
            }
            VideoCommand::ConvertToMp4 => {
                self.open_convert_sheet(OperationKind::Convert, window, cx);
                self.convert_select_target(FormatId::Mp4, window, cx);
            }
            VideoCommand::CaptureFrame => {
                self.open_convert_sheet(OperationKind::Thumbnail, window, cx);
            }
            VideoCommand::ExportGif => {
                self.open_convert_sheet(OperationKind::Convert, window, cx);
                self.convert_select_target(FormatId::Gif, window, cx);
            }
            VideoCommand::AddSubtitles => {
                self.open_convert_sheet(OperationKind::Subtitles, window, cx);
            }
            VideoCommand::Watermark => {
                self.open_convert_sheet(OperationKind::Watermark, window, cx);
            }
            VideoCommand::PlayPause
            | VideoCommand::SeekBackward
            | VideoCommand::SeekForward
            | VideoCommand::SeekTo(_) => return false,
        }
        true
    }

    /// Option values the active video tab contributes to a new sheet.
    pub(crate) fn video_prefill(&self, duration_ms: Option<u64>, cx: &gpui::App) -> OptionValues {
        let mut values = OptionValues::new();
        let Some(view) = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_video())
        else {
            return values;
        };
        let view = view.read(cx);
        let (start, end) = view.trim_markers();
        if start.is_some() || end.is_some() {
            values.insert(
                "trim".into(),
                OptionValue::TimeRange {
                    start_ms: start.unwrap_or(0),
                    end_ms: end.or(duration_ms).unwrap_or(0),
                },
            );
        }
        let at = i64::try_from(view.position_ms()).unwrap_or(0);
        values.insert("timestamp_ms".into(), OptionValue::Int(at));
        values
    }
}
