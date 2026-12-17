//! The icons that the user has chosen, which stuva has the only copy of.
//!
//! One that was chosen for something in a package belongs to that, and is there
//! for as long as the package is. Others can be used by every package. What is in
//! them is in files which are named after that, so nothing is ever replaced.

use std::fmt;
use std::path::PathBuf;

use because::Context;
use terrarium::{Filesystem, Kind as FileKind};

use crate::db::AssetId;
use crate::dirs::Dirs;
use crate::error::{Message, Result};
use crate::expose::write;
use crate::fs::optional;
use crate::icon::{Icon, Image};
use crate::identify;

/// What the URI of every asset starts with, which is how those in
/// [`crate::uri`] are written as well.
const PREFIX: &str = "stuva://asset/";

/// The directory of those which do not belong to a package, which no package can
/// be called.
const GLOBAL: &str = "@global";

/// What an asset is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Icon,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Icon => "icon",
        }
    }

    pub fn from_text(text: &str) -> Option<Self> {
        (text == Self::Icon.as_str()).then_some(Self::Icon)
    }
}

/// What an asset goes by, which is written as
/// `stuva://asset/[<package>/]<kind>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// `None` if it does not belong to one.
    pub package: Option<String>,
    pub kind: Kind,
    pub name: String,
}

impl Address {
    /// What has to be there, for telling about what is not.
    pub const EXPECTED: &str =
        "stuva://asset/<package>/icon/<name>, or stuva://asset/icon/<name> for one that is global";

    /// Whether a text is meant to be one, which still might not be valid.
    pub fn is_uri(text: &str) -> bool {
        text.starts_with(PREFIX)
    }

    /// How many parts there are tells if there is a package, so that can be
    /// called the same as a kind.
    pub fn parse(text: &str) -> Option<Self> {
        let parts = text.strip_prefix(PREFIX)?.split('/').collect::<Vec<_>>();

        let (package, kind, name) = match parts.as_slice() {
            [kind, name] => (None, kind, name),
            [package, kind, name] => (Some(clean_name(package)?), kind, name),
            _ => return None,
        };

        Some(Self {
            package,
            kind: Kind::from_text(kind)?,
            name: clean_name(name)?,
        })
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PREFIX)?;

        if let Some(package) = &self.package {
            write!(f, "{package}/")?;
        }

        write!(f, "{}/{}", self.kind.as_str(), self.name)
    }
}

/// A name as it is stored, if it is one that an asset can have. Like those of
/// packages, they are not told apart by case.
pub fn clean_name(text: &str) -> Option<String> {
    identify::clean_name(text).filter(|clean| clean.eq_ignore_ascii_case(text))
}

/// Something that the user has chosen or added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: AssetId,
    pub address: Address,
    /// What is in it, which is what its file is called.
    pub file: Icon,
}

impl fmt::Display for Asset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.address.fmt(f)
    }
}

impl Asset {
    /// Whether it belongs to a package, or else is global.
    pub fn is_in(&self, package: Option<&str>) -> bool {
        self.address.package.as_deref() == package
    }
}

/// An asset to use for something.
#[derive(Debug, Clone)]
pub struct Picked {
    pub asset: Asset,
    /// What is in it, if that came from somewhere else.
    pub image: Option<Image>,
    /// Whether it still has to be added.
    pub is_new: bool,
}

impl Picked {
    /// What to add to the assets of the package because of it.
    pub fn added(&self) -> Option<Asset> {
        self.is_new.then(|| self.asset.clone())
    }
}

impl Dirs {
    /// Where the files of the assets of a package are, or of those which are
    /// global.
    fn assets_of(&self, package: Option<&str>) -> PathBuf {
        self.assets.join(package.unwrap_or(GLOBAL))
    }

    /// Where what is in an asset is kept.
    pub fn asset(&self, asset: &Asset) -> PathBuf {
        let dir = self.assets_of(asset.address.package.as_deref());
        dir.join(asset.file.to_string())
    }
}

