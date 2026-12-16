use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, MutexGuard};

use stuva::{Edited, Error};

use crate::Env;

/// What the user does with the text that they are given, where `None` is for the
/// editor to not succeed.
type Change = Box<dyn FnMut(&str) -> Option<String> + Send>;

/// Changes text like someone would in their editor, but in memory. Text is left
/// as it is unless [`Env::editing`] says otherwise.
#[derive(Default, Clone)]
pub(crate) struct Editor {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    change: Option<Change>,
    given: Vec<String>,
    opened: usize,
    left: BTreeMap<PathBuf, String>,
}

impl Editor {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The text that it was given each time it was opened since last asked.
    pub(crate) fn given(&self) -> Vec<String> {
        std::mem::take(&mut self.state().given)
    }

    /// The files which have not been discarded, with what is in them.
    pub(crate) fn left(&self) -> BTreeMap<PathBuf, String> {
        self.state().left.clone()
    }
}

impl stuva::Editor for Editor {
    fn edit(&self, _: &stuva::Env, file: &str, text: &str) -> Result<Edited, Error> {
        let mut state = self.state();
        state.given.push(text.to_owned());

        let changed = match &mut state.change {
            Some(change) => change(text),
            None => Some(text.to_owned()),
        };

        let Some(text) = changed else {
            return Ok(Edited::Failed {
                editor: PathBuf::from("false"),
                status: ExitStatus::from_raw(1 << 8),
            });
        };

        state.opened += 1;
        let dir = PathBuf::from(format!("/editor/{}", state.opened));
        state.left.insert(dir.join(file), text.clone());
        Ok(Edited::Saved { text, dir })
    }

    fn discard(&self, dir: &Path) {
        let mut state = self.state();
        state.left.retain(|path, _| !path.starts_with(dir));
    }
}

impl Env {
    /// Have the user change text like this from now on.
    pub(crate) fn editing(&self, change: impl FnMut(&str) -> Option<String> + Send + 'static) {
        self.editor.state().change = Some(Box::new(change));
    }
}
