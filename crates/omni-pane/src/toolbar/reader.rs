//! Books, fonts and slides (#728).

use super::ToolbarDecl;

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    convert: Some(&[]),
    ..ToolbarDecl::NONE
};

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::TestAppContext;

    use crate::command_offer_test::{Harness, folder, open};

    fn settle(cx: &mut TestAppContext) {
        for _ in 0..30 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn inspector_rows(h: &Harness, cx: &mut TestAppContext) -> usize {
        h.window
            .update(cx, |_, window, cx| {
                h.workspace
                    .read(cx)
                    .inspector_transform_rows(window, cx)
                    .len()
            })
            .unwrap()
    }

    #[gpui::test]
    fn epub_font_and_slides_show_convert_only_and_drop_inspector_rows(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = folder(
            "reader-tb",
            &[
                ("face.ttf", &omni_core::fonts::fixtures::minimal_ttf("Omni")),
                ("deck.pptx", &omni_core::slides::fixtures::pptx()),
            ],
        );
        crate::epub_dispatch_test::write_epub(&dir.join("book.epub"));

        for name in ["book.epub", "face.ttf", "deck.pptx"] {
            let h = open(cx, vec![dir.join(name)]);
            settle(cx);
            let toolbar = h.toolbar(cx).unwrap_or_else(|| panic!("{name}: toolbar"));
            assert_eq!(toolbar.controls.len(), 1, "{name}");
            assert!(toolbar.group("convert").is_some(), "{name}");
            assert_eq!(inspector_rows(&h, cx), 0, "{name}");
            h.assert_toolbar_agrees(cx);
        }
    }
}
