//! The local cache of downloaded archives.

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use because::Context;
use fanfare::Scope;
use reqwest::header::{
    CONTENT_DISPOSITION, ETAG, HeaderMap, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use reqwest::{Client, StatusCode, Url};
use terrarium::{File, Filesystem, Staged};
use tokio::sync::{Mutex, mpsc};
use xxhash_rust::xxh3::xxh3_64;

use crate::archive::Archive;
use crate::blocking::run_blocking;
use crate::checksums::{self, Algorithm, Checksum, Digests, Hasher};
use crate::db::{ArchiveRow, Db};
use crate::error::{Error, Message, Result, fail};
use crate::fs::optional;
use crate::tell::{self, Progress};
use crate::ui;

/// The extension of files which are being downloaded.
const PARTIAL: &str = "part";

/// How many pieces of a download to hold on to while waiting for them to be
/// written.
const QUEUE: usize = 16;

/// An archive in the cache.
#[derive(Debug, Clone)]
pub struct Cached {
    pub path: PathBuf,
    pub row: ArchiveRow,
}

/// What a file should be, going by its checksum.
#[derive(Debug, Clone)]
pub struct Expected {
    pub checksum: Checksum,
    /// The file that has the checksum, unless it is GitHub that knows it.
    pub listed: Option<String>,
}

impl Expected {
    /// Who it is that says so.
    fn source(&self) -> &str {
        self.listed.as_deref().unwrap_or("GitHub")
    }
}

/// The files that have the checksums which `name` is compared to, if any are in
/// files. Those named after it are shortened, since names can be rather long.
fn listed(expected: &[Expected], name: &str) -> Option<String> {
    let listed = expected.iter().filter_map(|e| e.listed.as_deref());

    let listed = listed
        .map(|file| match file.strip_prefix(name) {
            Some(rest) => format!("its {rest}"),
            None => file.to_owned(),
        })
        .collect::<Vec<_>>();

    (!listed.is_empty()).then(|| listed.join(" and "))
}

fn algorithms(expected: &[Expected]) -> impl Iterator<Item = Algorithm> {
    expected.iter().map(|e| e.checksum.algorithm())
}

/// Fail if something is not what it should be.
fn compare(url: &Url, digests: &Digests, expected: &[Expected]) -> Result<()> {
    let mut expected = expected.iter();

    match expected.find(|e| !digests.matches(&e.checksum)) {
        Some(expected) => fail!(Message::ChecksumDiffers {
            url: url.to_string(),
            by: expected.source().to_owned()
        }),
        None => Ok(()),
    }
}

#[derive(Clone)]
pub struct Cache {
    fs: Arc<Filesystem>,
    client: Client,
    db: Db,
    /// What to remove things from instead, if none of it is to be.
    dry: Option<(Arc<Filesystem>, Db)>,
    dir: PathBuf,
    partial: Arc<AtomicU64>,
    /// Held while something is downloaded, by its URL.
    busy: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

impl Cache {
    pub fn new(fs: Arc<Filesystem>, client: Client, db: Db, dir: PathBuf) -> Self {
        Self {
            fs,
            client,
            db,
            dry: None,
            dir,
            partial: Arc::default(),
            busy: Arc::default(),
        }
    }

    /// Only remove things from `fs` and `db` from here on, which are copies of
    /// what there is. What is downloaded still is added to both.
    pub fn dry_run(&mut self, fs: Arc<Filesystem>, db: Db) {
        self.dry = Some((fs, db));
    }

    /// Where to remove things from.
    fn target(&self) -> (&Arc<Filesystem>, &Db) {
        match &self.dry {
            Some((fs, db)) => (fs, db),
            None => (&self.fs, &self.db),
        }
    }

    /// Get an archive, which is only downloaded if it is not in the cache or
    /// has changed since. `expected` is everything that is
    /// known about what it should be.
    pub async fn fetch(&self, url: &Url, expected: &[Expected], scope: &Scope) -> Result<Cached> {
        // The same thing might be asked for more than once at the same time.
        let busy = self
            .busy
            .lock()
            .await
            .entry(url.as_str().to_owned())
            .or_default()
            .clone();

        let _guard = busy.lock().await;

        let cached = self.lookup(url.as_str()).await?;
        let mut is_damaged = false;
        let mut differs = None;

        if let Some(cached) = &cached {
            let digests = self.digests(cached, expected, scope).await?;

            if digests.sha256 != cached.row.sha256 {
                scope.warning(format_args!(
                    "{} in the cache is damaged, downloading it again",
                    cached.row.name
                ));

                is_damaged = true;
            } else if let Err(e) = compare(url, &digests, expected) {
                differs = Some(e);
            } else if !expected.is_empty() {
                tracing::debug!("{url} is already in the cache");

                if let Some(listed) = listed(expected, &cached.row.name) {
                    scope.note(format_args!("Verified {} with {listed}", cached.row.name));
                }

                return Ok(cached.clone());
            }
        }

        tell::phase(scope, "requesting");

        let mut request = self.client.get(url.clone());

        if let Some(cached) = &cached
            && !is_damaged
        {
            if let Some(etag) = &cached.row.etag {
                request = request.header(IF_NONE_MATCH, etag);
            } else if let Some(modified) = &cached.row.last_modified {
                request = request.header(IF_MODIFIED_SINCE, modified);
            }
        }

        let mut response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                // Not being able to tell if it has changed is no reason not to
                // use what is there.
                if let Some(cached) = cached
                    && !is_damaged
                    && expected.is_empty()
                    && (e.is_connect() || e.is_timeout())
                {
                    scope.warning(format_args!(
                        "could not reach {url}, using the archive in the cache"
                    ));
                    return Ok(cached);
                }

                return Err(e).with_context(|| Message::Downloading {
                    url: url.to_string(),
                });
            }
        };

        if response.status() == StatusCode::NOT_MODIFIED
            && let Some(cached) = cached
        {
            if let Some(e) = differs {
                return Err(e);
            }

            tracing::debug!("{url} has not changed since it was downloaded");
            return Ok(cached);
        }

        if !response.status().is_success() {
            fail!(Message::DownloadStatus {
                url: url.to_string(),
                status: response.status()
            });
        }

        let name = file_name(url, response.url(), response.headers());
        let length = response.content_length();

        let progress = Progress::bytes(scope, format_args!("downloading {name}"), length);

        let (tx, mut rx) = mpsc::channel(QUEUE);
        let mut partial = self.partial(expected);

        let read = async {
            // Dropped along with this, which is what ends the above.
            let tx = tx;

            while let Some(chunk) =
                response
                    .chunk()
                    .await
                    .with_context(|| Message::Downloading {
                        url: url.to_string(),
                    })?
            {
                progress.advance(chunk.len() as u64);

                // Writing failed, which is dealt with below.
                if tx.send(chunk).await.is_err() {
                    break;
                }
            }

            Ok::<_, Error>(())
        };

        let write = run_blocking(move || {
            while let Some(chunk) = rx.blocking_recv() {
                partial.write(&chunk)?;
            }

            Ok(partial)
        });

        // Both have to end even if one fails, so that nothing is being written
        // once this returns.
        let (partial, result) = tokio::join!(write, read);
        let partial = partial?;
        result?;

        let size = partial.size;

        if length.is_some_and(|length| length != size) {
            fail!(Message::DownloadCutOff {
                url: url.to_string()
            });
        }

        let digests = partial.digests();
        compare(url, &digests, expected)?;

        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };

        let verified = listed(expected, &name)
            .map(|listed| format!(", and verified it with {listed}"))
            .unwrap_or_default();

        scope.note(format_args!(
            "Downloaded {name} ({} in {}){verified}",
            ui::bytes(size),
            ui::duration(progress.elapsed())
        ));

        let row = ArchiveRow {
            url: url.as_str().to_owned(),
            file: cache_name(url.as_str(), &name),
            size: row_size(&name, size)?,
            name,
            final_url: response.url().as_str().to_owned(),
            sha256: digests.sha256,
            etag: header(ETAG),
            last_modified: header(LAST_MODIFIED),
        };

        self.store(partial, row, cached).await
    }

    /// Read a small file with checksums in it, which is not kept.
    pub async fn read(&self, url: &Url, limit: u64, scope: &Scope) -> Result<String> {
        let context = || Message::Downloading {
            url: url.to_string(),
        };

        tell::phase(scope, "requesting");

        let mut response = self
            .client
            .get(url.clone())
            .send()
            .await
            .with_context(context)?;

        if !response.status().is_success() {
            fail!(Message::DownloadStatus {
                url: url.to_string(),
                status: response.status()
            });
        }

        let progress = Progress::bytes(scope, "reading", response.content_length());

        let mut data = Vec::new();

        while let Some(chunk) = response.chunk().await.with_context(context)? {
            data.extend_from_slice(&chunk);
            progress.advance(chunk.len() as u64);

            if data.len() as u64 > limit {
                fail!(Message::DownloadTooLarge {
                    url: url.to_string(),
                    max: ui::bytes(limit).to_string()
                });
            }
        }

        Ok(checksums::decode(&data))
    }

    /// The digests of what actually is in the cache, which takes a while for
    /// something large.
    async fn digests(
        &self,
        cached: &Cached,
        expected: &[Expected],
        scope: &Scope,
    ) -> Result<Digests> {
        let counter = Progress::bytes(
            scope,
            format_args!("verifying {}", cached.row.name),
            u64::try_from(cached.row.size).ok(),
        );

        let (fs, path) = (self.fs.clone(), cached.path.clone());
        let mut hasher = Hasher::new(algorithms(expected));

        run_blocking(move || {
            let mut file = fs.open(&path).with_context(|| Message::Reading {
                path: path.to_owned(),
            })?;

            read_chunks(&mut file, &path, |chunk| {
                hasher.update(chunk);
                counter.advance(chunk.len() as u64);
                Ok(())
            })?;

            Ok(hasher.finish())
        })
        .await
    }

    /// Copy a local archive into the cache.
    pub async fn import(&self, path: &Path, _scope: &Scope) -> Result<Cached> {
        if !path.is_absolute() {
            fail!(Message::NotAbsolute {
                path: path.to_owned(),
            });
        }

        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();

        let (fs, from) = (self.fs.clone(), path.to_owned());

        let mut partial = self.partial(&[]);
        let partial = run_blocking(move || {
            let context = || Message::Reading { path: from.clone() };
            if fs.symlink_metadata(&from).with_context(context)?.is_dir() {
                struct Sink<'a>(&'a mut Partial);
                impl Write for Sink<'_> {
                    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                        self.0.write(data).map_err(std::io::Error::other)?;
                        Ok(data.len())
                    }
                    fn flush(&mut self) -> std::io::Result<()> {
                        Ok(())
                    }
                }
                let mut tar = tar::Builder::new(Sink(&mut partial));
                snapshot(&fs, &from, &from, &mut tar).with_context(context)?;
                tar.finish().with_context(context)?;
            } else {
                let mut file = fs.open(&from).with_context(context)?;
                read_chunks(&mut file, &from, |chunk| partial.write(chunk))?;
            }
            Ok(partial)
        })
        .await?;

        // Where it was is not remembered, since that often is only for now.
        let sha256 = partial.digests().sha256;
        let url = crate::source::local_url(&sha256, &name);
        let cached = self.lookup(&url).await?;

        let row = ArchiveRow {
            file: cache_name(&url, &name),
            size: row_size(&name, partial.size)?,
            name,
            final_url: url.clone(),
            url,
            sha256,
            etag: None,
            last_modified: None,
        };

        self.store(partial, row, cached).await
    }

    async fn lookup(&self, url: &str) -> Result<Option<Cached>> {
        let Some(row) = self.db.archive(url.to_owned()).await? else {
            return Ok(None);
        };

        let path = self.dir.join(&row.file);

        // Caches are for users to clear as they please.
        let fs = self.fs.clone();

        run_blocking(move || {
            let there = fs
                .symlink_metadata(&path)
                .is_ok_and(|m| m.is_file() && i64::try_from(m.len()) == Ok(row.size));

            Ok(there.then_some(Cached { path, row }))
        })
        .await
    }

    /// Prepare a new file, which is only created once it is written to.
    fn partial(&self, expected: &[Expected]) -> Partial {
        let n = self.partial.fetch_add(1, Ordering::Relaxed);

        Partial {
            fs: self.fs.clone(),
            path: self
                .dir
                .join(format!("{}-{n}.{PARTIAL}", std::process::id())),
            file: None,
            hasher: Hasher::new(algorithms(expected)),
            size: 0,
        }
    }

    async fn store(
        &self,
        mut partial: Partial,
        row: ArchiveRow,
        replaces: Option<Cached>,
    ) -> Result<Cached> {
        let path = self.dir.join(&row.file);
        let to = path.clone();

        run_blocking(move || partial.persist(&to)).await?;
        self.db.put_archive(row.clone()).await?;

        if let Some((_, db)) = &self.dry {
            db.put_archive(row.clone()).await?;
        }

        if let Some(replaces) = replaces
            && replaces.path != path
        {
            let fs = self.fs.clone();

            run_blocking(move || {
                _ = fs.remove_file(&replaces.path);
                Ok(())
            })
            .await?;
        }

        Ok(Cached { path, row })
    }

    /// Remove archives which there is no longer any reason to keep, along with
    /// anything else that was left behind. Must only be called while holding
    /// the lock on stuva's data, with nothing being downloaded.
    ///
    /// Returns what was removed.
    pub async fn prune(&self, keep: u32, also: &[String]) -> Result<Swept> {
        let (_, db) = self.target();

        let retained = db
            .retained(keep)
            .await?
            .into_iter()
            .chain(also.iter().cloned())
            .collect::<HashSet<_>>();

        let (keep, remove) = db
            .archives()
            .await?
            .into_iter()
            .partition::<Vec<_>, _>(|row| retained.contains(&row.url));

        let keep = keep.into_iter().map(|row| row.file).collect();
        self.remove(keep, remove).await
    }

    /// Remove everything from the cache. The same goes for this as for
    /// [`Cache::prune`].
    pub async fn clear(&self) -> Result<Swept> {
        let remove = self.target().1.archives().await?;
        self.remove(HashSet::new(), remove).await
    }

    async fn remove(&self, keep: HashSet<String>, remove: Vec<ArchiveRow>) -> Result<Swept> {
        let (fs, db) = self.target();
        let (staged, dir) = (Staged::new((**fs).clone()), self.dir.clone());

        let swept = run_blocking(move || {
            let swept = sweep(&staged.clone().into(), &dir, &keep)?;
            staged.apply().context(Message::CleaningCache)?;
            Ok(swept)
        })
        .await?;

        if !remove.is_empty() {
            let urls = remove.into_iter().map(|row| row.url).collect();
            db.delete_archives(urls).await?;
        }

        Ok(swept)
    }
}

