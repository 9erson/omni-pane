//! The PDF side of the step-chain builder (#605): the PDF step buttons and the
//! saved pipelines, which load back into the builder to run, edit or delete.

use crate::surface_a11y::OnPress as _;
use gpui::{AnyElement, Context, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants as _},
    input::Input,
};
use omni_core::convert::FormatId;
use omni_core::pipeline::{NumberAt, PipelineStep};

use super::chain::{ChainState, NewStep, add_button};
use crate::Workspace;
use crate::presets_ui::library;

/// The split the field describes: empty is one file per page, a number is
/// every N pages, anything else is page ranges.
fn split_step(text: &str) -> PipelineStep {
    let text = text.trim();
    let every = text.parse().unwrap_or(0);
    PipelineStep::Split {
        ranges: if every > 0 {
            String::new()
        } else {
            text.to_owned()
        },
        every,
    }
}

pub(super) fn step(new: NewStep, numbers: &str, split: &str) -> Option<PipelineStep> {
    Some(match new {
        NewStep::PageNumbers => PipelineStep::PageNumbers {
            text: numbers.to_owned(),
            at: NumberAt::default(),
            start: 1,
            // A zero-padded counter is a Bates number: it runs across files.
            bates: numbers.contains("{n:0"),
        },
        NewStep::Flatten => PipelineStep::Flatten { print: false },
        NewStep::Compress => PipelineStep::Optimize {
            options: Default::default(),
        },
        NewStep::Protect { read_only } => PipelineStep::Protect {
            printing: true,
            copying: !read_only,
            annotating: !read_only,
            assembly: !read_only,
            forms: true,
        },
        NewStep::Split => split_step(split),
        _ => return None,
    })
}

/// Whether the builder is working on PDFs.
pub(super) fn applies(chain: &ChainState) -> bool {
    chain
        .sources
        .iter()
        .any(|s| FormatId::from_path(&s.path) == Some(FormatId::Pdf))
        || chain.recipe.steps.contains(&PipelineStep::MergePdf)
}

pub(super) fn render(chain: &ChainState, cx: &mut Context<Workspace>) -> AnyElement {
    let add = |id, label: &'static str, new, tab, cx: &mut Context<Workspace>| {
        add_button(id, label, new, tab, cx)
    };
    let steps = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(div().w(px(130.)).child(Input::new(&chain.numbers).xsmall()))
        .child(add(
            "chain-add-numbers",
            "+ Page Numbers / Bates",
            NewStep::PageNumbers,
            630,
            cx,
        ))
        .child(add(
            "chain-add-flatten",
            "+ Flatten",
            NewStep::Flatten,
            631,
            cx,
        ))
        .child(add(
            "chain-add-compress",
            "+ Compress",
            NewStep::Compress,
            632,
            cx,
        ))
        .child(add(
            "chain-add-protect",
            "+ Protect",
            NewStep::Protect { read_only: false },
            633,
            cx,
        ))
        .child(add(
            "chain-add-protect-read-only",
            "+ Protect (no copy or edit)",
            NewStep::Protect { read_only: true },
            634,
            cx,
        ))
        .child(div().w(px(90.)).child(Input::new(&chain.split).xsmall()))
        .child(add("chain-add-split", "+ Split", NewStep::Split, 635, cx));
    let recipes: Vec<AnyElement> = library(cx)
        .map(|library| library.recipes.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|recipe| {
            chain
                .sources
                .iter()
                .any(|source| recipe.accepts_path(&source.path))
        })
        .enumerate()
        .map(|(index, recipe)| {
            let (load, delete, builtin) = (recipe.id.clone(), recipe.id.clone(), recipe.builtin);
            let current = chain.recipe.id == recipe.id;
            div()
                .flex()
                .items_center()
                .child(
                    crate::ui::labeled_button(("chain-load", index), gpui_component::Size::XSmall)
                        .when(current, |b| b.primary())
                        .label(recipe.name.clone())
                        .on_press(cx.listener(move |this, _, _, cx| this.chain_load(&load, cx))),
                )
                .child(
                    Button::new(("chain-delete", index))
                        .xsmall()
                        .ghost()
                        .label("✕")
                        .on_press(cx.listener(move |this, _, _, cx| {
                            this.preset_delete(&delete, builtin, cx)
                        })),
                )
                .into_any_element()
        })
        .collect();
    let muted = cx.theme().muted_foreground;
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(steps)
        .when(!recipes.is_empty(), |el| {
            el.child(
                div()
                    .debug_selector(|| "chain-saved".into())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(muted)
                            .child("Saved pipelines (✕ twice deletes)"),
                    )
                    .children(recipes),
            )
        })
        .into_any_element()
}
