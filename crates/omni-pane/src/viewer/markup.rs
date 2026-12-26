//! Image markup interaction (#454): the armed tool, the press-drag-release
//! draft, selection/move/resize on placed items, the inline callout
//! editor, the shared signature library picker, and the live overlay.
//!
//! The pure models live in `omni_core::image_markup` (the item geometry,
//! reusing the PDF viewer's `CanvasShape` algebra) and
//! `omni_core::image_edit` (the `AddMarkup`/`RemoveMarkup`/`ReplaceMarkup`
//! session ops). This module only feeds the models normalized canvas
//! points and routes finished items through the shared edit session, so
//! every placement is an undoable step that a save or export composites at
//! full resolution — and every placed signature comes from the same
//! encrypted store the PDF viewer writes, never a second copy.

use super::ImageView;
use crate::surface_a11y::OnPress as _;
use crate::text_input::SetText as _;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::Role;
use gpui::{AnyElement, App, Context, Pixels, Window, canvas, div, point, prelude::*, px};
use gpui_component::{ActiveTheme, Sizable as _, input::InputState};
use omni_core::image_edit::ImageEditOp;
use omni_core::image_markup::{MarkupItem, stroke_width_px};
use omni_core::pdf_markup::{DEFAULT_COLOR, MarkupColor, ShapeDraft, ShapeGeometry, ShapeKind};
use omni_core::pdf_signature::{SavedSignature, default_placement_rect};
#[cfg(not(target_os = "macos"))]
use omni_core::signature_store::SyntheticKeyProvider;
use omni_core::signature_store::{SignatureKeyProvider, SignatureStore};
use std::sync::Arc;

/// How close a press must land to an item (in canvas pixels) to select it.
const HIT_TOLERANCE_PX: f64 = 8.0;
/// The grab radius around a resize handle, in the same units.
const HANDLE_RADIUS_PX: f64 = 11.0;

/// The markup tool armed on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarkupTool {
    Select,
    Rectangle,
    Oval,
    Line,
    Arrow,
    Ink,
    Polygon,
    Star,
    Bubble,
    Text,
    Loupe,
}

impl MarkupTool {
    #[cfg(test)]
    /// The toolbar's and palette's noun for one tool.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Select => "Markup Select",
            Self::Rectangle => "Markup Rectangle",
            Self::Oval => "Markup Oval",
            Self::Line => "Markup Line",
            Self::Arrow => "Markup Arrow",
            Self::Ink => "Markup Sketch",
            Self::Polygon => "Markup Polygon",
            Self::Star => "Markup Star",
            Self::Bubble => "Speech Bubble",
            Self::Text => "Text Callout",
            Self::Loupe => "Loupe Magnifier",
        }
    }

    pub(super) fn command(self) -> ImageViewCommand {
        match self {
            Self::Select => ImageViewCommand::MarkupSelect,
            Self::Rectangle => ImageViewCommand::MarkupRectangle,
            Self::Oval => ImageViewCommand::MarkupOval,
            Self::Line => ImageViewCommand::MarkupLine,
            Self::Arrow => ImageViewCommand::MarkupArrow,
            Self::Ink => ImageViewCommand::MarkupInk,
            Self::Polygon => ImageViewCommand::MarkupPolygon,
            Self::Star => ImageViewCommand::MarkupStar,
            Self::Bubble => ImageViewCommand::MarkupBubble,
            Self::Text => ImageViewCommand::MarkupText,
            Self::Loupe => ImageViewCommand::MarkupLoupe,
        }
    }

    /// Whether the tool draws via the shared [`ShapeDraft`] (the seven
    /// PDF-shared kinds) — everything but Select and Polygon.
    fn uses_shape_draft(self) -> bool {
        matches!(
            self,
            Self::Rectangle
                | Self::Oval
                | Self::Line
                | Self::Arrow
                | Self::Ink
                | Self::Star
                | Self::Bubble
                | Self::Text
                | Self::Loupe
        )
    }
}

/// A live move or resize drag on the selected item: the press point, the
/// item as it was, and the preview geometry the overlay renders until
/// release commits one undoable `ReplaceMarkup`.
pub(crate) struct MarkupDrag {
    pub(crate) index: usize,
    pub(crate) start: (f64, f64),
    pub(crate) original: MarkupItem,
    /// `Some(handle)` while resizing (`0` top-left … `3` bottom-right);
    /// `None` while moving.
    pub(crate) resize_handle: Option<usize>,
    pub(crate) preview: MarkupItem,
}

/// What a new callout says until it is edited.
const CALLOUT_TEXT: &str = "Text";

/// The inline editor of a freshly placed text callout: which item it
/// writes into and the input entity.
pub(crate) struct CalloutEditor {
    pub(crate) index: usize,
    pub(crate) input: gpui::Entity<InputState>,
}

