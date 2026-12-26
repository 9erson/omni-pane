//! 3D models (#728).

use gpui_kit_assets::IconName;

use super::{ToolbarDecl, save_copy, tool};
use crate::commands::Command;
use crate::viewer_commands::{Model3dCommand, ViewerCommand};

const fn model3d(command: Model3dCommand) -> Command {
    Command::Viewer(ViewerCommand::Model3d(command))
}

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    tools: &[
        // #772: the 3D source editor's wrap control; the gate only offers
        // it while the source editor is open.
        tool(Command::ToggleWordWrap, IconName::TextWrap).toggle(),
        tool(
            model3d(Model3dCommand::ToggleAnnotationTool),
            IconName::StickyNote,
        )
        .toggle(),
        tool(
            model3d(Model3dCommand::DeleteSelectedAnnotation),
            IconName::Delete,
        ),
    ],
    save: &[save_copy(model3d(Model3dCommand::SaveAnnotationsCopy))],
    ..ToolbarDecl::NONE
};

#[cfg(test)]
mod tests {
    use super::super::settle;

    use gpui::TestAppContext;

    use super::super::test_support::ToolbarExt as _;
    use crate::command_offer_test::{folder, open};
    use crate::commands::Command;
    use crate::viewer_commands::{Model3dCommand, ViewerCommand};

    fn model3d(cmd: Model3dCommand) -> Command {
        Command::Viewer(ViewerCommand::Model3d(cmd))
    }

    #[gpui::test]
    fn model3d_toolbar_shows_annotation_commands_and_reasons(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = folder(
            "m3d-tb",
            &[("cube.obj", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n")],
        );
        let h = open(cx, vec![dir.join("cube.obj")]);
        settle(cx);

        let add = model3d(Model3dCommand::ToggleAnnotationTool);
        let delete = model3d(Model3dCommand::DeleteSelectedAnnotation);
        let save = model3d(Model3dCommand::SaveAnnotationsCopy);

        let toolbar = h.toolbar(cx).expect("3d toolbar");
        assert!(toolbar.available().contains(&add));
        assert!(toolbar.reason(delete).is_some());
        assert!(toolbar.reason(save).is_some());
        h.assert_toolbar_agrees(cx);

        let tab = h.current(cx);
        h.press_tool(cx, tab, add);
        let toolbar = h.toolbar(cx).expect("3d toolbar");
        assert!(toolbar.is_on(add));
    }
}
