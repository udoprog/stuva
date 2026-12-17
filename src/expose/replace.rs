//! Putting something in place in one go.

use std::io;
use std::path::Path;

use because::Context;
use terrarium::Filesystem;

use crate::error::{Message, Result};
use crate::fs::optional;

/// Write a file, replacing whatever is there in one go.
pub fn write(fs: &dyn Filesystem, path: &Path, data: &[u8]) -> Result<()> {
    replace(fs, path, None, |temporary| {
        crate::fs::write_new(fs, temporary, data, false)
    })
}

/// Create something by another name in `dir`, which is the directory that it is
/// in by default, and then give it its own.
pub fn replace(
    fs: &dyn Filesystem,
    path: &Path,
    dir: Option<&Path>,
    create: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    let creating = |path: &Path| Message::Creating {
        path: path.to_owned(),
    };

    let parent = path.parent().with_context(|| Message::NoParent {
        path: path.to_owned(),
    })?;

    fs.create_dir_all(parent)
        .with_context(|| creating(parent))?;

    let temporary = dir
        .unwrap_or(parent)
        .join(format!(".stuva-{}", std::process::id()));

    optional(fs.remove_file(&temporary)).with_context(|| creating(path))?;

    let result = create(&temporary).and_then(|()| fs.rename(&temporary, path));

    if result.is_err() {
        _ = fs.remove_file(&temporary);
    }

    result.with_context(|| creating(path))
}
