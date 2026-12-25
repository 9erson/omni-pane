//! The single row a toolbar is laid out on: measures its controls against the
//! width it is given and shows what `omni_core::tab_toolbar::fit` keeps.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Style, Window, point, px, relative, size,
};
use omni_core::tab_toolbar::{Room, Section, Slot, fit};

use crate::commands::Command;

/// Something on the row the keyboard can reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Stop {
    Tool(Command),
    /// A dropdown, by its id. The `»` menu and the Save menu are two.
    Group(&'static str),
    /// The shared Style popover, by its id.
    Style(&'static str),
    Save,
    View(usize),
}

/// What a toolbar remembers between frames: where the keyboard is on it and
/// what the last layout showed. Runtime only.
pub(crate) struct ToolbarNav {
    /// Held by the toolbar as one stop; [`Self::current`] is the highlight
    /// inside it.
    pub(super) focus: FocusHandle,
    pub(super) current: Cell<Option<Stop>>,
    pub(super) stops: RefCell<Vec<Stop>>,
    /// The controls in the `»` menu.
    pub(super) hidden: RefCell<Vec<Stop>>,
    /// Where each dropdown button was painted.
    pub(super) bounds: RefCell<HashMap<&'static str, Bounds<Pixels>>>,
}

impl ToolbarNav {
    pub(super) fn new(cx: &App) -> Rc<Self> {
        Rc::new(Self {
            focus: cx.focus_handle(),
            current: Default::default(),
            stops: Default::default(),
            hidden: Default::default(),
            bounds: Default::default(),
        })
    }

    /// Move the highlight by `step` stops, around the ends.
    pub(super) fn step(&self, step: isize) {
        let stops = self.stops.borrow();
        let Some(last) = stops.len().checked_sub(1) else {
            return;
        };
        let at = stops
            .iter()
            .position(|stop| Some(*stop) == self.current.get());
        let next = match (at, step) {
            (None, _) => 0,
            (Some(0), -1) => last,
            (Some(at), step) => (at as isize + step) as usize % stops.len(),
        };
        self.current.set(Some(stops[next]));
    }

    pub(super) fn go_to_end(&self, last: bool) {
        let stops = self.stops.borrow();
        self.current
            .set(if last { stops.last() } else { stops.first() }.copied());
    }
}

pub(super) struct RowControl {
    pub(super) section: Section,
    pub(super) priority: u8,
    pub(super) stop: Stop,
    pub(super) element: AnyElement,
}

/// Save and the view switch, with and without their labels.
pub(super) struct Trailing {
    pub(super) full: AnyElement,
    pub(super) compact: AnyElement,
    pub(super) stops: Vec<Stop>,
}

pub(super) struct ToolbarRow {
    pub(super) controls: Vec<RowControl>,
    pub(super) more: AnyElement,
    pub(super) more_stop: Stop,
    pub(super) trailing: Trailing,
    /// Draws the line between two sections.
    pub(super) divider: Box<dyn Fn(&App) -> AnyElement>,
    pub(super) nav: Rc<ToolbarNav>,
}

impl Element for ToolbarRow {
    type RequestLayoutState = ();
    /// What is on the row this frame.
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        style.min_size.width = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let natural = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let measure = |element: &mut AnyElement, window: &mut Window, cx: &mut App| {
            element.layout_as_root(natural, window, cx)
        };
        let mut sizes = Vec::with_capacity(self.controls.len());
        for control in &mut self.controls {
            sizes.push(measure(&mut control.element, window, cx));
        }
        let more = measure(&mut self.more, window, cx);
        let full = measure(&mut self.trailing.full, window, cx);
        let compact = measure(&mut self.trailing.compact, window, cx);
        let divider = measure(&mut (self.divider)(cx), window, cx);
        let slots: Vec<_> = self
            .controls
            .iter()
            .zip(&sizes)
            .map(|(control, size)| Slot {
                width: size.width.as_f32(),
                priority: control.priority,
                section: control.section,
            })
            .collect();
        let fit = fit(
            &slots,
            Room {
                total: bounds.size.width.as_f32(),
                divider: divider.width.as_f32(),
                more: more.width.as_f32(),
                trailing: full.width.as_f32(),
            },
        );

        let mut placed = Vec::new();
        let mut place = |mut element: AnyElement,
                         x: Pixels,
                         height: Pixels,
                         window: &mut Window,
                         cx: &mut App| {
            let y = bounds.origin.y + (bounds.size.height - height) / 2.;
            element.prepaint_at(point(x, y), window, cx);
            placed.push(element);
        };
        let (mut stops, mut hidden) = (Vec::new(), Vec::new());
        let mut x = bounds.origin.x;
        let mut section = None;
        let controls = std::mem::take(&mut self.controls);
        for ((control, size), shown) in controls.into_iter().zip(sizes).zip(&fit.shown) {
            if !shown {
                hidden.push(control.stop);
                continue;
            }
            if section.is_some_and(|last| last != control.section) {
                let mut line = (self.divider)(cx);
                line.layout_as_root(natural, window, cx);
                place(line, x, divider.height, window, cx);
                x += divider.width;
            }
            section = Some(control.section);
            stops.push(control.stop);
            place(control.element, x, size.height, window, cx);
            x += size.width;
        }
        if !hidden.is_empty() {
            stops.push(self.more_stop);
            let button = std::mem::replace(&mut self.more, gpui::Empty.into_any_element());
            place(button, x, more.height, window, cx);
        }
        stops.extend(self.trailing.stops.iter().copied());
        let (trailing, size) = if fit.compact {
            (&mut self.trailing.compact, compact)
        } else {
            (&mut self.trailing.full, full)
        };
        let trailing = std::mem::replace(trailing, gpui::Empty.into_any_element());
        // Flush right, but never over the `»` menu.
        let right = bounds.right() - size.width;
        let after = if hidden.is_empty() { x } else { x + more.width };
        place(trailing, right.max(after), size.height, window, cx);

        // The highlight never rests on a control that left the row.
        if !self
            .nav
            .current
            .get()
            .is_some_and(|current| stops.contains(&current))
        {
            self.nav.current.set(stops.first().copied());
            if self.nav.focus.is_focused(window) {
                window.on_next_frame(|window, _| window.refresh());
            }
        }
        self.nav.stops.replace(stops);
        self.nav.hidden.replace(hidden);
        placed
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        placed: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for element in placed {
            element.paint(window, cx);
        }
    }
}
