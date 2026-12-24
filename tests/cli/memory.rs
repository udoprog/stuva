//! The filesystem in memory that everything runs on.

use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use terrarium::{Capabilities, Filesystem, unix};

/// Like [`terrarium::Memory`], along with giving files capabilities, which only
/// [`unix::Memory`] can do.
#[derive(Clone)]
pub(crate) struct Memory {
    memory: unix::Memory,
    fs: Filesystem,
}

impl Memory {
    pub(crate) fn new() -> Self {
        Self::from(if cfg!(target_vendor = "apple") {
            unix::Memory::new_apfs()
        } else {
            unix::Memory::new()
        })
    }

    pub(crate) fn put(&self, path: impl AsRef<Path>, data: &[u8]) -> io::Result<()> {
        self.memory.put(convert(path), data)
    }

    pub(crate) fn set_capabilities(
        &self,
        path: impl AsRef<Path>,
        capabilities: Capabilities,
    ) -> io::Result<()> {
        self.memory.set_capabilities(convert(path), capabilities)
    }

    pub(crate) fn basic(&self, yes: bool) {
        self.memory.basic(yes);
    }

    pub(crate) fn fail(&self, after: usize, times: usize) -> bool {
        self.memory.fail(after, times)
    }

    pub(crate) fn later(&self, after: usize, f: impl FnOnce(&Self) + Send + 'static) {
        self.memory
            .later(after, move |memory| f(&Self::from(memory.clone())));
    }

    pub(crate) fn opened(&self) -> Vec<PathBuf> {
        self.memory
            .opened()
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }
}

impl From<unix::Memory> for Memory {
    fn from(memory: unix::Memory) -> Self {
        Self {
            fs: unix::Filesystem::from(memory.clone()).into(),
            memory,
        }
    }
}

impl From<Memory> for Filesystem {
    fn from(memory: Memory) -> Self {
        memory.fs
    }
}

impl Deref for Memory {
    type Target = Filesystem;

    fn deref(&self) -> &Filesystem {
        &self.fs
    }
}

fn convert(path: impl AsRef<Path>) -> unix::PathBuf {
    path.as_ref().to_owned().into()
}