/// What was removed from the cache.
#[derive(Debug, Default)]
pub struct Swept {
    pub files: Vec<PathBuf>,
    /// How large they were.
    pub size: u64,
}

impl Swept {
    pub fn describe(&self) -> String {
        let s = if self.files.len() == 1 { "" } else { "s" };

        format!(
            "Removed {} file{s} ({}) from the cache",
            self.files.len(),
            ui::bytes(self.size)
        )
    }
}

/// Do something with everything in a file, a piece at a time.
fn read_chunks(
    file: &mut dyn Read,
    path: &Path,
    mut f: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut buf = vec![0; 1 << 18];

    loop {
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(e).with_context(|| Message::Reading {
                    path: path.to_owned(),
                });
            }
        };

        let Some(chunk) = buf.get(..n).filter(|chunk| !chunk.is_empty()) else {
            return Ok(());
        };

        f(chunk)?;
    }
}

/// Remove every file in the cache except for those in `keep`.
fn sweep(fs: &Filesystem, dir: &Path, keep: &HashSet<String>) -> Result<Swept> {
    let mut swept = Swept::default();

    let entries = optional(crate::fs::read_dir(fs, dir))
        .with_context(|| Message::Reading {
            path: dir.to_owned(),
        })?
        .unwrap_or_default();

    for crate::fs::Entry { path, file_type } in entries {
        let name = path.file_name().and_then(|name| name.to_str());

        // Anything else is nothing that stuva puts there.
        if !file_type.is_file() || name.is_some_and(|name| keep.contains(name)) {
            continue;
        }

        let metadata = fs
            .symlink_metadata(&path)
            .with_context(|| Message::Reading {
                path: path.to_owned(),
            })?;

        fs.remove_file(&path)
            .with_context(|| Message::Removing { path: path.clone() })?;

        swept.size = swept.size.saturating_add(metadata.len());
        swept.files.push(path);
    }

    swept.files.sort();
    Ok(swept)
}