/// Read what is in an asset. `None` if that is gone, or is not what was chosen.
pub fn read(fs: &dyn Filesystem, dirs: &Dirs, asset: &Asset) -> Option<Vec<u8>> {
    let path = dirs.asset(asset);
    let is_file = fs
        .symlink_metadata(&path)
        .is_ok_and(|m| m.kind() == FileKind::File);
    let data = is_file.then(|| fs.read(&path).ok()).flatten()?;
    asset.file.is(&data).then_some(data)
}

/// Whether what is in an asset is there, and is what was chosen.
pub fn intact(fs: &dyn Filesystem, dirs: &Dirs, asset: &Asset) -> bool {
    read(fs, dirs, asset).is_some()
}

/// Keep what is in an asset. Nothing else has a file by the same name, so this
/// replaces nothing that is in use.
pub fn store(fs: &dyn Filesystem, dirs: &Dirs, asset: &Asset, image: &Image) -> Result<()> {
    if intact(fs, dirs, asset) {
        return Ok(());
    }

    write(fs, &dirs.asset(asset), &image.data)
}

/// Remove the files of a package, or of what is global, which are not for any of
/// the `assets`. Returns where they were.
pub fn clean(
    fs: &dyn Filesystem,
    dirs: &Dirs,
    package: Option<&str>,
    assets: &[Asset],
) -> Result<Vec<PathBuf>> {
    let dir = dirs.assets_of(package);
    let mut removed = Vec::new();

    let Some(entries) = optional(crate::fs::read_dir(fs, &dir))
        .with_context(|| Message::Reading { path: dir.clone() })?
    else {
        return Ok(removed);
    };

    let is_used = |icon: &Icon| {
        let mut assets = assets.iter().filter(|asset| asset.is_in(package));
        assets.any(|asset| asset.file == *icon)
    };

    for entry in entries {
        // Anything else was not put there by stuva.
        let icon = entry
            .path
            .file_name()
            .and_then(|name| Icon::from_text(name.to_str()?));

        if entry.kind == FileKind::File && icon.is_some_and(|icon| !is_used(&icon)) {
            fs.remove_file(&entry.path)
                .with_context(|| Message::Removing {
                    path: entry.path.clone(),
                })?;
            removed.push(entry.path);
        }
    }

    removed.sort();

    // Only succeeds if there is nothing else in it.
    _ = fs.remove_dir(&dir);
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::{Address, Kind};

    #[test]
    fn addresses() {
        for (text, package, name) in [
            ("stuva://asset/icon/logo", None, "logo"),
            ("stuva://asset/vodka/icon/logo-2", Some("vodka"), "logo-2"),
            // Which is told from how many parts there are.
            ("stuva://asset/icon/icon/icon", Some("icon"), "icon"),
            ("stuva://asset/icon/icon", None, "icon"),
        ] {
            let address = Address::parse(text).unwrap();
            assert_eq!(address.package.as_deref(), package, "{text}");
            assert_eq!((address.kind, &*address.name), (Kind::Icon, name));
            assert_eq!(address.to_string(), text);
        }

        let address = Address::parse("stuva://asset/Vodka/icon/Logo").unwrap();
        assert_eq!(address.to_string(), "stuva://asset/vodka/icon/logo");

        for text in [
            "",
            "logo",
            "icon/logo",
            "stuva://asset/",
            "stuva://asset/logo",
            "stuva://asset/icon/",
            "stuva://asset//icon/logo",
            "stuva://asset/sound/logo",
            "stuva://asset/vodka/logo.png",
            "stuva://asset/vodka/icon/..",
            "stuva://asset/vodka/icon/a b",
            "stuva://asset/vodka/icon/logo/x",
            "stuva://bin/icon/logo",
        ] {
            assert_eq!(Address::parse(text), None, "{text}");
        }
    }
}
