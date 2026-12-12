//! The database, which knows what is installed and what is in the cache.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use relative_path::RelativePathBuf;
use sqll::{
    Error, JournalMode, Migrations, OpenOptions, Pool, PoolBuilder, Row, Statements, TypedStatement,
};

use crate::blocking::run_blocking;
use crate::identify;
use crate::platform::Platform;
use crate::recipe::Choice;
use crate::strategy::{Area, Link, LinkKind};

const MIGRATIONS: &[(&str, &str)] = &[
    ("0001_init", include_str!("db/0001_init.sql")),
    ("0002_activated", include_str!("db/0002_activated.sql")),
    ("0003_policies", include_str!("db/0003_policies.sql")),
];

/// How many reads can happen at the same time.
const READERS: usize = 4;

/// The digest of an archive.
pub type Sha256 = [u8; 32];
/// The checksum of an installed file.
pub type Checksum = [u8; 16];

/// A version of a project which is unpacked.
#[derive(Debug, Clone, Row)]
pub struct Package {
    pub id: i64,
    pub name: String,
    pub version: String,
    pub active: bool,
    /// Higher for versions which were made the active one later.
    pub activated: i64,
    pub url: String,
    pub sha256: Sha256,
    pub repo: Option<String>,
    pub tag: Option<String>,
    pub asset: Option<String>,
}

/// What has been decided about how to install a project.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The platform to install it for, unless it is the one stuva runs on.
    pub platform: Option<Platform>,
    /// Whether to add graphical programs to the menu of applications.
    pub desktop: Option<bool>,
    /// The recipe to use.
    pub recipe: Option<Choice>,
}

#[derive(Debug, Clone, Row)]
struct PolicyRow {
    platform: Option<String>,
    desktop: Option<bool>,
    recipe: Option<String>,
}

/// Something unpacked from an archive.
#[derive(Debug, Clone, PartialEq, Eq, Row)]
pub struct FileRow {
    pub path: String,
    pub size: i64,
    pub executable: bool,
    /// Set for files.
    pub checksum: Option<Checksum>,
    /// Set for symbolic links.
    pub target: Option<String>,
}

#[derive(Debug, Clone, Row)]
struct LinkRow {
    area: String,
    dest: String,
    source: String,
    kind: String,
    path: Option<String>,
    checksum: Option<Checksum>,
}

/// Something which a package exposes, and where it is if it is active.
#[derive(Debug, Clone)]
pub struct Placed {
    pub link: Link,
    pub path: Option<String>,
    pub checksum: Option<Checksum>,
}

/// Something that is exposed, where it is, and its checksum if it is a file
/// that was generated.
pub type PlacedAt = (Link, String, Option<Checksum>);