/// A file being written, which is removed unless it is persisted.
struct Partial {
    fs: Arc<Filesystem>,
    path: PathBuf,
    file: Option<File>,
    hasher: Hasher,
    size: u64,
}

impl Partial {
    /// The file, which is created if this is the first time it is needed.
    fn file(&mut self) -> Result<&mut File> {
        let file = match self.file.take() {
            Some(file) => file,
            None => {
                let context = || Message::Creating {
                    path: self.path.clone(),
                };

                if let Some(dir) = self.path.parent() {
                    self.fs.create_dir_all(dir).with_context(context)?;
                }

                // Can be there if a process with the same id was killed.
                optional(self.fs.remove_file(&self.path)).with_context(context)?;
                crate::fs::create(&self.fs, &self.path, false).with_context(context)?
            }
        };

        Ok(self.file.insert(file))
    }

    fn write(&mut self, chunk: &[u8]) -> Result<()> {
        self.file()?
            .write_all(chunk)
            .with_context(|| Message::Writing {
                path: self.path.clone(),
            })?;

        self.hasher.update(chunk);
        self.size += chunk.len() as u64;
        Ok(())
    }

    /// The digests of what has been written so far.
    fn digests(&self) -> Digests {
        self.hasher.clone().finish()
    }

    /// Put the file where it belongs, replacing anything which is there.
    fn persist(&mut self, to: &Path) -> Result<()> {
        self.file()?.flush().with_context(|| Message::Writing {
            path: self.path.clone(),
        })?;

        self.fs
            .rename(&self.path, to)
            .with_context(|| Message::Creating {
                path: to.to_owned(),
            })?;

        self.file = None;
        Ok(())
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            _ = self.fs.remove_file(&self.path);
        }
    }
}

