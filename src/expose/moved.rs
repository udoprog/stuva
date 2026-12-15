//! Finding what was generated for other directories than those that are in use,
//! which is what there is after everything has been moved.
//!
//! This only tells what is to be done about it, and changes nothing.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use terrarium::Filesystem;

use super::links::Links;
use super::{Content, Occupant, Ready, key_value, occupant, quote_exec, unescape};
use crate::db::Placed;
use crate::dirs::Dirs;
use crate::edit::FileEdit;
use crate::strategy::{Area, LinkKind};
use crate::unpack::checksum;

/// What to do about what an install exposes that is for other directories.
#[derive(Default)]
pub struct Correction {
    /// What to put in place.
    pub ready: Vec<Ready>,
    /// The same, along with what is there until then.
    pub files: Vec<FileEdit>,
    /// Everything that is exposed after that, if it is not what is recorded.
    pub placed: Option<Vec<Placed>>,
    /// Those that there is nothing to replace with.
    pub stale: Vec<String>,
}

/// What an install exposes.
pub struct Exposed {
    pub fs: Arc<dyn Filesystem>,
    pub dirs: Dirs,
    /// The package.
    pub name: String,
    /// Where what is exposed leads to.
    pub install: PathBuf,
    pub placed: Vec<Placed>,
}

impl Exposed {
    /// Whether any desktop entry might have to be generated again, which takes
    /// more than it does for the others.
    pub fn has_wrong_entries(&self) -> bool {
        for placed in &self.placed {
            if is_entry(placed)
                && let Some(content) = self.read(placed)
                && (!is_unchanged(placed, &content) || self.is_elsewhere(placed, &content, None))
            {
                return true;
            }
        }

        false
    }

    /// Determine what to replace with what is in `ready`, which is everything
    /// that could be generated. What is not as stuva made it is left as it is.
    pub fn correct(&self, ready: &[Ready]) -> Correction {
        let mut out = Correction::default();
        let mut after = self.placed.clone();
        let mut entries = false;

        for placed in &mut after {
            let Some(content) = self.read(placed) else {
                continue;
            };

            let path = Path::new(&placed.path);

            let new = ready
                .iter()
                .find(|ready| ready.path == path && ready.link == placed.link);

            // Nothing was recorded if this was interrupted the last time.
            if let Some(new) = new
                && new.content == content
            {
                placed.checksum = new.checksum();
                continue;
            }

            if !is_unchanged(placed, &content) || !self.is_elsewhere(placed, &content, new) {
                continue;
            }

            match new {
                Some(new) => {
                    entries |= is_entry(placed);
                    placed.checksum = new.checksum();
                    out.put(new, Some(content));
                }
                None => out.stale.push(placed.path.clone()),
            }
        }

        // Which icon there is can be another one by now.
        for new in ready.iter().filter(|_| entries) {
            if (new.link.dest.starts_with("stuva/icons") || new.link.is_themed())
                && !after
                    .iter()
                    .any(|placed| Path::new(&placed.path) == new.path)
                && matches!(
                    occupant(&*self.fs, &self.dirs, &self.name, &new.path),
                    Ok(Occupant::Nothing)
                )
                && let Some(path) = new.path.to_str()
            {
                after.push(Placed {
                    link: new.link.clone(),
                    path: path.to_owned(),
                    checksum: new.checksum(),
                });
                out.put(new, None);
            }
        }

        out.files.sort_by(|a, b| a.path.cmp(&b.path));
        out.placed = (after != self.placed).then_some(after);
        out
    }

    /// What can't be read is told about once it is compared.
    fn read(&self, placed: &Placed) -> Option<Content> {
        Content::read(&*self.fs, Path::new(&placed.path)).unwrap_or_default()
    }

    /// Whether something which stuva has made is for other directories. `new` is
    /// what it would be now, which only scripts are compared to.
    fn is_elsewhere(&self, placed: &Placed, content: &Content, new: Option<&Ready>) -> bool {
        let links = Links::new(&*self.fs, &self.dirs);
        let path = Path::new(&placed.path);

        let data = match content {
            Content::Symlink(target) => {
                let target = links.leads_to(path, target);
                let expected = placed.link.source.to_path(&self.install);

                return target != expected
                    && expected
                        .strip_prefix(&self.dirs.data)
                        .is_ok_and(|rest| target.ends_with(rest));
            }
            Content::File { data, .. } => String::from_utf8_lossy(data),
        };

        match placed.link.kind {
            LinkKind::Wrapper | LinkKind::WineWrapper | LinkKind::Wine => new
                .and_then(|new| new.finds.as_ref())
                .is_some_and(|finds| !finds.is_same(&links, path, &data)),
            LinkKind::Desktop | LinkKind::Launcher => self.is_entry_elsewhere(&data),
            // There is nothing in these that tells where anything is.
            LinkKind::Symlink | LinkKind::Icon => false,
        }
    }

    /// Whether a desktop entry names something in other directories. What is in
    /// the packages can have been changed since, which is not a reason to
    /// generate it again.
    fn is_entry_elsewhere(&self, text: &str) -> bool {
        let programs = self
            .placed
            .iter()
            .filter(|placed| placed.link.area == Area::Bin)
            .map(|placed| placed.path.as_str())
            .collect::<Vec<_>>();

        text.lines().filter_map(key_value).any(|(key, value)| {
            let runs = |quote: &dyn Fn(&str) -> String| {
                programs.iter().any(|path| value.starts_with(&quote(path)))
            };

            match key {
                "Exec" => !runs(&quote_exec),
                "TryExec" => !runs(&str::to_owned),
                "Icon" | "Path" => {
                    let path = PathBuf::from(unescape(value));
                    is_own(&path) && !path.starts_with(&self.dirs.own)
                }
                _ => false,
            }
        })
    }
}

impl Correction {
    fn put(&mut self, new: &Ready, before: Option<Content>) {
        self.files.push(FileEdit {
            path: new.path.clone(),
            kind: new.link.kind,
            before,
            after: Some(new.content.clone()),
        });
        self.ready.push(new.clone());
    }
}

fn is_entry(placed: &Placed) -> bool {
    matches!(placed.link.kind, LinkKind::Desktop | LinkKind::Launcher)
}

/// Whether something has not been changed since stuva made it, as far as can be
/// told without knowing where a link is to lead.
fn is_unchanged(placed: &Placed, content: &Content) -> bool {
    match content {
        Content::Symlink(..) => placed.checksum.is_none(),
        Content::File { data, .. } => placed.checksum == Some(checksum(data)),
    }
}

/// Whether a path is to something that stuva keeps, in any data directory.
fn is_own(path: &Path) -> bool {
    let names = path.components().map(Component::as_os_str);

    path.is_absolute()
        && names.clone().zip(names.skip(1)).any(|(own, what)| {
            own == "stuva" && (what == "packages" || what == "icons" || what == "assets")
        })
}
