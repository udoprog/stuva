//! What paths are stored as, which are the URIs of `src/uri.rs`. The rest of
//! stuva only sees absolute paths and `file://` URLs.
//!
//! The same path can have been stored as something else before the directories
//! were changed, so looking one up has to go through all of its forms.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use because::Context;
use reqwest::Url;

use super::{ArchiveRow, Changes, Placed};
use crate::current::Seen;
use crate::dirs::Dirs;
use crate::entry::Choices;
use crate::error::{Message, Result, fail};
use crate::strategy::Area;
use crate::uri::Uri;
use crate::wine::Runner;

/// Converts paths to what is stored for them and back. Without any directories
/// every path is stored as it is.
#[derive(Debug, Default, Clone)]
pub struct Paths(Option<Arc<Dirs>>);

impl Paths {
    pub fn new(dirs: &Dirs) -> Self {
        Self(Some(Arc::new(dirs.clone())))
    }

    pub fn store(&self, path: &str) -> Result<String> {
        match &self.0 {
            Some(dirs) => Ok(dirs.uri(Path::new(path))?.to_string()),
            None => Ok(path.to_owned()),
        }
    }

    pub fn load(&self, text: String) -> Result<String> {
        let uri = Uri::new(text);

        if uri.is_absolute() {
            return Ok(uri.to_string());
        }

        let Some(dirs) = &self.0 else {
            fail!(Message::NoDirectories { uri });
        };

        let path = dirs.resolve(&uri)?;

        path.to_str()
            .map(str::to_owned)
            .with_context(|| Message::NotUnicode { path: path.clone() })
    }

    /// Everything that a path can be stored as.
    pub fn forms(&self, path: &str) -> Vec<String> {
        let uris = self.0.iter().flat_map(|dirs| dirs.uris_of(Path::new(path)));
        let mut forms = uris.map(|uri| uri.to_string()).collect::<Vec<_>>();
        forms.push(path.to_owned());
        forms
    }

    /// What is exposed goes by the area that it is in, even if that is in some
    /// other directory as well.
    fn store_exposed(&self, area: Area, path: &str) -> String {
        self.0
            .as_ref()
            .and_then(|dirs| dirs.uri_in_area(area, Path::new(path)))
            .map_or_else(|| path.to_owned(), |uri| uri.to_string())
    }

    /// Anything other than the URL of a file is stored as it is, as is that of
    /// one which is not in any of the directories.
    pub fn store_url(&self, url: &str) -> String {
        self.0
            .as_ref()
            .zip(file_path(url))
            .and_then(|(dirs, path)| dirs.uri(&path).ok())
            .filter(|uri| !uri.is_absolute())
            .map(|uri| uri.to_string())
            .filter(|uri| self.url_of(uri).as_deref() == Some(url))
            .unwrap_or_else(|| url.to_owned())
    }

    /// One that can't be resolved is left as it is, since this only tells where
    /// something came from.
    pub fn load_url(&self, text: String) -> String {
        self.url_of(&text).unwrap_or(text)
    }

    /// Everything that a URL can be stored as.
    pub fn url_forms(&self, url: &str) -> Vec<String> {
        let path = file_path(url);

        let mut forms = self
            .0
            .iter()
            .zip(&path)
            .flat_map(|(dirs, path)| dirs.uris_of(path))
            .map(|uri| uri.to_string())
            .filter(|uri| self.url_of(uri).as_deref() == Some(url))
            .collect::<Vec<_>>();

        forms.push(url.to_owned());
        forms
    }

    /// The URL of the file that a URI stands for.
    fn url_of(&self, uri: &str) -> Option<String> {
        if !Uri::is_uri(uri) {
            return None;
        }

        let path = self.0.as_ref()?.resolve(&Uri::new(uri)).ok()?;
        Some(Url::from_file_path(path).ok()?.into())
    }

    pub fn store_archive(&self, mut row: ArchiveRow) -> ArchiveRow {
        row.url = self.store_url(&row.url);
        row.final_url = self.store_url(&row.final_url);
        row
    }

    pub fn load_archive(&self, mut row: ArchiveRow) -> ArchiveRow {
        row.url = self.load_url(row.url);
        row.final_url = self.load_url(row.final_url);
        row
    }

    pub fn store_placed(&self, mut placed: Vec<Placed>) -> Vec<Placed> {
        for placed in &mut placed {
            placed.path = self.store_exposed(placed.link.area, &placed.path);
        }

        placed
    }

    /// Links that are in an install, where those that are relative are left as
    /// they are. Not recognizing one makes it something that was changed, so
    /// this never fails.
    pub fn store_seen(&self, seen: &mut Seen) {
        for target in seen.targets().filter(|target| target.starts_with('/')) {
            if let Ok(uri) = self.store(target) {
                *target = uri;
            }
        }
    }

    pub fn load_seen(&self, seen: &mut Seen) {
        for target in seen.targets().filter(|target| Uri::is_uri(target)) {
            if let Ok(path) = self.load(target.clone()) {
                *target = path;
            }
        }
    }

    pub fn store_changes(&self, mut changes: Changes) -> Result<Changes> {
        let added = changes.add.iter_mut().map(|entry| &mut entry.choices);
        let modified = changes.modify.iter_mut().map(|entry| &mut entry.choices);

        for choices in added.chain(modified) {
            convert(choices, |path| self.store(&path))?;
        }

        Ok(changes)
    }

    pub fn load_choices(&self, choices: &mut Choices) -> Result<()> {
        convert(choices, |path| self.load(path))
    }
}

/// Convert every path in what was chosen.
fn convert(choices: &mut Choices, f: impl Fn(String) -> Result<String>) -> Result<()> {
    if let Some(Runner::Path(path)) = &mut choices.wine {
        *path = f(std::mem::take(path))?;
    }

    if let Some(path) = &mut choices.prefix {
        *path = f(std::mem::take(path))?;
    }

    Ok(())
}

fn file_path(url: &str) -> Option<PathBuf> {
    if !url.starts_with("file://") {
        return None;
    }

    Url::parse(url).ok()?.to_file_path().ok()
}

/// What a path that something was installed from is called, whether it is a
/// `file://` URL or was stored as a URI, which is not encoded.
pub(super) fn local_name(url: &str) -> Option<String> {
    let name = if url.starts_with("file:") {
        let url = Url::parse(url).ok()?;
        crate::source::segments(&url).pop()?
    } else if Uri::is_uri(url) {
        url.rsplit('/').next()?.to_owned()
    } else {
        return None;
    };

    (!name.is_empty()).then_some(name)
}