/// The size of an archive the way that the database has it.
fn row_size(name: &str, size: u64) -> Result<i64> {
    i64::try_from(size).with_context(|| Message::TooLargeForCache {
        name: name.to_owned(),
    })
}

/// What to call an archive in the cache. Different archives are often called
/// the same, so what tells them apart is where they are from.
fn cache_name(url: &str, name: &str) -> String {
    let name = crate::identify::clean(name).unwrap_or_else(|| String::from("archive"));
    format!("{:016x}-{name}", xxh3_64(url.as_bytes()))
}

/// Determine what an archive is called, which is not always clear from the URL.
fn file_name(url: &Url, last: &Url, headers: &HeaderMap) -> String {
    let disposition = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(disposition_name);

    let last_segment = |url: &Url| crate::source::segments(url).pop();

    let names = [last_segment(url), disposition, last_segment(last)];

    names
        .iter()
        .flatten()
        .find(|name| Archive::split_name(name).is_some())
        .or(names.iter().flatten().next())
        .cloned()
        .unwrap_or_else(|| url.host_str().unwrap_or("archive").to_owned())
}

/// The file name in a `Content-Disposition` header.
fn disposition_name(value: &str) -> Option<String> {
    let name = value
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("filename"))
        .map(|(_, name)| name.trim().trim_matches('"'))?;

    // Never trust it to be more than a name.
    let name = name.rsplit(['/', '\\']).next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Snapshot without following links outside the source directory.
