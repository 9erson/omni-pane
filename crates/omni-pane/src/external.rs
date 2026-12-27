//! Addresses handed to the user's default browser. Windowed tests install an
//! [`Opener`] so no test opens one.

use gpui::{App, Global};
use std::rc::Rc;

pub(crate) struct Opener(pub(crate) Rc<dyn Fn(&str)>);
impl Global for Opener {}

pub(crate) fn open(url: &str, cx: &mut App) {
    match cx.try_global::<Opener>() {
        Some(opener) => (opener.0.clone())(url),
        None => cx.open_url(url),
    }
}
