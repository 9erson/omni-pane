//! Copies of unsaved imports (#460): a Save Copy writes beside its source,
//! but an import's source sits in Omni Pane's own storage, where the user
//! would never find the copy. The finished copy moves to wherever a save
//! panel says instead.

use std::path::PathBuf;

use gpui::AsyncApp;
use omni_core::clipboard_import::{is_staged, publish_staged, remove_staged};

/// Pass a finished copy through: one beside an ordinary file stays put, one
/// beside a staged import moves to the folder the user picks. Cancelling
/// the panel deletes the copy; the import itself is untouched either way.
pub(crate) async fn place_copy(
    copy: Result<PathBuf, String>,
    cx: &mut AsyncApp,
) -> Result<PathBuf, String> {
    let copy = copy?;
    if !is_staged(&copy) {
        return Ok(copy);
    }
    let name = crate::name(&copy);
    let answer = cx.update(|cx| crate::file_dialog::new_path(cx, &crate::home(), Some(&name)));
    let result = match answer.await {
        Ok(Ok(Some(destination))) => {
            let from = copy.clone();
            cx.background_executor()
                .spawn(async move {
                    publish_staged(&from, &destination)
                        .map(|()| destination)
                        .map_err(|error| error.to_string())
                })
                .await
        }
        Ok(Ok(None)) => Err("no destination chosen".to_owned()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("the save panel closed".to_owned()),
    };
    remove_staged(&copy);
    result
}