/// The viewer's markup state (#454): armed tool, palette color and style
/// defaults, draft, selection, drag, callout editor, and the signature picker.
pub(crate) struct MarkupSession {
    pub(crate) tool: Option<MarkupTool>,
    pub(crate) color: MarkupColor,
    /// Explicit fill override for newly placed items (`Some(None)` = no fill).
    pub(crate) fill: Option<Option<MarkupColor>>,
    /// Explicit stroke/border width override (pt) for newly placed items.
    pub(crate) width: Option<u8>,
    /// Explicit text size override (pt) for newly placed callouts.
    pub(crate) font_size: Option<u8>,
    pub(crate) draft: Option<ShapeDraft>,
    pub(crate) poly_points: Vec<(f64, f64)>,
    pub(crate) selected: Option<usize>,
    pub(crate) drag: Option<MarkupDrag>,
    pub(crate) callout: Option<CalloutEditor>,
    pub(crate) signature_picker: bool,
}

impl Default for MarkupSession {
    fn default() -> Self {
        Self {
            tool: None,
            color: DEFAULT_COLOR,
            fill: None,
            width: None,
            font_size: None,
            draft: None,
            poly_points: Vec::new(),
            selected: None,
            drag: None,
            callout: None,
            signature_picker: false,
        }
    }
}

// Windowed tests install a synthetic key provider here so they never
// touch the real Keychain (thread-local: each test thread gets `None`).
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_KEY_PROVIDER: std::cell::RefCell<Option<Arc<dyn SignatureKeyProvider>>>
        = const { std::cell::RefCell::new(None) };
}

impl MarkupSession {
    /// Whether anything is active that Esc or arming another tool should
    /// put down.
    pub(crate) fn any_active(&self) -> bool {
        self.tool.is_some()
            || self.draft.is_some()
            || !self.poly_points.is_empty()
            || self.selected.is_some()
            || self.drag.is_some()
            || self.callout.is_some()
            || self.signature_picker
    }
}

impl ImageView {
    // --- Gating ---

    /// Whether the markup tools apply: the same full-resolution,
    /// honestly-saveable raster the selection tools need, so a placed item
    /// always has an honest save path and lines up with the pixels a save
    /// composites.
    pub(crate) fn can_mark_up(&self) -> bool {
        self.can_select()
    }

    /// The markup items the session shows, for the overlay and hit tests.
    pub(crate) fn markup_items(&self) -> Vec<MarkupItem> {
        let Some(base) = self.dimensions else {
            return Vec::new();
        };
        self.edits.markup_items(base)
    }

    // --- Tool arming ---

