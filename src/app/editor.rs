//! Having the user change text in their editor.

use std::path::PathBuf;

use crate::error::{Message, Result, fail};
use crate::system::{Edited, Editor, Env};

/// Have the user edit text in something called `file`. Returns what it was changed
/// to, and the directory that it still is in.
pub(super) fn edit(
    editor: &dyn Editor,
    env: &Env,
    file: &str,
    text: &str,
) -> Result<(String, PathBuf)> {
    match editor.edit(env, file, text)? {
        Edited::Saved { text, dir } => Ok((text, dir)),
        Edited::Failed { editor, status } => fail!(Message::EditorFailed { editor, status }),
    }
}

pub(super) fn discard(editor: &dyn Editor, dir: Option<PathBuf>) {
    if let Some(dir) = dir {
        editor.discard(&dir);
    }
}