/// An archive in the cache.
#[derive(Debug, Clone, PartialEq, Eq, Row)]
pub struct ArchiveRow {
    pub url: String,
    pub file: String,
    pub name: String,
    pub final_url: String,
    pub size: i64,
    pub sha256: Sha256,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// A package to add to the database.
pub struct NewPackage {
    pub name: String,
    pub version: String,
    pub strategy: &'static str,
    pub url: String,
    pub sha256: Sha256,
    pub repo: Option<String>,
    pub tag: Option<String>,
    pub asset: Option<String>,
    pub policy: Policy,
    /// What the user has been told by the recipe.
    pub advice: String,
    pub files: Vec<FileRow>,
    pub links: Vec<Link>,
}

#[derive(Statements)]
#[sql(read_only)]
struct Read {
    #[sql = "SELECT id, name, version, active, activated, url, sha256, repo, tag, asset FROM packages ORDER BY name, id"]
    packages: TypedStatement<(), Package>,
    #[sql = "SELECT path, size, executable, checksum, target FROM files WHERE package_id = ? ORDER BY path"]
    files: TypedStatement<(i64,), FileRow>,
    #[sql = "SELECT area, dest, source, kind, path, checksum FROM links WHERE package_id = ? ORDER BY area, dest"]
    links: TypedStatement<(i64,), LinkRow>,
    #[sql = "SELECT platform, desktop, recipe FROM policies WHERE name = ?"]
    policy: TypedStatement<(String,), PolicyRow>,
    #[sql = "SELECT advice FROM policies WHERE name = ?"]
    advice: TypedStatement<(String,), (String,)>,
    #[sql = "SELECT p.name, p.version FROM links AS l JOIN packages AS p ON p.id = l.package_id WHERE l.path = ?"]
    owner: TypedStatement<(String,), (String, String)>,
    #[sql = "SELECT url, file, name, final_url, size, sha256, etag, last_modified FROM archives WHERE url = ?"]
    archive: TypedStatement<(String,), ArchiveRow>,
    #[sql = "SELECT url, file, name, final_url, size, sha256, etag, last_modified FROM archives ORDER BY url"]
    archives: TypedStatement<(), ArchiveRow>,
    #[sql = "SELECT url FROM packages UNION SELECT url FROM (SELECT url FROM installations ORDER BY id DESC LIMIT ?)"]
    retained: TypedStatement<(i64,), (String,)>,
}

#[derive(Statements)]
#[allow(clippy::type_complexity)]
struct Write {
    #[sql = "INSERT INTO packages (name, version, strategy, url, sha256, repo, tag, asset, installed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, unixepoch()) RETURNING id"]
    insert_package: TypedStatement<
        (
            String,
            String,
            String,
            String,
            Sha256,
            Option<String>,
            Option<String>,
            Option<String>,
        ),
        (i64,),
    >,
    #[sql = "DELETE FROM packages WHERE name = ? AND version = ?"]
    delete_package: TypedStatement<(String, String), ()>,
    #[sql = "INSERT OR REPLACE INTO policies (name, platform, desktop, recipe, advice) VALUES (?, ?, ?, ?, ?)"]
    put_policy: TypedStatement<(String, Option<String>, Option<bool>, Option<String>, String), ()>,
    #[sql = "DELETE FROM policies WHERE name NOT IN (SELECT name FROM packages)"]
    delete_policies: TypedStatement<(), ()>,
    #[sql = "INSERT INTO files (package_id, path, size, executable, checksum, target) VALUES (?, ?, ?, ?, ?, ?)"]
    insert_file: TypedStatement<(i64, String, i64, bool, Option<Checksum>, Option<String>), ()>,
    #[sql = "INSERT INTO links (package_id, area, dest, source, kind) VALUES (?, ?, ?, ?, ?)"]
    insert_link: TypedStatement<(i64, String, String, String, String), ()>,
    #[sql = "INSERT INTO installations (name, version, url, installed_at) VALUES (?, ?, ?, unixepoch())"]
    insert_installation: TypedStatement<(String, String, String), ()>,
    #[sql = "UPDATE links SET path = NULL, checksum = NULL WHERE package_id IN (SELECT id FROM packages WHERE name = ?)"]
    unplace: TypedStatement<(String,), ()>,
    #[sql = "UPDATE packages SET active = 0 WHERE name = ?"]
    deactivate: TypedStatement<(String,), ()>,
    #[sql = "UPDATE packages SET active = 1, activated = (SELECT MAX(activated) + 1 FROM packages) WHERE id = ?"]
    set_active: TypedStatement<(i64,), ()>,
    #[sql = "UPDATE links SET path = ?, checksum = ? WHERE package_id = ? AND area = ? AND dest = ?"]
    place: TypedStatement<(String, Option<Checksum>, i64, String, String), ()>,
    #[sql = "INSERT OR REPLACE INTO archives (url, file, name, final_url, size, sha256, etag, last_modified) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"]
    put_archive: TypedStatement<
        (
            String,
            String,
            String,
            String,
            i64,
            Sha256,
            Option<String>,
            Option<String>,
        ),
        (),
    >,
    #[sql = "DELETE FROM archives WHERE url = ?"]
    delete_archive: TypedStatement<(String,), ()>,
}

impl Write {
    fn activate(&mut self, name: &str, id: i64, placed: &[PlacedAt]) -> Result<(), Error> {
        self.unplace.execute((name,))?;
        self.deactivate.execute((name,))?;
        self.set_active.execute((id,))?;

        for (link, path, checksum) in placed {
            self.place
                .execute((path, checksum, id, link.area.as_str(), link.dest.as_str()))?;
        }

        Ok(())
    }
}

/// A handle to the database.
#[derive(Clone)]
pub struct Db {
    pool: Arc<Pool<Read, Write>>,
}

impl Db {
    /// Open the database in a directory which exists, creating or migrating it
    /// as necessary.
    pub(crate) async fn open(path: &Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.journal_mode(JournalMode::Wal);
        Self::open_with(options, path.to_owned()).await
    }

    /// Construct a database in memory, for use in tests. It is there for as
    /// long as any clone of this is.
    pub async fn memory() -> Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);

        // Every connection to what is called `:memory:` has a database of its
        // own, while this is shared between those which use the same name.
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = format!("file:/stuva-{n}?vfs=memdb");