    /// Arm (or disarm by re-invoking) a markup tool. Crop, the Live Text
    /// overlay and the selection session keep one owner with it.
    pub(crate) fn arm_markup_tool(
        &mut self,
        tool: MarkupTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_mark_up() {
            return;
        }
        if self.markup.tool == Some(tool) {
            self.cancel_markup_tool(cx);
            return;
        }
        self.cancel_crop(cx);
        self.close_live_text(cx);
        self.selection.committed = None;
        self.selection.tool = None;
        self.markup.tool = Some(tool);
        self.markup.draft = None;
        self.markup.poly_points.clear();
        self.markup.selected = None;
        self.markup.drag = None;
        self.markup.signature_picker = false;
        self.editing = true;
        self.edit_notice = None;
        self.drag_last = None;
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Deactivate the markup tool and clear draft, selection, editor and
    /// picker state. `false` when nothing was active, so Esc keeps
    /// falling through to other owners.
    pub(crate) fn cancel_markup_tool(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.markup.any_active() {
            return false;
        }
        self.markup = MarkupSession {
            tool: None,
            ..MarkupSession::default()
        };
        cx.notify();
        true
    }

    // --- Gesture: press, drag, release ---

    /// A window point as normalized canvas coordinates (`0.0..=1.0`, `y`
    /// from the top) — the space every markup op records.
    fn markup_point(&self, at: gpui::Point<Pixels>) -> Option<(f64, f64)> {
        let image_at = self.image_point(at)?;
        let dims = self.display_dimensions()?;
        let (w, h) = (f64::from(dims.0).max(1.), f64::from(dims.1).max(1.));
        Some((image_at.0 / w, image_at.1 / h))
    }

    /// The selection tolerance in normalized units for the current zoom.
    fn markup_hit_tolerance(&self) -> f64 {
        let Some(dims) = self.display_dimensions() else {
            return 0.02;
        };
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (_, _, dw, _) = self.zoom.displayed_rect(iw, ih, vw, vh);
        HIT_TOLERANCE_PX / dw.max(1.).min(f64::from(dims.0)).max(1.)
    }

    /// The resize-handle grab radius in normalized units.
    fn markup_handle_radius(&self) -> f64 {
        let Some(dims) = self.display_dimensions() else {
            return 0.02;
        };
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (_, _, dw, _) = self.zoom.displayed_rect(iw, ih, vw, vh);
        HANDLE_RADIUS_PX / dw.max(1.).min(f64::from(dims.0)).max(1.)
    }

    /// The topmost item at `point`, within `tolerance`.
    fn markup_hit(&self, point: (f64, f64), tolerance: f64) -> Option<usize> {
        self.markup_items()
            .iter()
            .rposition(|item| item.hit(point, tolerance))
    }

    /// The handle (`0`..`3`) at `point` on the selected item's bounds, if
    /// one is under the grab radius.
    fn markup_handle_at(&self, point: (f64, f64)) -> Option<usize> {
        let (x, y, w, h) = self.markup_items().get(self.markup.selected?)?.bounds();
        let radius = self.markup_handle_radius();
        let near = |a: (f64, f64)| (a.0 - point.0).hypot(a.1 - point.1) <= radius;
        let corners = [(x, y), (x + w, y), (x, y + h), (x + w, y + h)];
        corners.into_iter().position(near)
    }

    /// Press while a markup tool is armed: anchor a draft, or select and
    /// start a move/resize on the item under the cursor.
    pub(crate) fn markup_drag_start(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tool) = self.markup.tool else {
            return;
        };
        let Some(at) = self.markup_point(position) else {
            return;
        };
        // The callout editor owns clicks elsewhere: commit first, so the
        // words land and the next press starts fresh.
        if self.markup.callout.is_some() {
            self.commit_callout(window, cx);
            return;
        }
        if tool == MarkupTool::Select {
            let items = self.markup_items();
            if let Some(handle) = self.markup_handle_at(at) {
                let Some(index) = self.markup.selected.filter(|&i| i < items.len()) else {
                    return;
                };
                let original = items[index].clone();
                self.markup.drag = Some(MarkupDrag {
                    index,
                    start: at,
                    original: original.clone(),
                    resize_handle: Some(handle),
                    preview: original,
                });
                cx.notify();
                return;
            }
            match self.markup_hit(at, self.markup_hit_tolerance()) {
                Some(index) => {
                    let original = self.markup_items()[index].clone();
                    self.markup.selected = Some(index);
                    self.markup.drag = Some(MarkupDrag {
                        index,
                        start: at,
                        original: original.clone(),
                        resize_handle: None,
                        preview: original,
                    });
                }
                None => self.markup.selected = None,
            }
            cx.notify();
            return;
        }
        if tool == MarkupTool::Polygon {
            self.markup.poly_points.push(at);
            cx.notify();
            return;
        }
        if tool.uses_shape_draft() {
            let kind = match tool {
                MarkupTool::Rectangle => ShapeKind::Rectangle,
                MarkupTool::Oval => ShapeKind::Oval,
                MarkupTool::Line => ShapeKind::Line,
                MarkupTool::Arrow => ShapeKind::Arrow,
                MarkupTool::Ink => ShapeKind::Ink,
                MarkupTool::Star | MarkupTool::Bubble | MarkupTool::Text | MarkupTool::Loupe => {
                    ShapeKind::Rectangle
                }
                MarkupTool::Select | MarkupTool::Polygon => unreachable!("handled above"),
            };
            let mut draft = ShapeDraft::begin(kind);
            draft.press(at);
            self.markup.draft = Some(draft);
            cx.notify();
        }
    }

    pub(crate) fn markup_drag_move(
        &mut self,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.markup_point(position) else {
            return;
        };
        if let Some(draft) = &mut self.markup.draft {
            draft.drag(at);
            cx.notify();
            return;
        }
        if let Some(drag) = &mut self.markup.drag {
            if let Some(handle) = drag.resize_handle {
                drag.preview = drag
                    .original
                    .resized(handle, at)
                    .unwrap_or_else(|| drag.original.clone());
            } else {
                drag.preview = drag
                    .original
                    .moved(at.0 - drag.start.0, at.1 - drag.start.1);
            }
            cx.notify();
        }
    }