fn snapshot<W: Write>(
    fs: &Filesystem,
    root: &Path,
    dir: &Path,
    tar: &mut tar::Builder<W>,
) -> std::io::Result<()> {
    use terrarium::unix::PermissionsExt;
    let mut entries = crate::fs::read_dir(fs, dir)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    for entry in entries {
        let path = &entry.path;
        let relative = path.strip_prefix(root).map_err(std::io::Error::other)?;
        let metadata = fs.symlink_metadata(path)?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(metadata.permissions().mode());
        header.set_size(0);
        if entry.file_type.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            tar.append_data(&mut header, relative, std::io::empty())?;
            snapshot(fs, root, path, tar)?;
        } else if entry.file_type.is_file() {
            header.set_size(metadata.len());
            tar.append_data(&mut header, relative, fs.open(path)?)?;
        } else if entry.file_type.is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            tar.append_link(&mut header, relative, fs.read_link(path)?)?;
        } else {
            return Err(std::io::Error::other("unsupported file in directory"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use reqwest::Url;
    use reqwest::header::{CONTENT_DISPOSITION, HeaderMap};
    use terrarium::unix::PermissionsExt;
    use terrarium::{Memory, Permissions};

    use super::{cache_name, disposition_name, file_name, snapshot};

    /// What type something is has a place of its own, and what a directory is
    /// cached by must stay the same.
    #[test]
    fn snapshots_only_have_permission_bits() {
        let fs = Memory::new();
        fs.create_dir_all("/dir/sub").unwrap();
        fs.put("/dir/sub/program", b"binary").unwrap();
        fs.put("/dir/text", b"text").unwrap();
        fs.symlink("text", "/dir/z").unwrap();
        fs.set_permissions("/dir/sub", Permissions::from_mode(0o750))
            .unwrap();
        fs.set_permissions("/dir/sub/program", Permissions::from_mode(0o755))
            .unwrap();

        let dir = Path::new("/dir");
        let mut tar = tar::Builder::new(Vec::new());
        snapshot(&fs.into(), dir, dir, &mut tar).unwrap();
        let data = tar.into_inner().unwrap();

        let found = tar::Archive::new(data.as_slice())
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let path = entry.path().unwrap().to_str().unwrap().to_owned();
                (path, entry.header().mode().unwrap())
            })
            .collect::<Vec<_>>();

        let expected = [
            ("sub", 0o750),
            ("sub/program", 0o755),
            ("text", 0o644),
            ("z", 0o777),
        ];
        assert_eq!(found, expected.map(|(path, mode)| (path.to_owned(), mode)));
    }

    #[test]
    fn names() {
        let url = |s: &str| Url::parse(s).unwrap();
        let none = HeaderMap::new();

        let a = url("https://example.com/a-1%2B2.tar.gz?x=y");
        assert_eq!(file_name(&a, &a, &none), "a-1+2.tar.gz");

        let latest = url("https://example.com/download/latest");
        assert_eq!(file_name(&latest, &a, &none), "a-1+2.tar.gz");
        assert_eq!(file_name(&latest, &latest, &none), "latest");

        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_DISPOSITION,
            "attachment; filename=\"b-1.zip\"".parse().unwrap(),
        );
        assert_eq!(file_name(&latest, &latest, &headers), "b-1.zip");

        let host = url("https://example.com");
        assert_eq!(file_name(&host, &host, &none), "example.com");
    }

    #[test]
    fn dispositions() {
        assert_eq!(
            disposition_name("attachment; filename=../../a.zip").as_deref(),
            Some("a.zip")
        );
        assert_eq!(disposition_name("inline"), None);
    }

    #[test]
    fn cache_names_differ_by_url() {
        let a = cache_name("https://a/x.zip", "x.zip");
        let b = cache_name("https://b/x.zip", "x.zip");
        assert_ne!(a, b);
        assert!(a.ends_with("-x.zip"), "{a}");
        assert!(!cache_name("a", "../x").contains('/'));
    }
}
