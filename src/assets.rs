//! The icons that the user has chosen, which stuva has the only copy of. Those
//! of a project are in a directory of their own, and are there for as long as
//! what they were chosen for.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::dirs::Dirs;
use crate::entry::Entrypoints;
use crate::expose::write;
use crate::fs::{Filesystem, Kind, optional};
use crate::icon::{Icon, Image};

impl Dirs {
    /// Where the icon of something in a project is kept.
    pub fn icon(&self, project: &str, icon: &Icon) -> PathBuf {
        self.assets.join(project).join(icon.to_string())
    }
}

/// Whether an icon is there, and is what was chosen.
pub fn intact(fs: &dyn Filesystem, dirs: &Dirs, project: &str, icon: &Icon) -> bool {
    let path = dirs.icon(project, icon);

    fs.metadata(&path).is_ok_and(|m| m.kind == Kind::File)
        && fs.read(&path).is_ok_and(|data| icon.is(&data))
}

/// Keep an icon. No other one has the same name, so this replaces nothing that
/// is in use.
pub fn store(fs: &dyn Filesystem, dirs: &Dirs, project: &str, image: &Image) -> Result<()> {
    if intact(fs, dirs, project, &image.icon) {
        return Ok(());
    }

    write(fs, &dirs.icon(project, &image.icon), &image.data)
}

/// Remove the icons of a project which are not for any of its entrypoints.
pub fn clean(
    fs: &dyn Filesystem,
    dirs: &Dirs,
    project: &str,
    entrypoints: &Entrypoints,
) -> Result<()> {
    let dir = dirs.assets.join(project);

    let Some(entries) =
        optional(fs.read_dir(&dir)).with_context(|| format!("reading {}", dir.display()))?
    else {
        return Ok(());
    };

    let used = entrypoints.icons().collect::<Vec<_>>();

    for entry in entries {
        // Anything else was not put there by stuva.
        let icon = entry
            .path
            .file_name()
            .and_then(|name| Icon::from_text(name.to_str()?));

        if entry.kind == Kind::File && icon.is_some_and(|icon| !used.contains(&&icon)) {
            fs.remove_file(&entry.path)
                .with_context(|| format!("removing {}", entry.path.display()))?;
        }
    }

    // Only succeeds if there is nothing else in it.
    _ = fs.remove_dir(&dir);
    Ok(())
}