    /// Release: commit the draft as one undoable `AddMarkup`, or the drag
    /// as one undoable `ReplaceMarkup` (the whole gesture is one step).
    pub(crate) fn markup_drag_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.markup.draft.take() {
            let color = self.markup.color;
            self.commit_draft(&draft, color, window, cx);
            return;
        }
        if let Some(drag) = self.markup.drag.take() {
            let index = drag.index;
            if drag.preview != drag.original && index < self.markup_items().len() {
                self.apply_edit(
                    ImageEditOp::ReplaceMarkup {
                        index,
                        item: drag.preview,
                    },
                    window,
                    cx,
                );
            }
            cx.notify();
        }
    }

    /// Commit a finished draft: the seven shared shapes go through the
    /// model as-is; the image-only kinds dress the dragged box.
    fn commit_draft(
        &mut self,
        draft: &ShapeDraft,
        color: MarkupColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tool = self.markup.tool;
        let Some(base) = self.dimensions else {
            return;
        };
        let size = self.edits.display_size(base);
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        let item = match tool {
            Some(MarkupTool::Star) => draft
                .geometry()
                .and_then(|geometry| item_box(&geometry))
                .and_then(|rect| MarkupItem::star(color, rect)),
            Some(MarkupTool::Bubble) => draft
                .geometry()
                .and_then(|geometry| item_box(&geometry))
                .and_then(|rect| MarkupItem::bubble(color, rect)),
            Some(MarkupTool::Loupe) => draft
                .geometry()
                .and_then(|geometry| item_box(&geometry))
                .and_then(|rect| MarkupItem::loupe(color, rect)),
            Some(MarkupTool::Text) => draft
                .geometry()
                .and_then(|geometry| item_box(&geometry))
                .and_then(|rect| MarkupItem::text(color, rect, CALLOUT_TEXT)),
            _ => draft.shape(color).map(MarkupItem::Shape),
        };
        let Some(item) = item
            .map(|item| self.apply_default_style(item))
            .filter(|item| item.is_valid())
        else {
            cx.notify();
            return;
        };
        self.apply_edit(ImageEditOp::AddMarkup(item.clone()), window, cx);
        // A text callout opens its inline editor on the placed item.
        if tool == Some(MarkupTool::Text) {
            let index = self.markup_items().len().saturating_sub(1);
            self.open_callout_editor(index, window, cx);
        }
        cx.notify();
    }

    /// Finish a polygon drag: its accumulated vertices close into one
    /// filled polygon.
    pub(crate) fn commit_polygon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let points = std::mem::take(&mut self.markup.poly_points);
        let Some(item) = MarkupItem::polygon(self.markup.color, points)
            .map(|item| self.apply_default_style(item))
        else {
            cx.notify();
            return;
        };
        self.apply_edit(ImageEditOp::AddMarkup(item), window, cx);
    }

    // --- Text callouts ---

    /// Open the inline editor on a placed callout.
    fn open_callout_editor(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .markup_items()
            .get(index)
            .and_then(|item| match item {
                MarkupItem::Shape(shape) if shape.kind == ShapeKind::Text => {
                    Some(shape.text.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        let input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx).placeholder("Callout text…")
        });
        input.update(cx, |input, cx| {
            input.set_text(&current, window, cx);
            input.focus(window, cx);
            // Typing replaces the stand-in words of a new callout.
            if current == CALLOUT_TEXT {
                input.select_all(window, cx);
            }
        });
        // Enter commits the typed text; a blur (clicking elsewhere or
        // Esc through the input) commits too — the words stay placed.
        self.callout_sub = Some(
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                    this.commit_callout(window, cx);
                } else if matches!(event, gpui_component::input::InputEvent::Blur) {
                    this.commit_callout(window, cx);
                }
            }),
        );
        self.markup.callout = Some(CalloutEditor { index, input });
    }

    /// Commit the callout editor: one undoable `ReplaceMarkup` with the
    /// typed text. An empty text leaves the item untouched.
    pub(crate) fn commit_callout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.markup.callout.take() else {
            return;
        };
        let text = editor.input.read(cx).value().to_string();
        window.focus(&self.shell.focus, cx);
        if let Some(item) = self.markup_items().get(editor.index).cloned()
            && let Some(updated) = item.with_text(text.trim())
            && updated != item
        {
            self.apply_edit(
                ImageEditOp::ReplaceMarkup {
                    index: editor.index,
                    item: updated,
                },
                window,
                cx,
            );
        }
        cx.notify();
    }

    // --- Item verbs ---

    /// Delete the selected item as one undoable step.
    pub(crate) fn delete_markup_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.markup.selected.take() else {
            return;
        };
        if index < self.markup_items().len() {
            self.apply_edit(ImageEditOp::RemoveMarkup(index), window, cx);
        }
    }

    fn apply_default_style(&self, item: MarkupItem) -> MarkupItem {
        let MarkupItem::Shape(mut shape) = item else {
            return item;
        };
        let fillable = !matches!(
            shape.kind,
            ShapeKind::Line | ShapeKind::Arrow | ShapeKind::Ink | ShapeKind::Loupe
        );
        if fillable && let Some(fill) = self.markup.fill {
            shape.style.fill = fill;
        }
        if shape.kind != ShapeKind::Loupe
            && let Some(width) = self.markup.width
        {
            shape.style.width = width;
        }
        if shape.kind == ShapeKind::Text
            && let Some(size) = self.markup.font_size
        {
            shape.style.font_size = size;
        }
        MarkupItem::Shape(shape)
    }

    pub(crate) fn set_markup_color(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(&color) = omni_core::pdf_markup::PALETTE.get(index) else {
            return;
        };
        self.markup.color = color;
        if let Some(sel) = self.markup.selected
            && let Some(item) = self.markup_items().get(sel).cloned()
        {
            self.replace_keeping_selection(sel, item.recolored(color), window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_markup_fill(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fill = match index {
            None => None,
            Some(i) => {
                let Some(&color) = omni_core::pdf_markup::PALETTE.get(i) else {
                    return;
                };
                Some(color)
            }
        };
        self.markup.fill = Some(fill);
        if let Some(sel) = self.markup.selected
            && let Some(MarkupItem::Shape(mut shape)) = self.markup_items().get(sel).cloned()
            && !matches!(
                shape.kind,
                ShapeKind::Line | ShapeKind::Arrow | ShapeKind::Ink | ShapeKind::Loupe
            )
        {
            shape.style.fill = fill;
            self.replace_keeping_selection(sel, MarkupItem::Shape(shape), window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_markup_width(
        &mut self,
        width: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.markup.width = Some(width);
        if let Some(sel) = self.markup.selected
            && let Some(MarkupItem::Shape(mut shape)) = self.markup_items().get(sel).cloned()
            && shape.kind != ShapeKind::Loupe
        {
            shape.style.width = width;
            self.replace_keeping_selection(sel, MarkupItem::Shape(shape), window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn set_markup_text_size(
        &mut self,
        size: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.markup.font_size = Some(size);
        if let Some(sel) = self.markup.selected
            && let Some(MarkupItem::Shape(mut shape)) = self.markup_items().get(sel).cloned()
            && shape.kind == ShapeKind::Text
        {
            shape.style.font_size = size;
            self.replace_keeping_selection(sel, MarkupItem::Shape(shape), window, cx);
        } else {
            cx.notify();
        }
    }

    /// Build the shared Style popover descriptor (#720).
    pub(crate) fn style_control(&self) -> omni_core::tab_toolbar::StyleControl<Command> {
        use omni_core::pdf_markup::{BORDER_WIDTHS, FONT_SIZES, LINE_WIDTHS, SHAPE_STROKE_POINTS};
        let items = self.markup_items();
        let selected = self.markup.selected.and_then(|i| items.get(i));
        let (color, fill, width, font_size, is_text, fill_reason, width_reason, size_reason) =
            match selected {
                Some(MarkupItem::Shape(shape)) => {
                    let fillable = !matches!(
                        shape.kind,
                        ShapeKind::Line | ShapeKind::Arrow | ShapeKind::Ink | ShapeKind::Loupe
                    );
                    let width_ok = shape.kind != ShapeKind::Loupe;
                    let is_text = shape.kind == ShapeKind::Text;
                    (
                        shape.color,
                        shape.style.fill,
                        shape.style.width,
                        shape.style.font_size,
                        is_text,
                        (!fillable).then(|| "Not used by this shape".to_owned()),
                        (!width_ok).then(|| "Not used by this shape".to_owned()),
                        (!is_text).then(|| "Select a text callout".to_owned()),
                    )
                }
                Some(MarkupItem::Signature { color, .. }) => (
                    *color,
                    None,
                    SHAPE_STROKE_POINTS as u8,
                    FONT_SIZES[1],
                    false,
                    Some("Not used by signatures".to_owned()),
                    Some("Not used by signatures".to_owned()),
                    Some("Not used by signatures".to_owned()),
                ),
                None => (
                    self.markup.color,
                    self.markup.fill.flatten(),
                    self.markup.width.unwrap_or(SHAPE_STROKE_POINTS as u8),
                    self.markup.font_size.unwrap_or(FONT_SIZES[1]),
                    self.markup.tool == Some(MarkupTool::Text),
                    None,
                    None,
                    None,
                ),
            };
        let widths: &[u8] = if is_text {
            &BORDER_WIDTHS
        } else {
            &LINE_WIDTHS
        };
        let img = |c| Command::Viewer(ViewerCommand::Image(c));
        crate::toolbar::style_popover::build_style_control(
            color,
            fill,
            width,
            widths,
            font_size,
            None,
            fill_reason,
            width_reason,
            size_reason,
            |i| img(ImageViewCommand::SetMarkupColor(i)),
            |i| img(ImageViewCommand::SetMarkupFill(i)),
            |w| img(ImageViewCommand::SetMarkupWidth(w)),
            |s| img(ImageViewCommand::SetMarkupTextSize(s)),
        )
    }

    /// Cycle the selected item's color (one undoable step), or advance
    /// the color new markup uses when nothing is selected — the palette's
    /// single color button covers both.
    pub(crate) fn cycle_markup_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.markup.color = self.markup.color.cycle();
        if let Some(index) = self.markup.selected
            && let Some(item) = self.markup_items().get(index).cloned()
        {
            self.replace_keeping_selection(index, item.recolored(self.markup.color), window, cx);
        }
    }

    /// The selected item as `command` would restyle it, when it applies.
    fn restyled_selection(&self, command: ImageViewCommand) -> Option<(usize, MarkupItem)> {
        let index = self.markup.selected?;
        let item = self.markup_items().get(index)?.clone();
        let next = match command {
            ImageViewCommand::CycleMarkupFill => item.with_next_fill(),
            ImageViewCommand::CycleMarkupWidth => item.with_next_width(),
            ImageViewCommand::CycleMarkupTextSize => item.with_next_font_size(),
            _ => None,
        }?;
        Some((index, next))
    }

    pub(crate) fn can_restyle_markup(&self, command: ImageViewCommand) -> bool {
        self.can_mark_up()
            && match command {
                ImageViewCommand::EditMarkupText => self.selected_callout(),
                _ => self.restyled_selection(command).is_some(),
            }
    }

    /// Apply one style cycle to the selected item as one undoable step.
    pub(crate) fn restyle_markup_selection(
        &mut self,
        command: ImageViewCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, item)) = self.restyled_selection(command) {
            self.replace_keeping_selection(index, item, window, cx);
        }
    }

    /// Replace one item and leave it selected, so restyles can repeat. Every
    /// other history change drops the selection.
    fn replace_keeping_selection(
        &mut self,
        index: usize,
        item: MarkupItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_edit(ImageEditOp::ReplaceMarkup { index, item }, window, cx);
        self.markup.selected = Some(index);
    }

    /// Whether the selected item is a text callout.
    pub(crate) fn selected_callout(&self) -> bool {
        self.markup
            .selected
            .and_then(|index| self.markup_items().get(index).cloned())
            .is_some_and(
                |item| matches!(item, MarkupItem::Shape(shape) if shape.kind == ShapeKind::Text),
            )
    }

    pub(crate) fn edit_markup_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.markup.selected.filter(|_| self.selected_callout()) {
            self.open_callout_editor(index, window, cx);
            cx.notify();
        }
    }

    // --- The shared signature library ---

    /// Load the encrypted signature library the PDF viewer writes (same
    /// store, same container, same Keychain key) and open the picker.
    /// A store failure surfaces honestly in the footer notice.
    pub(crate) fn open_signature_picker(&mut self, cx: &mut Context<Self>) {
        if !self.can_mark_up() {
            return;
        }
        // One owner at a time, like every other markup surface.
        self.cancel_crop(cx);
        self.close_live_text(cx);
        self.markup.tool = None;
        self.markup.draft = None;
        self.markup.poly_points.clear();
        self.markup.selected = None;
        self.markup.drag = None;
        self.markup.signature_picker = true;
        cx.notify();
    }

    /// The saved signatures for the picker: loaded fresh from the shared
    /// encrypted store on every open, so edits made in a PDF tab are
    /// visible immediately. `Err` carries the store's own message.
    pub(crate) fn load_saved_signatures(&self, cx: &App) -> Result<Vec<SavedSignature>, String> {
        let _ = cx;
        #[cfg(test)]
        if let Some(provider) = TEST_KEY_PROVIDER.with(|slot| slot.borrow().clone()) {
            let store = SignatureStore::new(&crate::files::signatures_dir(), provider);
            return store.load().map_err(|err| err.to_string());
        }
        #[cfg(target_os = "macos")]
        let provider: Arc<dyn SignatureKeyProvider> =
            Arc::new(omni_core::keychain::KeychainSignatureKeyProvider);
        #[cfg(not(target_os = "macos"))]
        let provider: Arc<dyn SignatureKeyProvider> = Arc::new(SyntheticKeyProvider([0u8; 32]));
        let store = SignatureStore::new(&crate::files::signatures_dir(), provider);
        store.load().map_err(|err| err.to_string())
    }

    /// Place saved signature `index` at the image's center as one
    /// undoable markup op: the store stays the only storage; the op
    /// snapshots the content it renders, like every other session op.
    pub(crate) fn place_signature(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.markup.signature_picker = false;
        let signatures = match self.load_saved_signatures(cx) {
            Ok(signatures) => signatures,
            Err(reason) => {
                self.edit_notice = Some(reason);
                cx.notify();
                return;
            }
        };
        let Some(saved) = signatures.get(index) else {
            return;
        };
        let rect = default_placement_rect(&saved.content);
        let Some(item) = MarkupItem::signature(
            saved.id.clone(),
            self.markup.color,
            rect,
            saved.content.clone(),
        ) else {
            return;
        };
        self.apply_edit(ImageEditOp::AddMarkup(item), window, cx);
        cx.notify();
    }

    // --- Overlay ---

    /// The live markup overlay: the in-flight draft, the selected item's
    /// handles, the callout editor and the signature picker. Crop mode
    /// owns the canvas while it is open, so markup chrome yields to it.
    pub(crate) fn markup_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.crop.is_some() || !self.can_mark_up() {
            return None;
        }
        let tool_active = self.markup.tool.is_some()
            || self.markup.callout.is_some()
            || self.markup.signature_picker;
        if !tool_active {
            return None;
        }
        let dims = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (sx, sy) = (dw / f64::from(dims.0), dh / f64::from(dims.1));
        let to_window = |at: (f64, f64)| (x + at.0 * sx, y + at.1 * sy);
        let theme = cx.theme().clone();
        let stroke_px = stroke_width_px(dims.0, dims.1).max(1.) * sx.min(sy).max(0.5);

        // The live draft outline.
        let draft_points: Vec<gpui::Point<Pixels>> = self
            .markup
            .draft
            .as_ref()
            .and_then(|draft| draft.geometry())
            .map(|geometry| match geometry {
                ShapeGeometry::Corners { from, to } => vec![from, to],
                ShapeGeometry::Ink { points } => points,
            })
            .map(|points| {
                points
                    .iter()
                    .map(|&(px_, py)| {
                        point(
                            px(to_window((px_, py)).0 as f32),
                            px(to_window((px_, py)).1 as f32),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let draft_close = self.markup.tool == Some(MarkupTool::Star)
            || self.markup.tool == Some(MarkupTool::Rectangle)
            || self.markup.tool == Some(MarkupTool::Bubble)
            || self.markup.tool == Some(MarkupTool::Text)
            || self.markup.tool == Some(MarkupTool::Loupe)
            || self.markup.tool == Some(MarkupTool::Oval);
        let draft_layer = (!draft_points.is_empty()).then(|| {
            let points = draft_points;
            let color = theme.primary;
            let close = draft_close;
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _: &mut App| {
                    let mut builder = gpui::PathBuilder::stroke(px(stroke_px as f32));
                    for (index, at) in points.iter().enumerate() {
                        let at = point(bounds.origin.x + at.x, bounds.origin.y + at.y);
                        if index == 0 {
                            builder.move_to(at);
                        } else {
                            builder.line_to(at);
                        }
                    }
                    if close {
                        builder.close();
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .absolute()
            .inset_0()
        });

        // The selected item's bounds handles.
        let items = self.markup_items();
        let handles: Vec<gpui::Point<Pixels>> = self
            .markup
            .selected
            .and_then(|index| items.get(index))
            .map(|item| item.bounds())
            .map(|(bx, by, bw, bh)| {
                [(bx, by), (bx + bw, by), (bx, by + bh), (bx + bw, by + bh)]
                    .into_iter()
                    .map(|(hx, hy)| {
                        let (wx, wy) = to_window((hx, hy));
                        point(px(wx as f32), px(wy as f32))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let handle_dots = handles.into_iter().map(|at| {
            div()
                .absolute()
                .left(at.x - px(5.))
                .top(at.y - px(5.))
                .size(px(10.))
                .rounded_full()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
        });

        // The selection outline (a border div over the item's bounds).
        let outline = self
            .markup
            .selected
            .and_then(|index| items.get(index))
            .map(|item| item.bounds())
            .map(|(bx, by, bw, bh)| {
                let (wx, wy) = to_window((bx, by));
                div()
                    .absolute()
                    .left(px(wx as f32))
                    .top(px(wy as f32))
                    .w(px((bw * sx) as f32))
                    .h(px((bh * sy) as f32))
                    .border_1()
                    .border_color(theme.primary)
            });

        // The callout editor card rides above the canvas.
        let callout = self.markup.callout.as_ref().map(|editor| {
            let input = editor.input.clone();
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("image-markup-callout")
                        .occlude()
                        .w(px(280.))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .child(
                            gpui_component::input::Input::new(&input)
                                .aria_label("Markup text")
                                .xsmall(),
                        ),
                )
        });

        Some(
            div()
                .absolute()
                .inset_0()
                .children(outline)
                .children(draft_layer)
                .children(handle_dots)
                .children(callout)
                .into_any_element(),
        )
    }

    /// The signature picker card: the shared library's entries, newest
    /// last, each placing on click. Loaded fresh so PDF-tab edits show.
    pub(crate) fn signature_picker_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.markup.signature_picker {
            return None;
        }
        let run = self.shell.workspace_run.clone();
        let signatures = self.load_saved_signatures(cx);
        let theme = cx.theme().clone();
        let (rows, error) = match signatures {
            Ok(signatures) => (signatures, None),
            Err(reason) => (Vec::new(), Some(reason)),
        };
        let entries: Vec<gpui::AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(index, saved)| {
                let run = run.clone();
                let command = Command::Viewer(ViewerCommand::Image(
                    ImageViewCommand::PlaceSignature(index),
                ));
                div()
                    .id(("image-signature-row", index))
                    .role(Role::Button)
                    .aria_label(format!("Place signature {}", saved.preview(48)))
                    .px_2()
                    .py_1()
                    .text_size(px(12.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.background))
                    .on_press(move |_, window, cx| {
                        if let Some(run) = &run {
                            let run = run.clone();
                            window.defer(cx, move |window, cx| run(command, window, cx));
                        }
                    })
                    .child(saved.preview(48))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty().then(|| {
            div()
                .px_2()
                .py_1()
                .text_size(px(12.))
                .text_color(theme.muted_foreground)
                .child(gpui::text!(if let Some(reason) = &error {
                    format!("The signature library is unavailable: {reason}")
                } else {
                    "No saved signatures yet — capture one in a PDF tab's signature panel"
                        .to_owned()
                }))
        });
        let cancel = {
            let run = run.clone();
            div()
                .id("image-signature-cancel")
                .role(Role::Button)
                .aria_label("Cancel")
                .px_2()
                .py_1()
                .text_size(px(12.))
                .cursor_pointer()
                .text_color(theme.muted_foreground)
                .hover(|s| s.text_color(theme.foreground))
                .child("Cancel")
                .on_press(move |_, window, cx| {
                    if let Some(run) = &run {
                        let command = Command::Viewer(ViewerCommand::Image(
                            ImageViewCommand::CancelMarkupTool,
                        ));
                        let run = run.clone();
                        window.defer(cx, move |window, cx| run(command, window, cx));
                    }
                })
        };
        Some(
            div()
                .absolute()
                .top_10()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("image-signature-picker")
                        .occlude()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .min_w(px(260.))
                        .max_w(px(420.))
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .children(empty)
                        .children(entries)
                        .child(div().border_t_1().border_color(theme.border).child(cancel)),
                )
                .into_any_element(),
        )
    }

    // --- Tests ---

    #[cfg(test)]
    pub(crate) fn armed_markup_tool(&self) -> Option<&'static str> {
        self.markup.tool.as_ref().map(|tool| tool.label())
    }
}

/// The dragged box as a normalized `(x, y, w, h)` rect, whatever corner
/// order the drag ended in.
fn item_box(geometry: &ShapeGeometry) -> Option<(f64, f64, f64, f64)> {
    match geometry {
        ShapeGeometry::Corners { from, to } => Some((
            from.0.min(to.0),
            from.1.min(to.1),
            (from.0 - to.0).abs(),
            (from.1 - to.1).abs(),
        )),
        ShapeGeometry::Ink { .. } => None,
    }
}

use crate::commands::Command;

#[cfg(test)]
impl ImageView {
    /// Place an item through the real recording seam (the same
    /// `apply_edit` the drag end uses), for windowed tests that cannot
    /// synthesize pointer drags.
    pub(crate) fn markup_test_place(
        &mut self,
        item: MarkupItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_edit(ImageEditOp::AddMarkup(item), window, cx);
    }

    /// Select the topmost item at a normalized point through the real
    /// hit test.
    pub(crate) fn markup_test_select(&mut self, at: (f64, f64)) -> bool {
        match self.markup_hit(at, self.markup_hit_tolerance()) {
            Some(index) => {
                self.markup.selected = Some(index);
                true
            }
            None => false,
        }
    }

    pub(crate) fn markup_test_items(&self) -> Vec<MarkupItem> {
        self.markup_items()
    }

    /// Open the inline callout editor on `index` (test seam).
    pub(crate) fn markup_test_open_callout(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_callout_editor(index, window, cx);
    }

    pub(crate) fn markup_test_callout_open(&self) -> bool {
        self.markup.callout.is_some()
    }

    /// What the callout editor holds and which part of it is selected.
    pub(crate) fn markup_test_callout_text(&self, cx: &gpui::App) -> (String, String) {
        let input = self.markup.callout.as_ref().expect("editor").input.read(cx);
        (input.value().into(), input.selected_value().into())
    }

    /// Where the normalized image point `rel` sits in the window.
    pub(crate) fn markup_test_screen_point(&self, rel: (f64, f64)) -> gpui::Point<Pixels> {
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        self.viewport_bounds.origin
            + gpui::point(px((x + rel.0 * dw) as f32), px((y + rel.1 * dh) as f32))
    }

    pub(crate) fn markup_test_callout_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        use gpui::Focusable as _;
        self.markup
            .callout
            .as_ref()
            .is_some_and(|editor| editor.input.focus_handle(cx).is_focused(window))
    }
}