        let mut options = OpenOptions::new();
        options.uri();
        Self::open_with(options, PathBuf::from(path)).await
    }

    async fn open_with(mut options: OpenOptions, path: PathBuf) -> Result<Self> {
        options
            .create()
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));

        let pool = run_blocking(move || {
            PoolBuilder::new(options, READERS)
                .with_write_setup(|c| {
                    Migrations::new()
                        .run(c, MIGRATIONS.iter().copied())
                        .map(|_| ())
                })
                .open::<Read, Write>(&path)
                .with_context(|| format!("opening the database {}", path.display()))
        })
        .await?;

        Ok(Self {
            pool: Arc::new(pool),
        })
    }

    async fn read<T>(
        &self,
        f: impl FnOnce(&mut Read) -> Result<T, Error> + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
    {
        self.pool
            .read(move |read| f(read))
            .await?
            .context("reading from the database")
    }

    async fn write<T>(
        &self,
        f: impl FnOnce(&mut Write) -> Result<T, Error> + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
    {
        self.pool
            .write(move |write| write.transaction(|write, _| f(write)))
            .await?
            .context("writing to the database")
    }

    /// Everything which is installed, ordered by name and then by when they
    /// were.
    pub(crate) async fn packages(&self) -> Result<Vec<Package>> {
        self.read(|r| r.packages.query()?.collect()).await
    }

    /// Every version of a project which is installed.
    pub(crate) async fn versions(&self, name: &str) -> Result<Vec<Package>> {
        let mut packages = self.packages().await?;
        packages.retain(|p| p.name == name);
        Ok(packages)
    }

    /// What was unpacked for a package.
    pub(crate) async fn files(&self, id: i64) -> Result<Vec<FileRow>> {
        self.read(move |r| r.files.bind((id,))?.collect()).await
    }

    /// What a package exposes.
    pub(crate) async fn links(&self, id: i64) -> Result<Vec<Placed>> {
        let rows = self
            .read(move |r| r.links.bind((id,))?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|row| {
                let area = Area::from_text(&row.area);
                let kind = LinkKind::from_text(&row.kind);

                let (Some(area), Some(kind)) = (area, kind) else {
                    anyhow::bail!(
                        "the database has a link of an unknown type ({}, {}), was it written by a newer version of stuva?",
                        row.area,
                        row.kind
                    );
                };

                Ok(Placed {
                    link: Link {
                        area,
                        dest: RelativePathBuf::from(row.dest),
                        source: RelativePathBuf::from(row.source),
                        kind,
                    },
                    path: row.path,
                    checksum: row.checksum,
                })
            })
            .collect()
    }

    /// What has been decided about a project.
    pub(crate) async fn policy(&self, name: &str) -> Result<Policy> {
        let key = name.to_owned();

        let row = self
            .read(move |r| r.policy.bind((key,))?.next().transpose())
            .await?;

        let Some(row) = row else {
            return Ok(Policy::default());
        };

        let platform = match &row.platform {
            Some(text) => Some(identify::parse_platform(text).with_context(|| {
                format!(
                    "the database has {name} for an unknown platform ({text}), was it written by a newer version of stuva?"
                )
            })?),
            None => None,
        };

        Ok(Policy {
            platform,
            desktop: row.desktop,
            recipe: row.recipe.as_deref().map(Choice::from),
        })
    }

    /// What the user has last been told by the recipe of a project.
    pub(crate) async fn advice(&self, name: &str) -> Result<String> {
        let key = name.to_owned();

        let row = self
            .read(move |r| r.advice.bind((key,))?.next().transpose())
            .await?;

        Ok(row.map(|(advice,)| advice).unwrap_or_default())
    }

    /// The name and version of the package which exposes something at `path`.
    pub(crate) async fn owner(&self, path: String) -> Result<Option<(String, String)>> {
        self.read(move |r| r.owner.bind((path,))?.next().transpose())
            .await
    }

    /// Add a package which exposes what it does at the given paths, replacing
    /// the same version of it, and make it the active one of its project.
    pub(crate) async fn install(&self, package: NewPackage, placed: Vec<PlacedAt>) -> Result<i64> {
        self.write(move |w| {
            let p = &package;

            w.delete_package.execute((&p.name, &p.version))?;

            let (id,) = w
                .insert_package
                .bind((
                    &p.name, &p.version, p.strategy, &p.url, &p.sha256, &p.repo, &p.tag, &p.asset,
                ))?
                .next()
                .transpose()?
                .ok_or_else(|| Error::custom("no id for the inserted package"))?;

            let platform = p.policy.platform.map(|platform| platform.to_string());
            let recipe = p.policy.recipe.as_ref().map(Choice::as_str);
            w.put_policy
                .execute((&p.name, platform, p.policy.desktop, recipe, &p.advice))?;

            for file in &p.files {
                w.insert_file.execute((
                    id,
                    &file.path,
                    file.size,
                    file.executable,
                    &file.checksum,
                    &file.target,
                ))?;
            }

            for link in &p.links {
                w.insert_link.execute((
                    id,
                    link.area.as_str(),
                    link.dest.as_str(),
                    link.source.as_str(),
                    link.kind.as_str(),
                ))?;
            }

            w.insert_installation
                .execute((&p.name, &p.version, &p.url))?;

            w.activate(&p.name, id, &placed)?;
            Ok(id)
        })
        .await
    }

    /// Make a version the active one of its project, which exposes what it
    /// does at the given paths.
    pub(crate) async fn activate(
        &self,
        name: String,
        id: i64,
        placed: Vec<PlacedAt>,
    ) -> Result<()> {
        self.write(move |w| w.activate(&name, id, &placed)).await
    }

    /// Forget about a package, and what was decided about the project if it was
    /// the only version of it.
    pub(crate) async fn delete_package(&self, name: String, version: String) -> Result<()> {
        self.write(move |w| {
            w.delete_package.execute((name, version))?;
            w.delete_policies.execute(())?;
            Ok(())
        })
        .await
    }

    /// Look up an archive in the cache.
    pub(crate) async fn archive(&self, url: String) -> Result<Option<ArchiveRow>> {
        self.read(move |r| r.archive.bind((url,))?.next().transpose())
            .await
    }

    /// Every archive in the cache.
    pub(crate) async fn archives(&self) -> Result<Vec<ArchiveRow>> {
        self.read(|r| r.archives.query()?.collect()).await
    }

    /// Add an archive to the cache, replacing any from the same URL.
    pub(crate) async fn put_archive(&self, archive: ArchiveRow) -> Result<()> {
        self.write(move |w| {
            let a = &archive;
            w.put_archive.execute((
                &a.url,
                &a.file,
                &a.name,
                &a.final_url,
                a.size,
                &a.sha256,
                &a.etag,
                &a.last_modified,
            ))?;
            Ok(())
        })
        .await
    }

    /// Forget about archives.
    pub(crate) async fn delete_archives(&self, urls: Vec<String>) -> Result<()> {
        self.write(move |w| {
            for url in &urls {
                w.delete_archive.execute((url,))?;
            }

            Ok(())
        })
        .await
    }

    /// The URLs of archives to keep: those of everything that is installed,
    /// and of the last `keep` installations.
    pub(crate) async fn retained(&self, keep: u32) -> Result<Vec<String>> {
        let rows = self
            .read(move |r| {
                r.retained
                    .bind((i64::from(keep),))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;

        Ok(rows.into_iter().map(|(url,)| url).collect())
    }
}

#[cfg(test)]
mod tests {
    use relative_path::RelativePathBuf;
    use sqll::{Connection, Migrations};

    use super::{ArchiveRow, Db, FileRow, MIGRATIONS, NewPackage, Policy};
    use crate::platform::Platform;
    use crate::recipe::Choice;
    use crate::strategy::{Area, Link, LinkKind};

    fn package(name: &str, version: &str) -> NewPackage {
        NewPackage {
            name: name.to_owned(),
            version: version.to_owned(),
            strategy: "flat",
            url: format!("https://example.com/{name}-{version}.tar.gz"),
            sha256: [1; 32],
            repo: None,
            tag: None,
            asset: None,
            policy: Policy::default(),
            advice: String::new(),
            files: vec![
                FileRow {
                    path: String::from("a"),
                    size: 1,
                    executable: true,
                    checksum: Some([2; 16]),
                    target: None,
                },
                FileRow {
                    path: String::from("b"),
                    size: 0,
                    executable: false,
                    checksum: None,
                    target: Some(String::from("a")),
                },
            ],
            links: vec![link()],
        }
    }

    fn link() -> Link {
        Link {
            area: Area::Bin,
            dest: RelativePathBuf::from("a"),
            source: RelativePathBuf::from("a"),
            kind: LinkKind::Symlink,
        }
    }

    #[tokio::test]
    async fn packages() {
        let db = Db::memory().await.unwrap();

        let a1 = db.install(package("a", "1"), vec![]).await.unwrap();
        let a2 = db.install(package("a", "2"), vec![]).await.unwrap();
        assert_eq!(db.files(a1).await.unwrap(), package("a", "1").files);

        let path = || String::from("/bin/a");
        let activate = |id| db.activate(String::from("a"), id, vec![(link(), path(), None)]);

        activate(a1).await.unwrap();
        assert_eq!(db.owner(path()).await.unwrap().unwrap().1, "1");

        activate(a2).await.unwrap();
        assert_eq!(db.owner(path()).await.unwrap().unwrap().1, "2");

        let versions = db.versions("a").await.unwrap();
        assert_eq!(
            versions.iter().map(|p| p.active).collect::<Vec<_>>(),
            [false, true]
        );

        // Replaces the same version, along with everything that belongs to it.
        let again = db.install(package("a", "2"), vec![]).await.unwrap();
        assert_eq!(db.versions("a").await.unwrap().len(), 2);
        assert_eq!(db.owner(path()).await.unwrap(), None);
        assert_eq!(db.files(again).await.unwrap().len(), 2);

        db.delete_package(String::from("a"), String::from("2"))
            .await
            .unwrap();
        assert!(db.files(again).await.unwrap().is_empty());
        assert!(db.links(again).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn policies() {
        let db = Db::memory().await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), Policy::default());

        let policy = Policy {
            platform: Some(Platform::WINDOWS),
            desktop: Some(false),
            recipe: Some(Choice::Named(String::from("c"))),
        };

        for version in ["1", "2"] {
            let package = NewPackage {
                policy: policy.clone(),
                advice: format!("told by {version}"),
                ..package("a", version)
            };
            db.install(package, vec![]).await.unwrap();
        }

        db.install(package("b", "1"), vec![]).await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), policy);
        assert_eq!(db.policy("b").await.unwrap(), Policy::default());
        assert_eq!(db.advice("a").await.unwrap(), "told by 2");
        assert_eq!(db.advice("b").await.unwrap(), "");

        // Kept for as long as there is any version left.
        let delete = |version: &str| db.delete_package(String::from("a"), version.to_owned());
        delete("1").await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), policy);
        delete("2").await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), Policy::default());
    }

    /// The versions of `a`, with the one that was used last first.
    async fn recent(db: &Db) -> Vec<String> {
        let mut versions = db.versions("a").await.unwrap();
        versions.sort_by_key(|p| std::cmp::Reverse(p.activated));
        versions.into_iter().map(|p| p.version).collect()
    }

    #[tokio::test]
    async fn remembers_what_was_used() {
        let db = Db::memory().await.unwrap();

        let a1 = db.install(package("a", "1"), vec![]).await.unwrap();
        db.install(package("a", "2"), vec![]).await.unwrap();
        db.install(package("b", "1"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["2", "1"]);

        db.activate(String::from("a"), a1, vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["1", "2"]);

        db.install(package("a", "3"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["3", "1", "2"]);

        // Installing a version again is also to use it.
        db.install(package("a", "2"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["2", "3", "1"]);
    }

    #[tokio::test]
    async fn migrates_what_was_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = Connection::open(&path).unwrap();
        let first = MIGRATIONS.iter().copied().take(1);
        Migrations::new().run(&c, first).unwrap();

        // The first version is active, despite being installed before others.
        for (name, version, active) in [("a", 1, 1), ("a", 2, 0), ("a", 3, 0), ("b", 1, 1)] {
            c.execute(format!(
                "INSERT INTO packages (name, version, active, strategy, url, sha256, installed_at)
                 VALUES ('{name}', '{version}', {active}, 'flat', '', zeroblob(32), 0)"
            ))
            .unwrap();
        }

        drop(c);

        let db = Db::open(&path).await.unwrap();
        assert_eq!(recent(&db).await, ["1", "3", "2"]);

        db.install(package("a", "4"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["4", "1", "3", "2"]);
    }

    #[tokio::test]
    async fn retention() {
        let db = Db::memory().await.unwrap();

        for name in ["a", "b", "c", "d"] {
            let p = package(name, "1");

            db.put_archive(ArchiveRow {
                url: p.url.clone(),
                file: name.to_owned(),
                name: name.to_owned(),
                final_url: p.url.clone(),
                size: 1,
                sha256: [0; 32],
                etag: None,
                last_modified: None,
            })
            .await
            .unwrap();

            db.install(p, vec![]).await.unwrap();

            // Leave only `a` installed.
            if name != "a" {
                db.delete_package(name.to_owned(), String::from("1"))
                    .await
                    .unwrap();
            }
        }

        let names = |urls: Vec<String>| {
            urls.iter()
                .map(|url| url.chars().nth(20).unwrap().to_string())
                .collect::<Vec<_>>()
        };

        assert_eq!(names(db.retained(0).await.unwrap()), ["a"]);
        assert_eq!(names(db.retained(1).await.unwrap()), ["a", "d"]);
        assert_eq!(names(db.retained(2).await.unwrap()), ["a", "c", "d"]);
    }
}
