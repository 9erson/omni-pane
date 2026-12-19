//! Windowed overlay test for the Find & Replace Across Roots panel
//! (issue #32): invoking the command builds the FindRoots overlay with
//! match case off, no in-flight search, and focus already in the search
//! field — through the same overlay constructor the dispatch arm uses.

use gpui::{Focusable, IntoElement, ParentElement, Render, Styled, TestAppContext, div};

use crate::{Preferences, commands};

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn find_across_roots_invocation_opens_the_overlay(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        commands::install(cx);
    });
    let window = cx.add_window(|_, cx| Blank);
    window.update(cx, |_, w, cx| {
        let overlay = commands::find_roots_overlay(w, cx);
        let commands::Overlay::FindRoots {
            search,
            case_sensitive,
            searching,
            results,
            ..
        } = &overlay
        else {
            panic!("invocation must open the FindRoots overlay");
        };
        assert!(!*case_sensitive, "match case defaults off");
        assert!(!*searching);
        assert!(results.is_none());
        assert!(
            search.focus_handle(cx).is_focused(w),
            "focus lands in the search field"
        );
    });
}
