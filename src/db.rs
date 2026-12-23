//! The database, which knows what is installed and what is in the cache.

mod config;
mod id;
mod paths;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use because::Context;
use relative_path::RelativePathBuf;
use rust_embed::RustEmbed;
use sqll::{
    Connection, Error, JournalMode, Migrations, OpenOptions, Pool, PoolBuilder, Row, Statements,
    TypedStatement,
};

use self::config::{Config, Setting};
pub use self::id::{AssetId, InstallId};
use self::id::{EntrypointId, HistoryId};
use self::paths::Paths;
use crate::assets::{self, Address, Asset};
use crate::blocking::run_blocking;
use crate::classify::chosen::Classified;
use crate::current::{How, Seen, Snapshot};
use crate::dirs::Dirs;
use crate::entry::{Choices, Entrypoint, Entrypoints, Modified};
use crate::error::{self, Message, Result, fail};
use crate::icon::Icon;
use crate::kept::Rules;
use crate::platform::Platform;
use crate::strategy::{Area, Link, LinkKind};
use crate::wine::Runner;

/// The schema comes first, followed by the migrations that lead up to it. See
/// the top of the first one for how to make a change.
#[derive(RustEmbed)]
#[folder = "migrations"]
struct Embedded;

/// The schema of a new database, and what has to be run on one that is not.
struct Schema {
    base: String,
    /// By what they are recorded as, in order.
    migrations: Vec<(String, String)>,
}

impl Schema {
    fn load() -> Result<Self> {
        let mut names = Embedded::iter().collect::<Vec<_>>();
        names.sort();

        let mut files = names.into_iter().map(|name| {
            let context = || Message::ReadingMigration {
                name: name.to_string(),
            };
            let file = Embedded::get(&name).with_context(context)?;
            let sql = String::from_utf8(file.data.into_owned()).with_context(context)?;
            let id = name.strip_suffix(".sql").with_context(context)?;
            Ok::<_, error::Error>((id.to_owned(), sql))
        });

        let (_, base) = files.next().context(Message::NoSchema)??;

        Ok(Self {
            base,
            migrations: files.collect::<Result<_>>()?,
        })
    }

    fn apply(&self, c: &Connection) -> Result<(), Error> {
        Migrations::new()
            .fresh_schema(&self.base)
            // Tables that others refer to are replaced by some of them.
            .foreign_keys_off(true)
            .run(c, self.migrations.iter().map(|(id, sql)| (id, sql)))?;

        Ok(())
    }
}

/// How many reads can happen at the same time.
const READERS: usize = 4;

/// The digest of an archive.
pub type Sha256 = [u8; 32];
/// The checksum of an installed file.
pub type Checksum = [u8; 16];

/// A package at one version, which is unpacked.
#[derive(Debug, Clone)]
pub struct Install {
    pub id: InstallId,
    pub name: String,
    pub version: String,
    pub active: bool,
    /// Higher for installs which were made the active one later.
    pub activated: i64,
    pub url: String,
    pub sha256: Sha256,
    pub repo: Option<String>,
    pub tag: Option<String>,
    pub asset: Option<String>,
    /// Whether what it exposes goes through `current`, unlike that of what an
    /// earlier version of stuva has switched to.
    pub through_current: bool,
}

impl Install {
    /// Whether it came from a repository which is called `name`, whoever owns
    /// it.
    pub fn is_from(&self, name: &str) -> bool {
        self.repo
            .as_deref()
            .and_then(|repo| repo.split_once('/'))
            .is_some_and(|(_, repo)| repo.eq_ignore_ascii_case(name))
    }
}

/// What has been decided about how to install a package.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Policy {
    /// The platform to install it for, unless it is the one stuva runs on.
    pub platform: Option<Platform>,
    /// Whether to add graphical programs to the menu of applications.
    pub desktop: Option<bool>,
    /// The asset pattern or filter to use for future releases.
    pub asset: Option<String>,
    /// The release tag pattern or filter to use for future releases.
    pub release: Option<String>,
    /// Whether to only unpack it, and expose nothing but what the user has
    /// named.
    pub stow: bool,
    /// What the directory of the install in use is made of.
    pub current: How,
}

#[derive(Debug, Clone, Row)]
struct InstallRow {
    id: InstallId,
    name: String,
    version: String,
    active: bool,
    activated: i64,
    url: String,
    sha256: Sha256,
    config: String,
}

#[derive(Debug, Clone, Row)]
struct EntrypointRow {
    explicit: bool,
    name: String,
    path: Option<String>,
    config: String,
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
}

#[derive(Debug, Clone, Row)]
struct ExposedRow {
    area: String,
    dest: String,
    source: String,
    kind: String,
    path: String,
    checksum: Option<Checksum>,
}

/// Something which is exposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub link: Link,
    /// Where it is.
    pub path: String,
    /// Set for files that were generated.
    pub checksum: Option<Checksum>,
}

#[derive(Debug, Clone, Row)]
struct AssetRow {
    id: AssetId,
    package: Option<String>,
    kind: String,
    name: String,
    file: String,
}

/// What changes about the entrypoints of a package along with what it exposes.
#[derive(Debug, Default)]
pub struct Changes {
    /// The names of explicit entrypoints to forget about.
    pub forget: Vec<String>,
    /// What an explicit entrypoint is called and what to call it instead, which
    /// comes before anything else that changes about it.
    pub rename: Option<(String, String)>,
    /// Explicit entrypoints to add, or to replace by their names.
    pub add: Vec<Entrypoint>,
    /// The names of automatic entrypoints to forget what was decided about,
    /// which comes before anything else that is decided about them.
    pub reset: Vec<String>,
    /// What is different about an automatic entrypoint, which can be nothing.
    pub modify: Option<Modified>,
    /// The name of an automatic entrypoint to no longer expose.
    pub remove: Option<String>,
    /// Everything that the files in the package are, if that changes.
    pub classified: Option<Classified>,
    /// Something to add to the assets of the package, which comes before
    /// anything that uses it.
    pub asset: Option<Asset>,
}

impl Changes {
    /// Make the same changes to what is known already, which is what is stored
    /// because of them.
    pub fn apply(&self, to: &mut Entrypoints) {
        to.explicit.retain(|e| !self.forget.contains(&e.name));

        if let Some((from, name)) = &self.rename
            && let Some(entry) = to.explicit.iter_mut().find(|e| e.name == *from)
        {
            entry.name.clone_from(name);
        }

        for entry in &self.add {
            to.explicit.retain(|e| e.name != entry.name);
            to.explicit.push(entry.clone());
        }

        to.modified.retain(|e| !self.reset.contains(&e.automatic));
        to.removed.retain(|name| !self.reset.contains(name));

        if let Some(entry) = &self.modify {
            to.modified.retain(|e| e.automatic != entry.automatic);
            to.removed.remove(&entry.automatic);

            if !entry.is_unchanged() {
                to.modified.push(entry.clone());
            }
        }

        if let Some(name) = &self.remove {
            to.modified.retain(|e| e.automatic != *name);
            to.removed.insert(name.clone());
        }

        if let Some(classified) = &self.classified {
            to.classified.clone_from(classified);
        }

        to.explicit.sort_by(|a, b| a.name.cmp(&b.name));
        to.modified.sort_by(|a, b| a.automatic.cmp(&b.automatic));
    }
}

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

/// An install to add to the database.
pub struct NewInstall {
    pub name: String,
    pub version: String,
    pub strategy: &'static str,
    pub url: String,
    pub sha256: Sha256,
    pub repo: Option<String>,
    pub tag: Option<String>,
    pub asset: Option<String>,
    pub policy: Policy,
    pub files: Vec<FileRow>,
    pub snapshot: Snapshot,
    /// What was planned to be exposed, regardless of what the user has decided.
    pub links: Vec<Link>,
    pub changes: Changes,
}

/// An entrypoint whose path choices have to be updated along with a renamed
/// package.
#[derive(Debug, Clone)]
pub struct RewrittenChoice {
    /// The package that the entrypoint belongs to, already by its new name if
    /// it belongs to the renamed package itself.
    pub package: String,
    pub explicit: bool,
    pub name: String,
    pub wine: Option<Runner>,
    pub prefix: Option<String>,
}

/// Everything to update in the database when renaming a package.
pub struct PackageRename {
    pub from: String,
    pub to: String,
    /// What the active install of the renamed package exposes now, if there is
    /// one.
    pub active: Option<(InstallId, Vec<Placed>)>,
    /// Added Wine or Proton entries whose paths changed, as `(name, path)`.
    pub wines: Vec<(String, String)>,
    /// What programs for Windows are run with by default, if that changed.
    pub default_wine: Option<Runner>,
    /// Entrypoints whose `wine` or `prefix` paths changed.
    pub choices: Vec<RewrittenChoice>,
    /// Other packages whose exposed files changed along with this rename.
    pub dependents: Vec<(String, InstallId, Vec<Placed>)>,
}

#[derive(Statements)]
#[sql(read_only)]
struct Read {
    #[sql = "SELECT i.id, i.package, i.version, i.active, i.activated, i.url, i.sha256, (SELECT json_group_object(c.key, json(c.value)) FROM install_config AS c WHERE c.install_id = i.id AND c.key != 'seen') FROM installs AS i ORDER BY i.package, i.sequence"]
    installs: TypedStatement<(), InstallRow>,
    #[sql = "SELECT json_group_object(key, json(value)) FROM install_config WHERE install_id = ?"]
    install: TypedStatement<(InstallId,), (String,)>,
    #[sql = "SELECT path, size, executable, checksum, target FROM files WHERE install_id = ? ORDER BY path"]
    files: TypedStatement<(InstallId,), FileRow>,
    #[sql = "SELECT area, dest, source, kind FROM links WHERE install_id = ? ORDER BY area, dest"]
    links: TypedStatement<(InstallId,), LinkRow>,
    #[sql = "SELECT area, dest, source, kind, path, checksum FROM exposed WHERE install_id = ? ORDER BY area, dest"]
    exposed: TypedStatement<(InstallId,), ExposedRow>,
    #[sql = "SELECT json_group_object(key, json(value)) FROM package_config WHERE package = ?"]
    package: TypedStatement<(String,), (String,)>,
    #[sql = "SELECT e.explicit, e.name, e.path, (SELECT json_group_object(c.key, json(c.value)) FROM entrypoint_config AS c WHERE c.entrypoint_id = e.id) FROM entrypoints AS e WHERE e.package = ? ORDER BY e.name"]
    entrypoints: TypedStatement<(String,), EntrypointRow>,
    #[sql = "SELECT i.package, i.version FROM exposed AS e JOIN installs AS i ON i.id = e.install_id WHERE e.path = ?"]
    owner: TypedStatement<(String,), (String, String)>,
    #[sql = "SELECT url, file, name, final_url, size, sha256, etag, last_modified FROM archives WHERE url = ?"]
    archive: TypedStatement<(String,), ArchiveRow>,
    #[sql = "SELECT url, file, name, final_url, size, sha256, etag, last_modified FROM archives ORDER BY url"]
    archives: TypedStatement<(), ArchiveRow>,
    #[sql = "SELECT url FROM installs UNION SELECT url FROM (SELECT url FROM history ORDER BY sequence DESC LIMIT ?)"]
    retained: TypedStatement<(i64,), (String,)>,
    #[sql = "SELECT name, path FROM wines ORDER BY name"]
    wines: TypedStatement<(), (String, String)>,
    #[sql = "SELECT json_group_object(key, json(value)) FROM config"]
    config: TypedStatement<(), (String,)>,
    #[sql = "SELECT key, value FROM config ORDER BY key"]
    config_rows: TypedStatement<(), (String, String)>,
    #[sql = "SELECT id, package, kind, name, file FROM assets ORDER BY package IS NOT NULL, package, kind, name"]
    assets: TypedStatement<(), AssetRow>,
    #[sql = "PRAGMA user_version"]
    unconverted: TypedStatement<(), (i64,)>,
}

#[derive(Statements)]
#[allow(clippy::type_complexity)]
struct Write {
    #[sql = "SELECT EXISTS (SELECT 1 FROM installs WHERE id = ?)"]
    install_taken: TypedStatement<(InstallId,), (bool,)>,
    #[sql = "SELECT EXISTS (SELECT 1 FROM entrypoints WHERE id = ?)"]
    entrypoint_taken: TypedStatement<(EntrypointId,), (bool,)>,
    #[sql = "SELECT EXISTS (SELECT 1 FROM history WHERE id = ?)"]
    history_taken: TypedStatement<(HistoryId,), (bool,)>,
    #[sql = "INSERT OR IGNORE INTO packages (name) VALUES (?)"]
    insert_package: TypedStatement<(String,), ()>,
    #[sql = "INSERT INTO packages (name) VALUES (?)"]
    create_package: TypedStatement<(String,), ()>,
    #[sql = "DELETE FROM packages WHERE name = ?"]
    delete_package: TypedStatement<(String,), ()>,
    #[sql = "DELETE FROM packages WHERE name NOT IN (SELECT package FROM installs)"]
    delete_packages: TypedStatement<(), ()>,
    #[sql = "UPDATE package_config SET package = ? WHERE package = ?"]
    rename_package_config: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE installs SET package = ? WHERE package = ?"]
    rename_installs: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE entrypoints SET package = ? WHERE package = ?"]
    rename_entrypoints: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE assets SET package = ? WHERE package = ?"]
    rename_assets: TypedStatement<(String, String), ()>,
    #[sql = "SELECT id FROM entrypoints WHERE package = ? AND explicit = ? AND name = ?"]
    entrypoint_id: TypedStatement<(String, bool, String), (EntrypointId,)>,
    #[sql = "INSERT OR REPLACE INTO package_config (package, key, value) VALUES (?, ?, ?)"]
    put_package_config: TypedStatement<(String, String, String), ()>,
    #[sql = "DELETE FROM package_config WHERE package = ? AND key = ?"]
    delete_package_config: TypedStatement<(String, String), ()>,
    #[sql = "INSERT INTO installs (id, package, version, sequence, url, sha256, installed_at) VALUES (?, ?, ?, (SELECT COALESCE(MAX(sequence), 0) + 1 FROM installs), ?, ?, unixepoch())"]
    insert_install: TypedStatement<(InstallId, String, String, String, Sha256), ()>,
    #[sql = "DELETE FROM installs WHERE package = ? AND version = ?"]
    delete_install: TypedStatement<(String, String), ()>,
    #[sql = "INSERT OR REPLACE INTO install_config (install_id, key, value) VALUES (?, ?, ?)"]
    put_install_config: TypedStatement<(InstallId, String, String), ()>,
    #[sql = "DELETE FROM install_config WHERE install_id = ? AND key = ?"]
    delete_install_config: TypedStatement<(InstallId, String), ()>,
    #[sql = "DELETE FROM install_config WHERE key IN ('seen', 'through_current')"]
    forget_newer: TypedStatement<(), ()>,
    #[sql = "INSERT INTO entrypoints (id, package, explicit, name, path) VALUES (?, ?, ?, ?, ?) ON CONFLICT (package, explicit, name) DO UPDATE SET path = excluded.path RETURNING id"]
    put_entrypoint:
        TypedStatement<(EntrypointId, String, bool, String, Option<String>), (EntrypointId,)>,
    #[sql = "UPDATE entrypoints SET name = ? WHERE package = ? AND explicit = 1 AND name = ?"]
    rename_entrypoint: TypedStatement<(String, String, String), ()>,
    #[sql = "DELETE FROM entrypoints WHERE package = ? AND explicit = ? AND name = ?"]
    delete_entrypoint: TypedStatement<(String, bool, String), ()>,
    #[sql = "DELETE FROM entrypoints WHERE package = ? AND explicit = 0 AND path IS NULL AND id NOT IN (SELECT entrypoint_id FROM entrypoint_config)"]
    delete_unchanged_entrypoints: TypedStatement<(String,), ()>,
    #[sql = "INSERT OR REPLACE INTO entrypoint_config (entrypoint_id, key, value) VALUES (?, ?, ?)"]
    put_entrypoint_config: TypedStatement<(EntrypointId, String, String), ()>,
    #[sql = "DELETE FROM entrypoint_config WHERE entrypoint_id = ? AND key = ?"]
    delete_entrypoint_config: TypedStatement<(EntrypointId, String), ()>,
    #[sql = "INSERT INTO files (install_id, path, size, executable, checksum, target) VALUES (?, ?, ?, ?, ?, ?)"]
    insert_file: TypedStatement<
        (
            InstallId,
            String,
            i64,
            bool,
            Option<Checksum>,
            Option<String>,
        ),
        (),
    >,
    #[sql = "INSERT INTO links (install_id, area, dest, source, kind) VALUES (?, ?, ?, ?, ?)"]
    insert_link: TypedStatement<(InstallId, String, String, String, String), ()>,
    #[sql = "INSERT INTO history (id, sequence, package, version, url, installed_at) VALUES (?, (SELECT COALESCE(MAX(sequence), 0) + 1 FROM history), ?, ?, ?, unixepoch())"]
    insert_history: TypedStatement<(HistoryId, String, String, String), ()>,
    #[sql = "DELETE FROM exposed WHERE install_id IN (SELECT id FROM installs WHERE package = ?)"]
    unplace: TypedStatement<(String,), ()>,
    #[sql = "UPDATE installs SET active = 0 WHERE package = ?"]
    deactivate: TypedStatement<(String,), ()>,
    #[sql = "UPDATE installs SET active = 1, activated = (SELECT MAX(activated) + 1 FROM installs) WHERE id = ?"]
    set_active: TypedStatement<(InstallId,), ()>,
    #[sql = "INSERT INTO exposed (path, install_id, area, dest, source, kind, checksum) VALUES (?, ?, ?, ?, ?, ?, ?)"]
    place: TypedStatement<
        (
            String,
            InstallId,
            String,
            String,
            String,
            String,
            Option<Checksum>,
        ),
        (),
    >,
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
    #[sql = "INSERT INTO wines (name, path) VALUES (?, ?)"]
    insert_wine: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE wines SET path = ? WHERE name = ?"]
    update_wine: TypedStatement<(String, String), ()>,
    #[sql = "DELETE FROM wines WHERE name = ?"]
    delete_wine: TypedStatement<(String,), ()>,
    #[sql = "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)"]
    put_config: TypedStatement<(String, String), ()>,
    #[sql = "DELETE FROM config WHERE key = ?"]
    delete_config: TypedStatement<(String,), ()>,
    #[sql = "INSERT INTO assets (id, package, kind, name, file) VALUES (?, ?, ?, ?, ?)"]
    insert_asset: TypedStatement<(AssetId, Option<String>, String, String, String), ()>,
    #[sql = "UPDATE assets SET name = ?, file = ? WHERE id = ?"]
    update_asset: TypedStatement<(String, String, AssetId), ()>,
    #[sql = "DELETE FROM assets WHERE id = ?"]
    delete_asset: TypedStatement<(AssetId,), ()>,
    #[sql = "DELETE FROM entrypoint_config WHERE key = 'icon' AND value = CAST(? AS TEXT)"]
    forget_icon: TypedStatement<(AssetId,), ()>,
    #[sql = "SELECT EXISTS (SELECT 1 FROM wines WHERE path = ?)"]
    wine_taken: TypedStatement<(String,), (bool,)>,
    #[sql = "PRAGMA user_version"]
    unconverted: TypedStatement<(), (i64,)>,
    #[sql = "PRAGMA user_version = 0"]
    converted: TypedStatement<(), ()>,
    #[sql = "SELECT url FROM installs UNION SELECT url FROM history UNION SELECT url FROM archives UNION SELECT final_url FROM archives"]
    urls: TypedStatement<(), (String,)>,
    #[sql = "UPDATE installs SET url = ? WHERE url = ?"]
    convert_install: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE history SET url = ? WHERE url = ?"]
    convert_history: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE OR IGNORE archives SET url = ? WHERE url = ?"]
    convert_archive: TypedStatement<(String, String), ()>,
    #[sql = "UPDATE archives SET final_url = ? WHERE final_url = ?"]
    convert_final_url: TypedStatement<(String, String), ()>,
    #[sql = "SELECT path FROM wines"]
    wine_paths: TypedStatement<(), (String,)>,
    #[sql = "UPDATE OR IGNORE wines SET path = ? WHERE path = ?"]
    convert_wine: TypedStatement<(String, String), ()>,
    #[sql = "SELECT DISTINCT value ->> '$' FROM entrypoint_config WHERE key IN ('wine', 'prefix') AND json_type(value) = 'text'"]
    chosen_paths: TypedStatement<(), (String,)>,
    #[sql = "UPDATE entrypoint_config SET value = json_quote(?) WHERE key IN ('wine', 'prefix') AND json_type(value) = 'text' AND value ->> '$' = ?"]
    convert_chosen: TypedStatement<(String, String), ()>,
    #[sql = "SELECT install_id, value FROM install_config WHERE key = 'seen'"]
    all_seen: TypedStatement<(), (InstallId, String)>,
    #[sql = "SELECT id, package, version, url, sha256 FROM installs"]
    install_urls: TypedStatement<(), (InstallId, String, String, String, Sha256)>,
    #[sql = "SELECT url, sha256 FROM archives ORDER BY url"]
    archive_urls: TypedStatement<(), (String, Sha256)>,
    #[sql = "SELECT id, package, version, url FROM history"]
    history_urls: TypedStatement<(), (HistoryId, String, String, String)>,
    #[sql = "UPDATE installs SET url = ? WHERE id = ?"]
    set_install_url: TypedStatement<(String, InstallId), ()>,
    #[sql = "UPDATE history SET url = ? WHERE id = ?"]
    set_history_url: TypedStatement<(String, HistoryId), ()>,
    #[sql = "UPDATE OR IGNORE archives SET url = ?1, final_url = ?1 WHERE url = ?2"]
    set_archive_url: TypedStatement<(String, String), ()>,
}

impl Write {
    fn activate(
        &mut self,
        name: &str,
        id: InstallId,
        placed: &[Placed],
        changes: &Changes,
    ) -> Result<(), Error> {
        self.unplace.execute((name,))?;
        self.deactivate.execute((name,))?;
        self.set_active.execute((id,))?;
        self.configure_install(id, [config::THROUGH_CURRENT.flag(true)])?;
        self.place_all(id, placed)?;

        if let Some(asset) = &changes.asset {
            self.add_asset(asset)?;
        }

        for forget in &changes.forget {
            self.delete_entrypoint.execute((name, true, forget))?;
        }

        if let Some((from, to)) = &changes.rename {
            self.rename_entrypoint.execute((to, name, from))?;
        }

        for entry in &changes.add {
            let Entrypoint {
                name: entry,
                path,
                choices,
            } = entry;

            self.configure_entrypoint(name, true, entry, Some(path.as_str()), chosen(choices))?;
        }

        for reset in &changes.reset {
            self.delete_entrypoint.execute((name, false, reset))?;
        }

        let modified = changes.modify.iter().cloned().map(|entry| (entry, false));
        let removed = changes.remove.iter().map(|n| (Modified::new(n), true));

        for (entry, removed) in modified.chain(removed) {
            let Modified {
                automatic,
                name: rename,
                path,
                choices,
            } = &entry;

            let settings = chosen(choices).into_iter().chain([
                config::RENAME.set(rename.as_ref()),
                config::REMOVED.flag(removed),
            ]);

            let path = path.as_ref().map(|path| path.as_str());
            self.configure_entrypoint(name, false, automatic, path, settings)?;
        }

        if let Some(classified) = &changes.classified {
            let value = Some(classified).filter(|classified| !classified.is_empty());
            self.configure_package(name, [config::CLASSIFIED.set(value)])?;
        }

        self.delete_unchanged_entrypoints.execute((name,))?;
        Ok(())
    }

    fn add_asset(&mut self, asset: &Asset) -> Result<(), Error> {
        let Asset { id, address, file } = asset;

        let Address {
            package,
            kind,
            name,
        } = address;

        self.insert_asset
            .execute((id, package, kind.as_str(), name, file.to_string()))?;
        Ok(())
    }

    fn place_all(&mut self, id: InstallId, placed: &[Placed]) -> Result<(), Error> {
        for Placed {
            link,
            path,
            checksum,
        } in placed
        {
            self.place.execute((
                path,
                id,
                link.area.as_str(),
                link.dest.as_str(),
                link.source.as_str(),
                link.kind.as_str(),
                checksum,
            ))?;
        }

        Ok(())
    }

    /// Convert what was stored before paths were URIs, other than what a
    /// migration could. What can't be converted still is read as what it is.
    fn convert(&mut self, paths: &Paths) -> Result<(), Error> {
        // Another process might have done so in the meantime.
        if !is_unconverted(&mut self.unconverted)? {
            return Ok(());
        }

        self.forget_local()?;

        let urls = self.urls.query()?.collect::<Result<Vec<_>, _>>()?;

        for (from,) in &urls {
            let to = &paths.store_url(from);

            if to != from {
                self.convert_install.execute((to, from))?;
                self.convert_history.execute((to, from))?;
                self.convert_archive.execute((to, from))?;
                self.convert_final_url.execute((to, from))?;
            }
        }

        // Anything else is not a path, such as `proton`.
        let store = |from: &str| {
            let is_path = from.starts_with('/');
            is_path.then(|| paths.store(from).ok()).flatten()
        };

        let wines = self.wine_paths.query()?.collect::<Result<Vec<_>, _>>()?;

        for (from,) in &wines {
            if let Some(to) = store(from) {
                self.convert_wine.execute((&to, from))?;
            }
        }

        let chosen = self.chosen_paths.query()?.collect::<Result<Vec<_>, _>>()?;

        for (from,) in &chosen {
            if let Some(to) = store(from) {
                self.convert_chosen.execute((&to, from))?;
            }
        }

        let seen = self.all_seen.query()?.collect::<Result<Vec<_>, _>>()?;

        for (id, value) in seen {
            // What can't be read is an error once something needs it.
            let Ok(mut seen) = serde_json::from_str::<Seen>(&value) else {
                continue;
            };

            let before = seen.clone();
            paths.store_seen(&mut seen);

            if seen != before {
                self.configure_install(id, [config::SEEN.set(Some(&seen))])?;
            }
        }

        self.converted.execute(())?;
        Ok(())
    }

    /// Forget where what was installed from this computer was, which stuva 0.0.6
    /// and earlier remembered.
    fn forget_local(&mut self) -> Result<(), Error> {
        let installs = self.install_urls.query()?.collect::<Result<Vec<_>, _>>()?;
        let archives = self.archive_urls.query()?.collect::<Result<Vec<_>, _>>()?;
        let history = self.history_urls.query()?.collect::<Result<Vec<_>, _>>()?;

        let local = |url: &str, sha256: &Sha256| {
            paths::local_name(url).map(|name| crate::source::local_url(sha256, &name))
        };

        // History has no digest, so it goes by what it was installed as.
        for (id, package, version, url) in &history {
            let archive = archives.iter().find(|(u, _)| u == url).map(|(_, sha)| sha);
            let install = installs
                .iter()
                .find(|(_, p, v, u, _)| (p, v, u) == (package, version, url));
            let sha256 = archive.or(install.map(|(.., sha)| sha));

            if let Some(to) = sha256.and_then(|sha256| local(url, sha256)) {
                self.set_history_url.execute((to, *id))?;
            }
        }

        for (id, _, _, url, sha256) in &installs {
            if let Some(to) = local(url, sha256) {
                self.set_install_url.execute((to, *id))?;
            }
        }

        // The same file from two places is the same archive now. The one which is
        // left is no longer used, so it is removed when the cache is pruned.
        for (url, sha256) in &archives {
            if let Some(to) = local(url, sha256) {
                self.set_archive_url.execute((to, url.clone()))?;
            }
        }

        Ok(())
    }

    /// Add or replace what is known about an entrypoint.
    fn configure_entrypoint(
        &mut self,
        package: &str,
        explicit: bool,
        name: &str,
        path: Option<&str>,
        settings: impl IntoIterator<Item = Setting>,
    ) -> Result<(), Error> {
        let id = id::unused(&mut self.entrypoint_taken)?;

        // This is the one it already has if it is replaced.
        let (id,) = self
            .put_entrypoint
            .bind((id, package, explicit, name, path))?
            .next()
            .transpose()?
            .ok_or_else(|| Error::custom("no id for the entrypoint"))?;

        for Setting { key, value } in settings {
            match value {
                Some(value) => self.put_entrypoint_config.execute((id, key, value))?,
                None => self.delete_entrypoint_config.execute((id, key))?,
            };
        }

        Ok(())
    }

    /// Add or replace what is known about an install.
    fn configure_install(
        &mut self,
        id: InstallId,
        settings: impl IntoIterator<Item = Setting>,
    ) -> Result<(), Error> {
        for Setting { key, value } in settings {
            match value {
                Some(value) => self.put_install_config.execute((id, key, value))?,
                None => self.delete_install_config.execute((id, key))?,
            };
        }

        Ok(())
    }

    /// Add or replace what has been decided about a package.
    fn configure_package(
        &mut self,
        package: &str,
        settings: impl IntoIterator<Item = Setting>,
    ) -> Result<(), Error> {
        self.insert_package.execute((package,))?;

        for Setting { key, value } in settings {
            match value {
                Some(value) => self.put_package_config.execute((package, key, value))?,
                None => self.delete_package_config.execute((package, key))?,
            };
        }

        Ok(())
    }
}

/// Whether there can be paths which are not stored the way they are now, as
/// opposed to those which are not in any of the directories.
fn is_unconverted(version: &mut TypedStatement<(), (i64,)>) -> Result<bool, Error> {
    let version = version.query()?.next().transpose()?;
    Ok(version.is_some_and(|(version,)| version != 0))
}

/// What to store for the choices about any entrypoint.
fn chosen(choices: &Choices) -> [Setting; 9] {
    let Choices {
        kind,
        desktop,
        title,
        description,
        icon,
        wine,
        prefix,
        capabilities,
        env,
    } = choices;

    [
        config::KIND.set(kind.as_ref()),
        config::DESKTOP.set(desktop.as_ref()),
        config::TITLE.set(title.as_ref()),
        config::DESCRIPTION.set(description.as_ref()),
        config::ICON.set(icon.as_ref().map(|asset| &asset.id)),
        config::WINE.set(wine.as_ref()),
        config::PREFIX.set(prefix.as_ref()),
        config::CAPABILITIES.set(capabilities.as_ref()),
        config::ENV.set((!env.is_empty()).then_some(env)),
    ]
}

/// What to store about the files of an install.
fn seen(snapshot: &Snapshot) -> [Setting; 2] {
    let Snapshot { at, seen } = snapshot;

    [
        config::UNPACKED_AT.set(at.as_ref()),
        config::SEEN.set(Some(seen).filter(|seen| !seen.is_empty())),
    ]
}

/// Come up with the path of a database in memory.
fn in_memory() -> PathBuf {
    static COUNT: AtomicU64 = AtomicU64::new(0);

    // Every connection to what is called `:memory:` has a database of its own,
    // while this is shared between those which use the same name.
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(format!("file:/stuva-{n}?vfs=memdb"))
}

/// A handle to the database.
#[derive(Clone)]
pub struct Db {
    pool: Arc<Pool<Read, Write>>,
    paths: Paths,
    path: Arc<Path>,
}

impl Db {
    /// Open the database in a directory which exists, creating or migrating it
    /// as necessary. This is to be followed by [`Self::within`].
    pub(crate) async fn open(path: &Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.journal_mode(JournalMode::Wal);
        Self::open_with(options, path.to_owned()).await
    }

    /// Use the given directories for the paths in the database, which have to be
    /// the ones that it belongs to.
    pub(crate) async fn within(mut self, dirs: &Dirs) -> Result<Self> {
        self.paths = Paths::new(dirs);

        if self.read(|r| is_unconverted(&mut r.unconverted)).await? {
            let paths = self.paths.clone();
            self.write(move |w| w.convert(&paths)).await?;
        }

        Ok(self)
    }

    /// The path to open the database by with SQLite, for use in tests. This is a
    /// URI if it is in memory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Forget what versions of stuva up to 0.0.2 did not know, for use in tests.
    pub async fn like_earlier(&self) -> Result<()> {
        self.write(|w| w.forget_newer.execute(()).map(drop)).await
    }

    /// Construct a database in memory. It is there for as long as any clone of
    /// this is.
    pub async fn memory() -> Result<Self> {
        let mut options = OpenOptions::new();
        options.uri();
        Self::open_with(options, in_memory()).await
    }

    /// Copy the database to one in memory, which nothing that is done to it
    /// leaves. This is to be followed by [`Self::within`].
    pub(crate) async fn copy(&self) -> Result<Self> {
        let (from, to) = (self.path.clone(), in_memory());

        let mut options = OpenOptions::new();
        options.uri();

        let path = to.clone();

        // It is only there for as long as something has it open.
        let held =
            run_blocking(move || copy_into(&from, &path).context(Message::CopyingDatabase)).await?;

        let copy = Self::open_with(options, to).await;
        drop(held);
        copy
    }

    async fn open_with(mut options: OpenOptions, path: PathBuf) -> Result<Self> {
        options
            .create()
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));

        let opened = Arc::from(path.as_path());

        let pool = run_blocking(move || {
            let schema = Schema::load()?;

            PoolBuilder::new(options, READERS)
                .with_write_setup(move |c| schema.apply(c))
                .open::<Read, Write>(&path)
                .with_context(|| Message::OpeningDatabase { path })
        })
        .await?;

        Ok(Self {
            pool: Arc::new(pool),
            paths: Paths::default(),
            path: opened,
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
            .await
            .context(Message::ReadingDatabase)?
            .context(Message::ReadingDatabase)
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
            .await
            .context(Message::WritingDatabase)?
            .context(Message::WritingDatabase)
    }

    /// Everything which is installed, ordered by name and then by when they
    /// were.
    pub(crate) async fn installs(&self) -> Result<Vec<Install>> {
        let rows = self
            .read(|r| r.installs.query()?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|row| {
                let owner = format!("{} {}", row.name, row.version);
                let config = Config::parse(&owner, &row.config)?;

                Ok(Install {
                    id: row.id,
                    name: row.name,
                    version: row.version,
                    active: row.active,
                    activated: row.activated,
                    url: self.paths.load_url(row.url),
                    sha256: row.sha256,
                    repo: config.get(config::REPO)?,
                    tag: config.get(config::TAG)?,
                    asset: config.get(config::ASSET)?,
                    through_current: config.is(config::THROUGH_CURRENT)?,
                })
            })
            .collect()
    }

    /// Every install of a package.
    pub(crate) async fn installs_of(&self, name: &str) -> Result<Vec<Install>> {
        let mut installs = self.installs().await?;
        installs.retain(|i| i.name == name);
        Ok(installs)
    }

    /// What was known about the files of an install the last time that something
    /// was done to all of them.
    pub(crate) async fn snapshot(&self, id: InstallId) -> Result<Snapshot> {
        let (config,) = self
            .read(move |r| r.install.bind((id,))?.next().transpose())
            .await?
            .with_context(|| Message::ReadingInstall { id })?;

        let config = Config::parse(&format!("the install {id}"), &config)?;

        let mut seen = config.get(config::SEEN)?.unwrap_or_default();
        self.paths.load_seen(&mut seen);

        Ok(Snapshot {
            at: config.get(config::UNPACKED_AT)?,
            seen,
        })
    }

    /// Replace what is known about the files of an install.
    pub(crate) async fn put_snapshot(&self, id: InstallId, mut snapshot: Snapshot) -> Result<()> {
        self.paths.store_seen(&mut snapshot.seen);

        self.write(move |w| w.configure_install(id, seen(&snapshot)))
            .await
    }

    /// What was unpacked for an install.
    pub(crate) async fn files(&self, id: InstallId) -> Result<Vec<FileRow>> {
        self.read(move |r| r.files.bind((id,))?.collect()).await
    }

    /// What was planned for an install to expose, which is not necessarily what
    /// it does.
    pub(crate) async fn links(&self, id: InstallId) -> Result<Vec<Link>> {
        let rows = self
            .read(move |r| r.links.bind((id,))?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|row| link(&row.area, row.dest, row.source, &row.kind))
            .collect()
    }

    /// What is exposed by an install, which is nothing unless it is active.
    pub(crate) async fn exposed(&self, id: InstallId) -> Result<Vec<Placed>> {
        let rows = self
            .read(move |r| r.exposed.bind((id,))?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|row| {
                Ok(Placed {
                    link: link(&row.area, row.dest, row.source, &row.kind)?,
                    path: self.paths.load(row.path)?,
                    checksum: row.checksum,
                })
            })
            .collect()
    }

    /// What has been decided about the entrypoints of a package, and about what
    /// is in it.
    pub(crate) async fn entrypoints(&self, name: &str) -> Result<Entrypoints> {
        let key = name.to_owned();

        let rows = self
            .read(move |r| r.entrypoints.bind((key,))?.collect::<Result<Vec<_>, _>>())
            .await?;

        let mut out = Entrypoints {
            classified: self
                .package(name)
                .await?
                .get(config::CLASSIFIED)?
                .unwrap_or_default(),
            ..Entrypoints::default()
        };

        let assets = self.assets().await?;

        for row in rows {
            let owner = format!("the entrypoint {} of {name}", row.name);
            let config = Config::parse(&owner, &row.config)?;
            let path = row.path.map(RelativePathBuf::from);

            let icon = match config.get(config::ICON)? {
                Some(id) => {
                    let asset = assets.iter().find(|asset| asset.id == id);
                    let context = || Message::IconNotAsset {
                        owner: owner.clone(),
                        id,
                    };
                    Some(asset.with_context(context)?.clone())
                }
                None => None,
            };

            let mut choices = Choices {
                kind: config.get(config::KIND)?,
                desktop: config.get(config::DESKTOP)?,
                title: config.get(config::TITLE)?,
                description: config.get(config::DESCRIPTION)?,
                icon,
                wine: config.get(config::WINE)?,
                prefix: config.get(config::PREFIX)?,
                capabilities: config.get(config::CAPABILITIES)?,
                env: config.get(config::ENV)?.unwrap_or_default(),
            };

            self.paths
                .load_choices(&mut choices)
                .with_context(|| Message::ReadingChoices {
                    owner: owner.clone(),
                })?;

            if row.explicit {
                out.explicit.push(Entrypoint {
                    path: path.with_context(|| Message::NoEntrypointPath {
                        owner: owner.clone(),
                    })?,
                    name: row.name,
                    choices,
                });
            } else if config.is(config::REMOVED)? {
                out.removed.insert(row.name);
            } else {
                let modified = Modified {
                    automatic: row.name,
                    name: config.get(config::RENAME)?,
                    path,
                    choices,
                };

                // All there is can be something that only a newer version knows
                // of.
                if !modified.is_unchanged() {
                    out.modified.push(modified);
                }
            }
        }

        Ok(out)
    }

    /// Everything that is stored about a package.
    async fn package(&self, name: &str) -> Result<Config> {
        let key = name.to_owned();

        let (config,) = self
            .read(move |r| r.package.bind((key,))?.next().transpose())
            .await?
            .with_context(|| Message::ReadingPackage {
                name: name.to_owned(),
            })?;

        Config::parse(name, &config)
    }

    /// What has been decided about a package.
    pub(crate) async fn policy(&self, name: &str) -> Result<Policy> {
        let config = self.package(name).await?;

        Ok(Policy {
            platform: config.get(config::PLATFORM)?,
            desktop: config.get(config::DESKTOP)?,
            asset: config.get(config::ASSET_PATTERN)?,
            release: config.get(config::RELEASE_PATTERN)?,
            stow: config.is(config::STOW)?,
            current: config.get(config::CURRENT)?.unwrap_or_default(),
        })
    }

    /// Assign an update source without changing the installed files. The `tag` is
    /// that of the install in use if there are several.
    ///
    /// Patterns are for how a repository names things, so those that there are
    /// only stay if it is the same one.
    pub(crate) async fn set_origin(
        &self,
        installs: Vec<Install>,
        repo: String,
        tag: Option<String>,
        asset: Option<String>,
    ) -> Result<()> {
        let tagged = installs.iter().position(|i| i.active).unwrap_or_default();

        self.write(move |w| {
            for (n, install) in installs.iter().enumerate() {
                let is_same = install
                    .repo
                    .as_ref()
                    .is_some_and(|before| before.eq_ignore_ascii_case(&repo));

                let tag = tag
                    .as_ref()
                    .filter(|_| n == tagged)
                    .or(install.tag.as_ref().filter(|_| is_same))
                    .unwrap_or(&install.version);

                w.configure_install(
                    install.id,
                    [config::REPO.set(Some(&repo)), config::TAG.set(Some(tag))],
                )?;

                if !is_same || asset.is_some() {
                    w.configure_package(
                        &install.name,
                        [config::ASSET_PATTERN.set(asset.as_ref())],
                    )?;
                }

                if !is_same {
                    w.configure_package(
                        &install.name,
                        [config::RELEASE_PATTERN.set(None::<&String>)],
                    )?;
                }
            }

            Ok(())
        })
        .await
    }

    /// Remember or clear the asset pattern for a package.
    pub(crate) async fn set_asset_pattern(
        &self,
        name: String,
        pattern: Option<String>,
    ) -> Result<()> {
        self.write(move |w| {
            w.configure_package(&name, [config::ASSET_PATTERN.set(pattern.as_ref())])
        })
        .await
    }

    /// Remember or clear the release tag pattern for a package.
    pub(crate) async fn set_release_pattern(
        &self,
        name: String,
        pattern: Option<String>,
    ) -> Result<()> {
        self.write(move |w| {
            w.configure_package(&name, [config::RELEASE_PATTERN.set(pattern.as_ref())])
        })
        .await
    }

    /// What has been decided about what is added or changed in a package.
    pub(crate) async fn rules(&self, name: &str) -> Result<Rules> {
        let config = self.package(name).await?;

        Ok(Rules {
            keep: config.get(config::KEEP)?.unwrap_or_default(),
            ignore: config.get(config::IGNORE)?.unwrap_or_default(),
        })
    }

    /// Replace what the user has decided about what is added or changed in a
    /// package.
    pub(crate) async fn decide(&self, name: String, rules: Rules) -> Result<()> {
        self.write(move |w| {
            w.configure_package(
                &name,
                [
                    config::KEEP.list(&rules.keep),
                    config::IGNORE.list(&rules.ignore),
                ],
            )
        })
        .await
    }

    /// The name and version of the install which exposes something at `path`.
    pub(crate) async fn owner(&self, path: String) -> Result<Option<(String, String)>> {
        let forms = self.paths.forms(&path);

        self.read(move |r| {
            for form in forms {
                if let Some(owner) = r.owner.bind((form,))?.next().transpose()? {
                    return Ok(Some(owner));
                }
            }

            Ok(None)
        })
        .await
    }

    /// Add an install which exposes what it does at the given paths, replacing
    /// that of the same version, and make it the active one of its package.
    pub(crate) async fn install(
        &self,
        mut install: NewInstall,
        placed: Vec<Placed>,
    ) -> Result<InstallId> {
        install.url = self.paths.store_url(&install.url);
        install.changes = self.paths.store_changes(install.changes)?;
        self.paths.store_seen(&mut install.snapshot.seen);
        let placed = self.paths.store_placed(placed);

        self.write(move |w| {
            let i = &install;

            let Policy {
                platform,
                desktop,
                asset,
                release,
                stow,
                current,
            } = &i.policy;

            w.configure_package(
                &i.name,
                [
                    config::PLATFORM.set(platform.as_ref()),
                    config::DESKTOP.set(desktop.as_ref()),
                    config::ASSET_PATTERN.set(asset.as_ref()),
                    config::RELEASE_PATTERN.set(release.as_ref()),
                    config::STOW.flag(*stow),
                    config::CURRENT.set(Some(current).filter(|how| **how != How::default())),
                ],
            )?;

            w.delete_install.execute((&i.name, &i.version))?;

            let id = id::unused(&mut w.install_taken)?;

            w.insert_install
                .execute((id, &i.name, &i.version, &i.url, &i.sha256))?;

            let settings = [
                config::STRATEGY.set(Some(&i.strategy.to_owned())),
                config::REPO.set(i.repo.as_ref()),
                config::TAG.set(i.tag.as_ref()),
                config::ASSET.set(i.asset.as_ref()),
            ];

            w.configure_install(id, settings.into_iter().chain(seen(&i.snapshot)))?;

            for file in &i.files {
                w.insert_file.execute((
                    id,
                    &file.path,
                    file.size,
                    file.executable,
                    &file.checksum,
                    &file.target,
                ))?;
            }

            for link in &i.links {
                w.insert_link.execute((
                    id,
                    link.area.as_str(),
                    link.dest.as_str(),
                    link.source.as_str(),
                    link.kind.as_str(),
                ))?;
            }

            let history = id::unused(&mut w.history_taken)?;
            w.insert_history
                .execute((history, &i.name, &i.version, &i.url))?;

            w.activate(&i.name, id, &placed, &i.changes)?;
            Ok(id)
        })
        .await
    }

    /// Make an install the active one of its package, which exposes what it
    /// does at the given paths. `snapshot` is what is known about its files, if
    /// that has changed.
    pub(crate) async fn activate(
        &self,
        name: String,
        id: InstallId,
        placed: Vec<Placed>,
        changes: Changes,
        mut snapshot: Option<Snapshot>,
    ) -> Result<()> {
        if let Some(snapshot) = &mut snapshot {
            self.paths.store_seen(&mut snapshot.seen);
        }

        let placed = self.paths.store_placed(placed);
        let changes = self.paths.store_changes(changes)?;

        self.write(move |w| {
            w.configure_install(id, snapshot.iter().flat_map(seen))?;
            w.activate(&name, id, &placed, &changes)
        })
        .await
    }

    /// Replace what is recorded about what the active install of a package
    /// exposes, without anything else being different.
    pub(crate) async fn correct(
        &self,
        name: String,
        id: InstallId,
        placed: Vec<Placed>,
    ) -> Result<()> {
        let placed = self.paths.store_placed(placed);

        self.write(move |w| {
            w.unplace.execute((name,))?;
            w.place_all(id, &placed)
        })
        .await
    }

    /// Rename a package, updating its exposed files and anything else that
    /// refers to it in a single transaction.
    pub(crate) async fn rename_package(&self, rename: PackageRename) -> Result<()> {
        let PackageRename {
            from,
            to,
            active,
            wines,
            default_wine,
            choices,
            dependents,
        } = rename;

        let default_wine = match default_wine {
            Some(wine) => {
                config::DEFAULT_WINE
                    .set(Some(&self.store_runner(wine)?))
                    .value
            }
            None => None,
        };

        let active = active.map(|(id, placed)| (id, self.paths.store_placed(placed)));

        let wines = wines
            .into_iter()
            .map(|(name, path)| Ok((name, self.paths.store(&path)?)))
            .collect::<Result<Vec<_>>>()?;

        let choices = choices
            .into_iter()
            .map(|choice| {
                let mut settings = Vec::new();

                if let Some(wine) = choice.wine {
                    let wine = self.store_runner(wine)?;
                    settings.push(config::WINE.set(Some(&wine)));
                }

                if let Some(prefix) = choice.prefix {
                    let stored = self.paths.store(&prefix)?;
                    settings.push(config::PREFIX.set(Some(&stored)));
                }

                Ok((choice.package, choice.explicit, choice.name, settings))
            })
            .collect::<Result<Vec<_>>>()?;

        let dependents = dependents
            .into_iter()
            .map(|(package, id, placed)| (package, id, self.paths.store_placed(placed)))
            .collect::<Vec<_>>();

        self.write(move |w| {
            w.create_package.execute((&to,))?;
            w.rename_package_config.execute((&to, &from))?;
            w.rename_installs.execute((&to, &from))?;
            w.rename_entrypoints.execute((&to, &from))?;
            w.rename_assets.execute((&to, &from))?;
            w.delete_package.execute((&from,))?;

            if let Some((id, placed)) = &active {
                w.unplace.execute((&to,))?;
                w.place_all(*id, placed)?;
            }

            for (name, path) in &wines {
                w.update_wine.execute((path, name))?;
            }

            if let Some(wine) = default_wine {
                let key = config::DEFAULT_WINE.set(None).key;
                w.put_config.execute((key, wine))?;
            }

            for (package, explicit, name, settings) in &choices {
                let id = w
                    .entrypoint_id
                    .bind((package, *explicit, name))?
                    .next()
                    .transpose()?;

                if let Some((id,)) = id {
                    for Setting { key, value } in settings {
                        if let Some(value) = value {
                            w.put_entrypoint_config.execute((id, key, value))?;
                        }
                    }
                }
            }

            for (package, id, placed) in &dependents {
                w.unplace.execute((package,))?;
                w.place_all(*id, placed)?;
            }

            Ok(())
        })
        .await
    }

    /// Forget about an install, and what was decided about the package if it
    /// was the only one of it.
    pub(crate) async fn delete_install(&self, name: String, version: String) -> Result<()> {
        self.write(move |w| {
            w.delete_install.execute((name, version))?;
            w.delete_packages.execute(())?;
            Ok(())
        })
        .await
    }

    /// Look up an archive in the cache.
    pub(crate) async fn archive(&self, url: String) -> Result<Option<ArchiveRow>> {
        let forms = self.paths.url_forms(&url);

        let row = self
            .read(move |r| {
                for form in forms {
                    if let Some(row) = r.archive.bind((form,))?.next().transpose()? {
                        return Ok(Some(row));
                    }
                }

                Ok(None)
            })
            .await?;

        Ok(row.map(|row| self.paths.load_archive(row)))
    }

    /// Every archive in the cache.
    pub(crate) async fn archives(&self) -> Result<Vec<ArchiveRow>> {
        let rows = self
            .read(|r| r.archives.query()?.collect::<Result<Vec<_>, _>>())
            .await?;

        let rows = rows.into_iter().map(|row| self.paths.load_archive(row));
        Ok(rows.collect())
    }

    /// Add an archive to the cache, replacing any from the same URL.
    pub(crate) async fn put_archive(&self, archive: ArchiveRow) -> Result<()> {
        let forms = self.paths.url_forms(&archive.url);
        let archive = self.paths.store_archive(archive);

        self.write(move |w| {
            for form in forms {
                w.delete_archive.execute((form,))?;
            }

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
        let forms = urls.iter().flat_map(|url| self.paths.url_forms(url));
        let forms = forms.collect::<Vec<_>>();

        self.write(move |w| {
            for url in &forms {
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

        let urls = rows.into_iter().map(|(url,)| self.paths.load_url(url));
        Ok(urls.collect())
    }

    /// The names and paths of every Wine and Proton that the user has added.
    pub(crate) async fn wines(&self) -> Result<Vec<(String, String)>> {
        let rows = self
            .read(|r| r.wines.query()?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|(name, path)| {
                let context = || Message::LookingForWine { name: name.clone() };
                let path = self.paths.load(path).with_context(context)?;
                Ok((name, path))
            })
            .collect()
    }

    /// Add a Wine or Proton, where neither the name nor the path is that of
    /// another one.
    pub(crate) async fn add_wine(&self, name: String, path: String) -> Result<()> {
        let forms = self.paths.forms(&path);
        let stored = self.paths.store(&path)?;

        self.write(move |w| {
            for form in forms {
                if let Some((true,)) = w.wine_taken.bind((form,))?.next().transpose()? {
                    return Err(Error::custom(format!("{path} has already been added")));
                }
            }

            w.insert_wine.execute((name, stored)).map(drop)
        })
        .await
    }

    /// Everything that the user has chosen or added, starting with what does not
    /// belong to a package.
    pub(crate) async fn assets(&self) -> Result<Vec<Asset>> {
        let rows = self
            .read(|r| r.assets.query()?.collect::<Result<Vec<_>, _>>())
            .await?;

        rows.into_iter()
            .map(|row| {
                let AssetRow {
                    id,
                    package,
                    kind,
                    name,
                    file,
                } = row;

                let (Some(known), Some(icon)) =
                    (assets::Kind::from_text(&kind), Icon::from_text(&file))
                else {
                    fail!(Message::UnknownAsset { name, kind, file });
                };

                let address = Address {
                    package,
                    kind: known,
                    name,
                };

                Ok(Asset {
                    id,
                    address,
                    file: icon,
                })
            })
            .collect()
    }

    /// Pick the identifier of an asset that is about to be added.
    pub(crate) fn asset_id() -> Result<AssetId> {
        id::fresh().context(Message::AddingAsset)
    }

    /// Add an asset, which no other one has the address of.
    pub(crate) async fn add_asset(&self, asset: Asset) -> Result<()> {
        self.write(move |w| w.add_asset(&asset)).await
    }

    /// Replace what an asset is called and what is in it.
    pub(crate) async fn update_asset(&self, asset: Asset) -> Result<()> {
        self.write(move |w| {
            let file = asset.file.to_string();
            w.update_asset
                .execute((asset.address.name, file, asset.id))
                .map(drop)
        })
        .await
    }

    /// Forget about an asset, and that it was chosen for anything.
    pub(crate) async fn delete_asset(&self, id: AssetId) -> Result<()> {
        self.write(move |w| {
            w.forget_icon.execute((id,))?;
            w.delete_asset.execute((id,)).map(drop)
        })
        .await
    }

    /// What is chosen for stuva as a whole.
    async fn config(&self) -> Result<Config> {
        let (config,) = self
            .read(|r| r.config.query()?.next().transpose())
            .await?
            .context(Message::ReadingStuvaConfig)?;

        Config::parse("stuva", &config)
    }

    /// Everything that can be chosen for stuva as a whole, as it is stored: by
    /// its key, with its value as JSON if it has been.
    pub(crate) async fn config_rows(&self) -> Result<BTreeMap<String, Option<String>>> {
        let chosen = self
            .read(|r| r.config_rows.query()?.collect::<Result<Vec<_>, _>>())
            .await?;

        let mut rows = config::STUVA
            .iter()
            .map(|key| ((*key).to_owned(), None))
            .collect::<BTreeMap<_, _>>();
        rows.extend(chosen.into_iter().map(|(key, value)| (key, Some(value))));
        Ok(rows)
    }

    /// Change what is chosen for stuva as a whole.
    async fn configure(&self, settings: Vec<Setting>) -> Result<()> {
        self.write(move |w| {
            for Setting { key, value } in settings {
                match value {
                    Some(value) => w.put_config.execute((key, value))?,
                    None => w.delete_config.execute((key,))?,
                };
            }

            Ok(())
        })
        .await
    }

    /// What to run programs for Windows with when nothing has been chosen for
    /// them, if anything.
    pub(crate) async fn default_wine(&self) -> Result<Option<Runner>> {
        let wine = self.config().await?.get(config::DEFAULT_WINE)?;

        wine.map(|wine| match wine {
            Runner::Path(path) => Ok(Runner::Path(self.paths.load(path)?)),
            other => Ok(other),
        })
        .transpose()
    }

    fn store_runner(&self, wine: Runner) -> Result<Runner> {
        Ok(match wine {
            Runner::Path(path) => Runner::Path(self.paths.store(&path)?),
            other => other,
        })
    }

    /// Choose what to run programs for Windows with when nothing has been
    /// chosen for them, or go back to what is found with `None`.
    pub(crate) async fn set_default_wine(&self, wine: Option<Runner>) -> Result<()> {
        let wine = wine.map(|wine| self.store_runner(wine)).transpose()?;

        self.configure(vec![config::DEFAULT_WINE.set(wine.as_ref())])
            .await
    }

    /// Forget about a Wine or Proton.
    pub(crate) async fn delete_wine(&self, name: String) -> Result<()> {
        self.write(move |w| w.delete_wine.execute((name,)).map(drop))
            .await
    }
}

/// Copy a database to one which is made by this, and only is there for as long
/// as something has it open.
fn copy_into(from: &Path, to: &Path) -> Result<Connection, Error> {
    let mut create = OpenOptions::new();
    create.uri().read_write().create();
    let held = create.open(to)?;

    let mut options = OpenOptions::new();
    options
        .uri()
        .read_only()
        .busy_timeout(Duration::from_secs(10));

    let to = to
        .to_str()
        .ok_or_else(|| Error::custom("the name is not valid unicode"))?;

    let from = options.open(from)?;
    let mut copy = from.prepare("VACUUM INTO ?")?;
    copy.execute((to,))?;
    Ok(held)
}

fn link(area: &str, dest: String, source: String, kind: &str) -> Result<Link> {
    let (Some(area), Some(kind)) = (Area::from_text(area), LinkKind::from_text(kind)) else {
        fail!(Message::UnknownLink {
            area: area.to_owned(),
            kind: kind.to_owned()
        });
    };

    Ok(Link {
        area,
        dest: RelativePathBuf::from(dest),
        source: RelativePathBuf::from(source),
        kind,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use relative_path::RelativePathBuf;
    use sqll::{Connection, Migrations};
    use terrarium::Capabilities;

    use super::{ArchiveRow, Changes, Db, FileRow, NewInstall, Placed, Policy, Schema};
    use crate::assets::{Address, Asset};
    use crate::classify::Kind as Class;
    use crate::classify::chosen::{Classification, Classified};
    use crate::current::{How, Snapshot};
    use crate::dirs::Dirs;
    use crate::entry::{Choices, Entrypoint, Entrypoints, Kind, Modified};
    use crate::icon::Icon;
    use crate::platform::Platform;
    use crate::strategy::{Area, Link, LinkKind};
    use crate::system::Env;
    use crate::wine::Runner;

    fn install(name: &str, version: &str) -> NewInstall {
        NewInstall {
            name: name.to_owned(),
            version: version.to_owned(),
            strategy: "flat",
            url: format!("https://example.com/{name}-{version}.tar.gz"),
            sha256: [1; 32],
            repo: None,
            tag: None,
            asset: None,
            policy: Policy::default(),
            snapshot: Snapshot::default(),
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
            changes: Changes::default(),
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
    async fn installs() {
        let db = Db::memory().await.unwrap();

        let a1 = db.install(install("a", "1"), vec![]).await.unwrap();
        let a2 = db.install(install("a", "2"), vec![]).await.unwrap();
        assert_eq!(db.files(a1).await.unwrap(), install("a", "1").files);

        let path = || String::from("/bin/a");
        let placed = || Placed {
            link: link(),
            path: path(),
            checksum: None,
        };
        let activate = |id| {
            db.activate(
                String::from("a"),
                id,
                vec![placed()],
                Changes::default(),
                None,
            )
        };

        activate(a1).await.unwrap();
        assert_eq!(db.owner(path()).await.unwrap().unwrap().1, "1");

        activate(a2).await.unwrap();
        assert_eq!(db.owner(path()).await.unwrap().unwrap().1, "2");
        assert!(db.exposed(a1).await.unwrap().is_empty());
        assert_eq!(db.exposed(a2).await.unwrap(), [placed()]);
        assert_eq!(db.links(a1).await.unwrap(), [link()]);

        let versions = db.installs_of("a").await.unwrap();
        assert_eq!(
            versions.iter().map(|i| i.active).collect::<Vec<_>>(),
            [false, true]
        );

        // Replaces that of the same version, along with everything that belongs
        // to it.
        let again = db.install(install("a", "2"), vec![]).await.unwrap();
        assert_eq!(db.installs_of("a").await.unwrap().len(), 2);
        assert_eq!(db.owner(path()).await.unwrap(), None);
        assert_eq!(db.files(again).await.unwrap().len(), 2);

        db.delete_install(String::from("a"), String::from("2"))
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
            asset: Some(String::from("a-*-zipapp.tar")),
            release: Some(String::from("v*")),
            stow: true,
            current: How::Symlink,
        };

        for version in ["1", "2"] {
            let install = NewInstall {
                policy: policy.clone(),
                ..install("a", version)
            };
            db.install(install, vec![]).await.unwrap();
        }

        db.install(install("b", "1"), vec![]).await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), policy);
        assert_eq!(db.policy("b").await.unwrap(), Policy::default());

        // Kept for as long as there is any install left.
        let delete = |version: &str| db.delete_install(String::from("a"), version.to_owned());
        delete("1").await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), policy);
        delete("2").await.unwrap();
        assert_eq!(db.policy("a").await.unwrap(), Policy::default());
    }

    fn asset(uri: &str) -> Asset {
        Asset {
            id: Db::asset_id().unwrap(),
            address: Address::parse(uri).unwrap(),
            file: Icon::from_text("00112233445566778899aabbccddeeff.svg").unwrap(),
        }
    }

    #[tokio::test]
    async fn assets() {
        let db = Db::memory().await.unwrap();

        for name in ["a", "icon"] {
            db.install(install(name, "1"), vec![]).await.unwrap();
        }

        // The same name by itself, and in two packages.
        let uris = [
            "stuva://asset/icon/b",
            "stuva://asset/icon/c",
            "stuva://asset/a/icon/b",
            "stuva://asset/icon/icon/b",
        ];
        let assets = uris.map(asset);

        for asset in assets.iter().rev() {
            db.add_asset(asset.clone()).await.unwrap();
        }

        assert_eq!(db.assets().await.unwrap(), assets);

        for uri in uris {
            assert!(db.add_asset(asset(uri)).await.is_err(), "{uri}");
        }

        // One that is used, which is forgotten along with it.
        let [global, other, own, _] = assets;
        let entry = |name: &str, asset: &Asset| Entrypoint {
            name: name.to_owned(),
            path: RelativePathBuf::from("x"),
            choices: Choices {
                title: Some(String::from("t")),
                icon: Some(asset.clone()),
                ..Choices::default()
            },
        };
        let changes = Changes {
            add: vec![entry("x", &global), entry("y", &own)],
            ..Changes::default()
        };
        let id = db.installs_of("a").await.unwrap()[0].id;
        db.activate(String::from("a"), id, vec![], changes, None)
            .await
            .unwrap();

        let icons = || async {
            let entrypoints = db.entrypoints("a").await.unwrap();
            let icons = entrypoints.explicit.into_iter();
            let icons = icons.map(|e| e.choices.icon.map(|icon| icon.to_string()));
            icons.collect::<Vec<_>>()
        };

        let renamed = Asset {
            address: Address::parse("stuva://asset/icon/z").unwrap(),
            ..global.clone()
        };
        db.update_asset(renamed.clone()).await.unwrap();
        assert_eq!(
            icons().await,
            [Some(renamed.to_string()), Some(own.to_string())]
        );

        let taken = Asset {
            address: other.address.clone(),
            ..global.clone()
        };
        assert!(db.update_asset(taken).await.is_err());

        db.delete_asset(global.id).await.unwrap();
        assert_eq!(icons().await, [None, Some(own.to_string())]);

        // Those of a package go along with it.
        db.delete_install(String::from("a"), String::from("1"))
            .await
            .unwrap();
        let left = db.assets().await.unwrap();
        let left = left.iter().map(|asset| asset.to_string());
        assert_eq!(left.collect::<Vec<_>>(), [uris[1], uris[3]]);
    }

    #[tokio::test]
    async fn migrates_icons() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let c = earlier(&path, 6);
        let [a, b] = ["00", "11"].map(|byte| format!("{}.svg", byte.repeat(16)));

        c.execute(format!(
            r#"INSERT INTO packages VALUES ('a'), ('b');
               INSERT INTO installs (id, package, version, sequence, url, sha256, installed_at)
               VALUES (1, 'a', '1', 1, 'u', zeroblob(32), 0), (2, 'b', '1', 2, 'u', zeroblob(32), 0);
               INSERT INTO entrypoints
               VALUES (1, 'a', 1, 'x', 'a'), (2, 'a', 0, 'x', NULL), (3, 'a', 1, 'z', 'a'), (4, 'b', 1, 'x', 'a');
               INSERT INTO entrypoint_config
               VALUES (1, 'icon', '"{a}"'), (2, 'icon', '"{b}"'), (3, 'icon', '"{a}"'), (3, 'title', '"z"'), (4, 'icon', '"{b}"');"#
        ))
        .unwrap();
        drop(c);

        let db = Db::open(&path).await.unwrap();
        let mut found = Vec::new();

        for package in ["a", "b"] {
            let entrypoints = db.entrypoints(package).await.unwrap();

            for (name, choices) in entrypoints.choices() {
                let icon = choices.icon.as_ref().unwrap();
                found.push(format!("{package} {name} {icon} {}", icon.file));
            }
        }

        assert_eq!(
            found,
            [
                format!("a x stuva://asset/a/icon/icon {a}"),
                format!("a z stuva://asset/a/icon/icon {a}"),
                format!("a x stuva://asset/a/icon/icon-2 {b}"),
                format!("b x stuva://asset/b/icon/icon {b}"),
            ]
        );
        assert_eq!(db.assets().await.unwrap().len(), 3);
    }

    /// What a recipe did for a package is up to the user from now on.
    #[tokio::test]
    async fn migrates_recipes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let c = earlier(&path, 7);

        c.execute(
            r#"INSERT INTO packages VALUES ('kept'), ('larp'), ('plain'), ('stowed');
               INSERT INTO installs (id, package, version, active, sequence, url, sha256, installed_at)
               VALUES (1, 'kept', '1', 1, 1, 'u', zeroblob(32), 0), (2, 'larp', '1.0', 1, 2, 'u', zeroblob(32), 0),
                      (3, 'plain', '1', 1, 3, 'u', zeroblob(32), 0), (4, 'stowed', '1', 1, 4, 'u', zeroblob(32), 0);
               INSERT INTO install_config
               VALUES (1, 'strategy', '"flat"'), (2, 'strategy', '"recipe"'), (2, 'asset', '"larp-v1.0-FULL.zip"'), (2, 'wine_prefix', 'true'),
                      (3, 'strategy', '"flat"'), (4, 'strategy', '"recipe"'), (4, 'wine_prefix', 'true');
               INSERT INTO package_config
               VALUES ('kept', 'keep', '["z", "mods"]'), ('kept', 'ignore', '["Cache", "logs"]'),
                      ('kept', 'recipe_keep', '["*.ini", "mods", "cache", "logs/a", "data"]'), ('kept', 'advice', '"x"'),
                      ('larp', 'recipe', '"wine-scripts"'), ('stowed', 'stow', 'true'), ('stowed', 'recipe_keep', '["a"]');
               INSERT INTO entrypoints
               VALUES (1, 'larp', 0, 'larp-setup', NULL), (2, 'larp', 0, 'larp-gone', NULL), (3, 'larp', 1, 'build', 'linux/build.sh'),
                      (4, 'larp', 1, 'tool', 'tool'), (5, 'stowed', 1, 'run', 'run.sh');
               INSERT INTO entrypoint_config
               VALUES (1, 'rename', '"setup"'), (1, 'prefix', '"/p"'), (2, 'removed', 'true'), (4, 'title', '"T"');
               INSERT INTO exposed (path, install_id, area, dest, source, kind)
               VALUES ('a', 2, 'bin', 'larp', 'linux/run.sh', 'wine-wrapper'), ('b', 2, 'bin', 'setup', 'linux/setup.sh', 'wine-wrapper'),
                      ('c', 2, 'bin', 'build', 'linux/build.sh', 'wine-wrapper'), ('d', 2, 'bin', 'tool', 'tool', 'symlink'),
                      ('e', 2, 'data', 'man/man1/a.1', 'a.1', 'symlink'), ('f', 4, 'bin', 'run', 'run.sh', 'wine-wrapper'),
                      ('g', 3, 'bin', 'plain', 'plain', 'symlink');"#,
        )
        .unwrap();
        drop(c);

        let db = Db::open(&path).await.unwrap();

        let rules = db.rules("kept").await.unwrap();
        assert_eq!(rules.keep, ["z", "mods", "*.ini", "data"]);
        assert_eq!(rules.ignore, ["Cache", "logs"]);
        assert_eq!(db.rules("stowed").await.unwrap().keep, ["a"]);

        for (name, stow, asset) in [
            ("kept", false, None),
            ("larp", true, Some("larp-v*-FULL.zip")),
            ("plain", false, None),
            ("stowed", true, None),
        ] {
            let policy = db.policy(name).await.unwrap();
            assert_eq!(
                (policy.stow, policy.asset.as_deref()),
                (stow, asset),
                "{name}"
            );
        }

        let mut found = Vec::new();

        for name in ["kept", "larp", "plain", "stowed"] {
            let Entrypoints {
                explicit,
                modified,
                removed,
                ..
            } = db.entrypoints(name).await.unwrap();
            assert!(modified.is_empty() && removed.is_empty(), "{name}");

            for Entrypoint {
                name,
                path,
                choices,
            } in explicit
            {
                let kind = choices.kind.map_or("-", Kind::as_str);
                let prefix = choices.prefix.unwrap_or_default();
                found.push(format!("{name} {path} {kind} {prefix}").trim().to_owned());
            }
        }

        assert_eq!(
            found,
            [
                "build linux/build.sh wine-script",
                "larp linux/run.sh wine-script",
                "setup linux/setup.sh wine-script /p",
                "tool tool -",
                "run run.sh wine-script",
            ]
        );

        let c = Connection::open(&path).unwrap();
        let left = "SELECT key FROM package_config WHERE key IN ('recipe', 'recipe_keep', 'advice')
                    UNION ALL SELECT key FROM install_config WHERE key = 'wine_prefix'";
        assert!(rows(&c, left).is_empty());
    }

    #[tokio::test]
    async fn entrypoints() {
        let db = Db::memory().await.unwrap();

        let icon = asset("stuva://asset/icon/logo");
        db.add_asset(icon.clone()).await.unwrap();

        let entry = |name: &str, kind| Entrypoint {
            name: name.to_owned(),
            path: RelativePathBuf::from("x/y"),
            choices: Choices {
                kind,
                desktop: kind.map(|_| true),
                title: kind.map(|_| String::from("C \n%")),
                description: kind.map(|_| String::from("D \n%")),
                icon: kind.map(|_| icon.clone()),
                wine: kind.and_then(|_| Runner::from_text("/a 'b/proton")),
                prefix: kind.map(|_| String::from("/c d")),
                capabilities: kind.map(|_| Capabilities::parse(["cap_bpf", "cap_chown"]).unwrap()),
                env: kind
                    .map(|_| {
                        BTreeMap::from([
                            (String::from("EMPTY"), String::new()),
                            (String::from("FOO"), String::from("bar 'baz'")),
                        ])
                    })
                    .unwrap_or_default(),
            },
        };

        let modified = |automatic: &str, name: Option<&str>| Modified {
            name: name.map(str::to_owned),
            path: name.map(|_| RelativePathBuf::from("z")),
            choices: entry("", name.map(|_| Kind::Script)).choices,
            ..Modified::new(automatic)
        };

        let install = |name, version, changes| {
            let install = NewInstall {
                changes,
                ..install(name, version)
            };
            db.install(install, vec![])
        };

        let add = |entry| Changes {
            add: vec![entry],
            ..Changes::default()
        };

        install("a", "1", add(entry("b", None))).await.unwrap();
        install("b", "1", add(entry("b", None))).await.unwrap();

        let mut classified = Classified::default();

        for (path, kind, priority) in [("x/*", Class::Icon, Some(7)), ("y", Class::None, None)] {
            classified.insert(Classification {
                path: path.to_owned(),
                kind,
                priority,
            });
        }

        let changes = Changes {
            remove: Some(String::from("d")),
            modify: Some(modified("e", Some("f"))),
            classified: Some(classified.clone()),
            ..add(entry("c", Some(Kind::Wine)))
        };
        let mut applied = db.entrypoints("a").await.unwrap();
        changes.apply(&mut applied);
        let a2 = install("a", "2", changes).await.unwrap();
        assert_eq!(db.entrypoints("a").await.unwrap(), applied);

        let mut expected = Entrypoints {
            explicit: vec![entry("b", None), entry("c", Some(Kind::Wine))],
            modified: vec![modified("e", Some("f"))],
            removed: [String::from("d")].into(),
            classified,
        };
        assert_eq!(db.entrypoints("a").await.unwrap(), expected);

        let changes = Changes {
            forget: vec![String::from("b")],
            rename: Some((String::from("c"), String::from("g"))),
            add: vec![entry("g", None)],
            reset: vec![String::from("d")],
            modify: Some(modified("d", Some("h"))),
            ..Changes::default()
        };
        changes.apply(&mut applied);
        db.activate(String::from("a"), a2, vec![], changes, None)
            .await
            .unwrap();
        expected.explicit = vec![entry("g", None)];
        expected.removed.clear();
        expected.modified.insert(0, modified("d", Some("h")));
        assert_eq!(db.entrypoints("a").await.unwrap(), expected);
        assert_eq!(applied, expected);

        // Nothing is left of it once it is like it was.
        let changes = Changes {
            modify: Some(modified("d", None)),
            classified: Some(Classified::default()),
            ..Changes::default()
        };
        changes.apply(&mut applied);
        db.activate(String::from("a"), a2, vec![], changes, None)
            .await
            .unwrap();
        expected.modified.remove(0);
        expected.classified = Classified::default();
        assert_eq!(applied, expected);

        // Kept for as long as there is any install left.
        let delete = |version: &str| db.delete_install(String::from("a"), version.to_owned());
        delete("2").await.unwrap();
        assert_eq!(db.entrypoints("a").await.unwrap(), expected);
        delete("1").await.unwrap();
        assert_eq!(db.entrypoints("a").await.unwrap(), Entrypoints::default());
        assert_eq!(db.entrypoints("b").await.unwrap().explicit.len(), 1);
    }

    /// Make a database like a released version of stuva did, which has the first
    /// `migrations`.
    fn earlier(path: &Path, migrations: usize) -> Connection {
        let c = Connection::open(path).unwrap();
        let schema = Schema::load().unwrap();
        let all = schema.migrations.iter().map(|(id, sql)| (id, sql));
        Migrations::new().run(&c, all.take(migrations)).unwrap();
        c
    }

    /// The rows of a query which has one column of text.
    fn rows(c: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = c.prepare(sql).unwrap();
        let mut out = Vec::new();

        while let Some(row) = stmt.next::<String>().unwrap() {
            out.push(row);
        }

        out
    }

    /// Everything about the schema of a database, other than how it is written.
    fn schema(c: &Connection) -> Vec<String> {
        let mut out = rows(
            c,
            "SELECT json_array('column', t.name, t.wr, t.strict, c.cid, c.name, c.type, c.\"notnull\", c.dflt_value, c.pk, c.hidden)
             FROM pragma_table_list AS t, pragma_table_xinfo(t.name) AS c
             WHERE t.schema = 'main' AND t.name NOT LIKE 'sqlite_%'
             UNION ALL
             SELECT json_array('reference', t.name, r.\"table\", r.\"from\", r.\"to\", r.on_update, r.on_delete)
             FROM pragma_table_list AS t, pragma_foreign_key_list(t.name) AS r
             UNION ALL
             SELECT json_array('index', t.name, i.name, i.\"unique\", i.origin, i.partial, x.seqno, x.name, x.\"desc\", x.coll, x.key)
             FROM pragma_table_list AS t, pragma_index_list(t.name) AS i, pragma_index_xinfo(i.name) AS x
             WHERE t.schema = 'main' AND t.name NOT LIKE 'sqlite_%'
             UNION ALL
             SELECT json_array('object', type, name, tbl_name) FROM sqlite_schema
             ORDER BY 1",
        );

        // There is nothing else that tells about these.
        let sql = "SELECT tbl_name || char(10) || sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name";

        for text in rows(c, sql) {
            let text = text
                .lines()
                .map(|line| line.split("--").next().unwrap())
                .collect::<String>()
                .split_whitespace()
                .collect::<String>();

            let checks = text.split("CHECK(").skip(1).map(|rest| {
                let mut depth = 1;
                let end = rest.find(|c| {
                    depth += i32::from(c == '(') - i32::from(c == ')');
                    depth == 0
                });
                rest.get(..end.unwrap()).unwrap()
            });

            let table = text.split("CREATE").next().unwrap();
            out.extend(checks.map(|check| format!("check {table} {check}")));
            let partial = text.split_once("WHERE").map(|(_, rest)| rest);
            out.extend(partial.map(|partial| format!("partial {table} {partial}")));
        }

        out
    }

    #[test]
    fn schema_is_what_migrations_lead_to() {
        let schemas = [true, false].map(|fresh| {
            let c = Connection::open_in_memory().unwrap();
            c.execute("PRAGMA foreign_keys = ON").unwrap();
            let mut schema = Schema::load().unwrap();
            let ids = schema.migrations.iter().map(|(id, _)| id.clone());
            let ids = ids.collect::<Vec<_>>();
            assert_eq!(ids[..2], ["0001_init", "0002_activated"]);

            if !fresh {
                let first = schema.migrations.remove(0);
                Migrations::new().run(&c, [first]).unwrap();
            }

            schema.apply(&c).unwrap();
            assert_eq!(rows(&c, "SELECT id FROM migrations ORDER BY id"), ids);
            self::schema(&c)
        });

        let [fresh, migrated] = schemas;
        assert_eq!(fresh, migrated);

        for expected in [
            "check entrypoints explicit=0ORpathISNOTNULL",
            "partial installs active=1",
        ] {
            assert!(fresh.iter().any(|line| line == expected), "{fresh:#?}");
        }
    }

    #[test]
    fn every_table_is_strict_and_without_rowid() {
        let c = Connection::open_in_memory().unwrap();
        Schema::load().unwrap().apply(&c).unwrap();

        // The other one belongs to what runs the migrations.
        for sql in [
            "SELECT name FROM pragma_table_list WHERE strict = 0 AND name NOT LIKE 'sqlite_%'",
            "SELECT name FROM pragma_table_list WHERE wr = 0 AND name NOT LIKE 'sqlite_%'",
        ] {
            assert_eq!(rows(&c, sql), ["migrations"]);
        }
    }

    /// Everything in a database, without the identifiers but with what they are
    /// used for: what refers to what, and the order of things. `migrated` is
    /// whether it has the tables there are now, or those before them.
    fn contents(c: &Connection, migrated: bool) -> Vec<String> {
        let [packages, package_config, package] = match migrated {
            true => ["packages", "package_config", "package"],
            false => ["projects", "project_config", "project"],
        };

        let [installs, install_config, install_id] = match migrated {
            true => ["installs", "install_config", "install_id"],
            false => ["packages", "package_config", "package_id"],
        };

        // It is in a directory which is called the same as its area.
        let placed = match migrated {
            true => "path",
            false => "'stuva:/' || path",
        };

        let [history, name, order] = match migrated {
            true => ["history", "package", "sequence"],
            false => ["installations", "name", "id"],
        };

        assert_eq!(
            rows(c, "SELECT \"table\" FROM pragma_foreign_key_check"),
            [""; 0]
        );

        let of = format!("JOIN {installs} AS i ON i.id = t.{install_id}");

        rows(
            c,
            &format!(
                "SELECT json_array('package', name) FROM {packages}
                 UNION ALL
                 SELECT json_array('package config', {package}, key, value) FROM {package_config}
                 UNION ALL
                 SELECT json_array('install', {name}, version, {order}, active, activated, url, hex(sha256), installed_at) FROM {installs}
                 UNION ALL
                 SELECT json_array('install config', i.{name}, i.version, key, value) FROM {install_config} AS t {of}
                 UNION ALL
                 SELECT json_array('file', i.{name}, i.version, path, size, executable, hex(checksum), target) FROM files AS t {of}
                 UNION ALL
                 SELECT json_array('link', i.{name}, i.version, area, dest, source, kind) FROM links AS t {of}
                 UNION ALL
                 SELECT json_array('exposed', i.{name}, i.version, {placed}, area, dest, source, kind, hex(checksum)) FROM exposed AS t {of}
                 UNION ALL
                 SELECT json_array('entrypoint', {package}, explicit, name, path) FROM entrypoints
                 UNION ALL
                 SELECT json_array('entrypoint config', e.{package}, e.explicit, e.name, key, value) FROM entrypoint_config JOIN entrypoints AS e ON e.id = entrypoint_id
                 UNION ALL
                 SELECT json_array('archive', url, file, name, final_url, size, hex(sha256), etag, last_modified) FROM archives
                 UNION ALL
                 SELECT json_array('history', {order}, {name}, version, url, installed_at) FROM {history}
                 ORDER BY 1"
            ),
        )
    }

    /// Make a database with something in every table, the way they were before
    /// identifiers were random.
    fn numbered(path: &Path) -> Connection {
        let c = earlier(path, 3);

        // The order is not that of the names or versions, and everything was
        // installed within the same second.
        c.execute(
            r#"INSERT INTO projects VALUES ('a'), ('b');
               INSERT INTO project_config VALUES ('a', 'stow', 'true'), ('a', 'later', '{"x": [1]}'), ('b', 'keep', '["s.ini"]');
               INSERT INTO packages (id, name, version, active, activated, url, sha256, installed_at)
               VALUES (2, 'b', '1', 1, 9, 'u1', randomblob(32), 10),
                      (3, 'a', '3', 0, 4, 'u2', randomblob(32), 10),
                      (5, 'a', '1', 1, 8, 'u3', randomblob(32), 10),
                      (9, 'a', '2', 0, 7, 'u4', randomblob(32), 10);
               INSERT INTO package_config
               VALUES (2, 'strategy', '"flat"'), (3, 'strategy', '"lone"'), (3, 'later', 'null'), (5, 'repo', '"o/a"'), (9, 'tag', '"v2"');
               INSERT INTO files
               VALUES (2, 'a', 1, 1, x'05', NULL), (3, 'a', 2, 1, x'06', NULL), (5, 'a', 3, 0, x'07', NULL), (5, 'b', 0, 0, NULL, 'a'), (9, 'a', 4, 0, x'08', NULL);
               INSERT INTO links
               VALUES (2, 'bin', 'b', 'a', 'symlink'), (3, 'bin', 'a', 'a', 'symlink'), (5, 'bin', 'a', 'a', 'wrapper'), (9, 'bin', 'a', 'a', 'symlink');
               INSERT INTO exposed
               VALUES ('/bin/b', 2, 'bin', 'b', 'a', 'symlink', NULL), ('/bin/a', 5, 'bin', 'a', 'a', 'wrapper', x'09');
               INSERT INTO entrypoints
               VALUES (1, 'a', 1, 'x', 'a'), (2, 'b', 1, 'x', 'a'), (3, 'a', 0, 'x', NULL), (5, 'a', 0, 'w', 'b');
               INSERT INTO entrypoint_config
               VALUES (1, 'title', '"one"'), (2, 'title', '"two"'), (3, 'removed', 'true'), (5, 'title', '"five"'), (5, 'later', '1');
               INSERT INTO archives VALUES ('u3', 'f', 'n', 'u', 1, x'03', 'e', NULL);
               INSERT INTO installations (id, name, version, url, installed_at)
               VALUES (1, 'c', '1', 'u9', 10), (2, 'a', '2', 'u4', 10), (4, 'b', '1', 'u1', 10), (7, 'c', '2', 'u8', 10)"#,
        )
        .unwrap();

        c
    }

    #[tokio::test]
    async fn migrates_to_random_identifiers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = numbered(&path);
        let before = contents(&c, false);
        assert_eq!(before.len(), 39, "{before:#?}");
        drop(c);

        // Opening it again changes nothing.
        let mut ids = Vec::new();

        for _ in 0..2 {
            let db = Db::open(&path).await.unwrap();
            let c = Connection::open(&path).unwrap();
            assert_eq!(contents(&c, true), before);

            let installs = db.installs().await.unwrap();
            let found = installs.iter().map(|i| (&*i.name, &*i.version));
            assert_eq!(
                found.collect::<Vec<_>>(),
                [("a", "3"), ("a", "1"), ("a", "2"), ("b", "1")]
            );

            let found = installs.into_iter().map(|i| i.id).collect::<Vec<_>>();
            assert!(ids.is_empty() || ids == found);
            ids = found;
        }

        for table in ["installs", "entrypoints", "history"] {
            let c = Connection::open(&path).unwrap();
            let small = format!("SELECT CAST(id AS TEXT) FROM {table} WHERE id BETWEEN 0 AND 100");
            assert_eq!(rows(&c, &small), [""; 0], "{table}");
        }

        let db = Db::open(&path).await.unwrap();
        assert_eq!(db.retained(0).await.unwrap(), ["u1", "u2", "u3", "u4"]);
        assert_eq!(
            db.retained(1).await.unwrap(),
            ["u1", "u2", "u3", "u4", "u8"]
        );
        assert_eq!(db.retained(3).await.unwrap().len(), 5);
        assert_eq!(db.retained(4).await.unwrap().len(), 6);

        // What is added comes after what was there.
        db.install(install("a", "0"), vec![]).await.unwrap();
        let installs = db.installs_of("a").await.unwrap();
        let versions = installs.iter().map(|i| &*i.version).collect::<Vec<_>>();
        assert_eq!(versions, ["3", "1", "2", "0"]);
        assert_eq!(recent(&db).await, ["0", "1", "2", "3"]);
        let newest = install("a", "0").url;
        assert!(db.retained(1).await.unwrap().contains(&newest));
        assert_eq!(db.retained(1).await.unwrap().len(), 5);

        // What belongs to an install goes along with it, and the rest once there
        // is none left.
        let c = Connection::open(&path).unwrap();
        let about = |what: &str| {
            let mut rows = contents(&c, true);
            rows.retain(|row| row.contains(what) && !row.contains(r#"["history""#));
            rows.len()
        };

        // Nothing of it is exposed since the other one was installed.
        assert_eq!(about(r#""a","1""#), 5);

        for version in ["1", "2", "3"] {
            db.delete_install(String::from("a"), version.to_owned())
                .await
                .unwrap();
            assert_eq!(about(&format!(r#""a","{version}""#)), 0);
        }

        assert_eq!(about(r#"["entrypoint config","a""#), 4);
        db.delete_install(String::from("a"), String::from("0"))
            .await
            .unwrap();

        let mut left = contents(&c, true);
        left.retain(|row| !row.contains(r#"["history""#));
        let mut expected = before;
        expected.retain(|row| {
            let (_, owner) = row.split_once(',').unwrap();
            owner.starts_with(r#""b""#) || row.contains(r#"["archive""#)
        });
        assert_eq!(left, expected);

        // This one still is exposed.
        db.delete_install(String::from("b"), String::from("1"))
            .await
            .unwrap();
        assert_eq!(about(""), 1);
        assert_eq!(about(r#"["archive""#), 1);
    }

    /// This migration is the one which moves the most around, so make sure that
    /// nothing happens to a database unless it gets to finish.
    #[test]
    fn migrates_everything_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = numbered(&path);
        c.execute("PRAGMA journal_mode = WAL").unwrap();
        // Has changes written before they are committed.
        c.execute("PRAGMA cache_size = 1").unwrap();

        let dump = |c: &Connection| {
            let mut out = contents(c, false);
            out.extend(schema(c));
            out.extend(rows(c, "SELECT id FROM migrations ORDER BY id"));
            out
        };

        let before = dump(&c);
        let (_, sql) = &Schema::load().unwrap().migrations[3];
        let ends = sql.match_indices(";\n").map(|(at, _)| at + 1);
        let ends = ends.collect::<Vec<_>>();
        assert_eq!(ends.len(), 26);

        for end in [0].into_iter().chain(ends) {
            let (part, _) = sql.split_at(end);

            let mut failing = Schema::load().unwrap();
            failing.migrations[3].1 = format!("{part}\nINSERT INTO nowhere VALUES (1);");
            let error = failing.apply(&c).unwrap_err().to_string();
            assert!(error.contains("nowhere"), "{error}");
            assert_eq!(dump(&c), before, "{part}");

            // What is on disk while it runs is what is left if it is killed.
            c.execute("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE")
                .unwrap();
            c.execute(part).unwrap();
            let copy = dir.path().join(format!("{end}.db"));

            for suffix in ["", "-wal"] {
                let [from, to] = [&path, &copy].map(|path| format!("{}{suffix}", path.display()));
                std::fs::copy(from, to).unwrap();
            }

            c.execute("ROLLBACK").unwrap();
            let killed = Connection::open(&copy).unwrap();
            assert_eq!(dump(&killed), before, "{part}");

            Schema::load().unwrap().apply(&killed).unwrap();
            assert_eq!(contents(&killed, true), contents(&c, false), "{part}");
        }
    }

    #[tokio::test]
    async fn migrates_what_was_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = earlier(&path, 2);
        c.execute(
            "INSERT INTO packages (id, name, version, active, activated, strategy, url, sha256, repo, tag, asset, installed_at)
             VALUES (3, 'a', '2', 0, 4, 'flat', 'u1', zeroblob(32), 'o/a', 'v2', 'a \"2\" å.zip', 10),
                    (5, 'a', '1', 1, 7, 'prefix', 'u2', zeroblob(32), 'o/a', 'v1', NULL, 11),
                    (6, 'b', '1', 1, 6, 'lone', 'u3', zeroblob(32), NULL, NULL, NULL, 12);
             INSERT INTO files (package_id, path, size, executable, checksum, target)
             VALUES (3, 'a', 1, 1, zeroblob(16), NULL), (5, 'a', 1, 1, zeroblob(16), NULL), (5, 'b', 0, 0, NULL, 'a');
             INSERT INTO links (package_id, area, dest, source, kind, path, checksum)
             VALUES (3, 'bin', 'a', 'a', 'symlink', NULL, NULL), (3, 'bin', 'b', 'b', 'wrapper', NULL, NULL), (5, 'bin', 'a', 'a', 'symlink', '/bin/a', zeroblob(16));
             INSERT INTO archives (url, file, name, final_url, size, sha256) VALUES ('u1', 'f', 'n', 'u', 1, zeroblob(32));
             INSERT INTO installations (name, version, url, installed_at) VALUES ('a', '2', 'u1', 10), ('c', '1', 'u4', 13);",
        )
        .unwrap();
        drop(c);

        let dirs = dirs("/h", &[("XDG_BIN_HOME", "/bin")]);

        // Opening it again changes nothing.
        for _ in 0..2 {
            let db = Db::open(&path).await.unwrap().within(&dirs).await.unwrap();

            let installs = db.installs().await.unwrap();
            let text = |text: &str| Some(text.to_owned());
            let found = installs
                .iter()
                .map(|i| (&*i.name, &*i.version, i.active, i.activated, &*i.url))
                .collect::<Vec<_>>();
            assert_eq!(
                found,
                [
                    ("a", "2", false, 4, "u1"),
                    ("a", "1", true, 7, "u2"),
                    ("b", "1", true, 6, "u3")
                ]
            );

            let [a2, a1, _] = [0, 1, 2].map(|n| installs[n].id);

            let found = installs
                .into_iter()
                .map(|i| (i.repo, i.tag, i.asset))
                .collect::<Vec<_>>();
            assert_eq!(
                found,
                [
                    (text("o/a"), text("v2"), text("a \"2\" å.zip")),
                    (text("o/a"), text("v1"), None),
                    (None, None, None)
                ]
            );

            assert_eq!(db.files(a2).await.unwrap().len(), 1);
            assert_eq!(db.files(a1).await.unwrap().len(), 2);
            assert_eq!(db.links(a2).await.unwrap().len(), 2);
            assert_eq!(db.links(a1).await.unwrap(), [link()]);
            assert!(db.exposed(a2).await.unwrap().is_empty());

            let placed = Placed {
                link: link(),
                path: String::from("/bin/a"),
                checksum: Some([0; 16]),
            };
            assert_eq!(db.exposed(a1).await.unwrap(), [placed]);
            assert_eq!(db.policy("a").await.unwrap(), Policy::default());
            assert_eq!(db.entrypoints("a").await.unwrap(), Entrypoints::default());
            assert_eq!(db.archives().await.unwrap().len(), 1);
            let mut retained = db.retained(2).await.unwrap();
            retained.sort();
            assert_eq!(retained, ["u1", "u2", "u3", "u4"]);
        }

        let c = Connection::open(&path).unwrap();
        let strategies = "SELECT value FROM install_config JOIN installs ON id = install_id WHERE key = 'strategy' ORDER BY sequence";
        assert_eq!(
            rows(&c, strategies),
            [r#""flat""#, r#""prefix""#, r#""lone""#]
        );
        let installed = "SELECT CAST(installed_at AS TEXT) FROM installs ORDER BY sequence";
        assert_eq!(rows(&c, installed), ["10", "11", "12"]);
        let history = "SELECT package || ' ' || version || ' ' || url || ' ' || installed_at FROM history ORDER BY sequence";
        assert_eq!(rows(&c, history), ["a 2 u1 10", "c 1 u4 13"]);
        drop(c);

        // What belongs to an install still goes along with it.
        let db = Db::open(&path).await.unwrap();
        let a1 = db.installs_of("a").await.unwrap()[1].id;
        db.install(install("a", "3"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["3", "1", "2"]);
        db.delete_install(String::from("a"), String::from("1"))
            .await
            .unwrap();
        assert!(db.files(a1).await.unwrap().is_empty());
        assert!(db.exposed(a1).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn wines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        // What 0.0.3 has. Nothing has to be installed for there to be any.
        drop(earlier(&path, 4));
        let add = async |name: &str, path: &str| {
            let db = Db::open(&dir.path().join("test.db")).await.unwrap();
            db.add_wine(name.to_owned(), path.to_owned()).await
        };

        add("b", "/b").await.unwrap();
        add("a", "/c").await.unwrap();
        assert!(add("a", "/d").await.is_err());
        assert!(add("d", "/c").await.is_err());

        let db = Db::open(&path).await.unwrap();
        let pairs = |list: &[(&str, &str)]| {
            let list = list
                .iter()
                .map(|(a, b)| (String::from(*a), String::from(*b)));
            list.collect::<Vec<_>>()
        };
        assert_eq!(
            db.wines().await.unwrap(),
            pairs(&[("a", "/c"), ("b", "/b")])
        );
        db.delete_wine(String::from("a")).await.unwrap();
        assert_eq!(db.wines().await.unwrap(), pairs(&[("b", "/b")]));
    }

    /// The directories of someone with everything in `home`.
    fn dirs(home: &str, vars: &[(&str, &str)]) -> Dirs {
        let mut env = Env::default();
        env.home = Some(PathBuf::from(home));

        for (name, value) in vars {
            env.set(name, value);
        }

        Dirs::new(&env, &crate::config::Config::default()).unwrap()
    }

    /// Everything that is a path, where those that are exposed come with the
    /// package that they are for.
    fn paths(c: &Connection) -> Vec<String> {
        rows(
            c,
            "SELECT 'exposed ' || package || ' ' || path FROM exposed JOIN installs ON id = install_id
             UNION ALL SELECT 'wine ' || path FROM wines
             UNION ALL SELECT key || ' ' || value FROM entrypoint_config
             UNION ALL SELECT key || ' ' || value FROM install_config
             UNION ALL SELECT 'install ' || url FROM installs
             UNION ALL SELECT 'history ' || url FROM history
             UNION ALL SELECT 'archive ' || url || ' ' || final_url FROM archives
             ORDER BY 1",
        )
    }

    /// Make a database like 0.0.5 did.
    fn with_paths(path: &Path) -> Connection {
        let c = earlier(path, 5);

        c.execute(
            r#"INSERT INTO packages VALUES ('a'), ('b'), ('c');
               INSERT INTO installs (id, package, version, active, sequence, url, sha256, installed_at)
               VALUES (1, 'a', '1', 1, 1, 'file:///h/my%20files/a.zip', zeroblob(32), 0),
                      (2, 'b', '1', 1, 2, 'https://example.com/h/b.zip', zeroblob(32), 0),
                      (3, 'c', '1', 1, 3, 'file:///mnt/c.zip', zeroblob(32), 0);
               INSERT INTO history
               VALUES (1, 1, 'a', '1', 'file:///h/my%20files/a.zip', 0), (2, 2, 'd', '1', 'file:///h/%FF.zip', 0);
               INSERT INTO archives (url, file, name, final_url, size, sha256)
               VALUES ('file:///h/my%20files/a.zip', 'f', 'a.zip', 'file:///h/my%20files/a.zip', 1, zeroblob(32));
               INSERT INTO install_config
               VALUES (1, 'seen', '{"changed":[{"path":"x","was":{"link":"/h/x"}},{"path":"y","was":{"link":"../y"}}],"linked":{"a":1}}');
               INSERT INTO exposed (path, install_id, area, dest, source, kind)
               VALUES ('/h/.local/bin/a', 1, 'bin', 'a', 'a', 'symlink'),
                      ('/h/.local/share/man/man1/å_%.1', 1, 'data', 'man/man1/å_%.1', 'a', 'symlink'),
                      ('/elsewhere/ba', 1, 'bin', 'b/a', 'a', 'symlink'),
                      ('/old/bin/b', 2, 'bin', 'b', 'b', 'symlink'),
                      ('/h/.local/bin/b', 3, 'bin', 'b', 'b', 'symlink');
               INSERT INTO wines
               VALUES ('a', '/h/wine "11"/bin/wine'), ('b', '/opt/wine'), ('c', '/h/.local/share/Steam/proton');
               INSERT INTO entrypoints VALUES (1, 'a', 1, 'x', 'a'), (2, 'a', 1, 'y', 'a'), (3, 'a', 1, 'z', 'a');
               INSERT INTO entrypoint_config
               VALUES (1, 'wine', '"/h/wine \"11\"/bin/wine"'), (1, 'prefix', '"/h/saves"'), (1, 'title', '"/h/title"'),
                      (2, 'wine', '"proton"'), (2, 'prefix', '"/mnt/saves"'),
                      (3, 'prefix', '"/h/.local/share/stuva/prefixes/a/wine"')"#,
        )
        .unwrap();

        c
    }

    /// What something from this computer is recorded as, in the tests above,
    /// where every digest is zeros.
    macro_rules! local {
        ($name:literal) => {
            concat!(
                "local:///0000000000000000000000000000000000000000000000000000000000000000/",
                $name
            )
        };
    }

    #[tokio::test]
    async fn converts_paths() {
        const EXPECTED: [&str; 23] = [
            concat!("archive ", local!("a.zip"), " ", local!("a.zip")),
            "chosen /h/.local/share/stuva/prefixes/a/wine",
            "chosen /h/saves",
            "chosen /h/wine \"11\"/bin/wine",
            "chosen /mnt/saves",
            "chosen proton",
            "exposed a /elsewhere/ba",
            "exposed a /h/.local/bin/a",
            "exposed a /h/.local/share/man/man1/å_%.1",
            "exposed b /old/bin/b",
            "exposed c /h/.local/bin/b",
            "install https://example.com/h/b.zip",
            concat!("install ", local!("a.zip")),
            concat!("install ", local!("c.zip")),
            "link ../y",
            "link /h/x",
            "retained file:///h/%FF.zip",
            "retained https://example.com/h/b.zip",
            concat!("retained ", local!("a.zip")),
            concat!("retained ", local!("c.zip")),
            "wine /h/.local/share/Steam/proton",
            "wine /h/wine \"11\"/bin/wine",
            "wine /opt/wine",
        ];

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        drop(with_paths(&path));

        let home = dirs("/h", &[]);

        // Being stopped after migrating it makes no difference.
        drop(Db::open(&path).await.unwrap());
        let db = Db::open(&path).await.unwrap().within(&home).await.unwrap();

        let c = Connection::open(&path).unwrap();
        let stored = [
            concat!("archive ", local!("a.zip"), " ", local!("a.zip")),
            // These could be in either place.
            "exposed a /elsewhere/ba",
            "exposed a stuva://bin/a",
            "exposed a stuva://data/man/man1/å_%.1",
            "exposed b /old/bin/b",
            "exposed c /h/.local/bin/b",
            "history file:///h/%FF.zip",
            concat!("history ", local!("a.zip")),
            "install https://example.com/h/b.zip",
            concat!("install ", local!("a.zip")),
            concat!("install ", local!("c.zip")),
            r#"prefix "/mnt/saves""#,
            r#"prefix "stuva://home/saves""#,
            r#"prefix "stuva://prefix/a/wine""#,
            r#"seen {"changed":[{"path":"x","was":{"link":"stuva://home/x"}},{"path":"y","was":{"link":"../y"}}],"linked":{"a":1}}"#,
            r#"title "/h/title""#,
            r#"wine "proton""#,
            r#"wine "stuva://home/wine \"11\"/bin/wine""#,
            "wine /opt/wine",
            "wine stuva://data/Steam/proton",
            r#"wine stuva://home/wine "11"/bin/wine"#,
        ];
        assert_eq!(paths(&c), stored);

        // It is read as what it was, wherever that is now.
        assert_eq!(resolved(&db).await, EXPECTED);
        let moved = Db::open(&path).await.unwrap();
        let moved = moved.within(&dirs("/k", &[])).await.unwrap();
        let expected = EXPECTED.map(|text| match text.contains("https://") {
            true => text.to_owned(),
            false => text.replace("/h/", "/k/"),
        });
        // Other than what could not be converted.
        let left = ["exposed c /h/.local/bin/b", "retained file:///h/%FF.zip"];
        let expected = expected.into_iter().map(|text| {
            let kept = left.iter().find(|left| left.replace("/h/", "/k/") == text);
            kept.map_or(text.clone(), |left| String::from(*left))
        });
        assert_eq!(resolved(&moved).await, expected.collect::<Vec<_>>());
        assert_eq!(paths(&c), stored);

        // This is only done once, so what is there later is left as it is.
        c.execute("INSERT INTO wines VALUES ('d', '/h/later')")
            .unwrap();
        drop(Db::open(&path).await.unwrap().within(&home).await.unwrap());
        assert!(paths(&c).contains(&String::from("wine /h/later")));
    }

    /// What was installed from this computer is not remembered by where it was,
    /// whether that was converted already or not.
    #[tokio::test]
    async fn forgets_where_local_archives_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let schema = Schema::load().unwrap();
        let before = schema
            .migrations
            .iter()
            .position(|(id, _)| id.contains("local"))
            .unwrap();

        // Digests which are all the same byte, as hex.
        let d = |byte: u8| crate::hex::encode(&[byte; 32]);
        let local = |byte: u8, name: &str| crate::source::local_url(&[byte; 32], name);

        let c = earlier(&path, before);
        c.execute(format!(
            r#"INSERT INTO packages (name) VALUES ('a'), ('b'), ('c');
               INSERT INTO installs (id, package, version, active, sequence, url, sha256, installed_at)
               VALUES (1, 'a', '1', 1, 1, 'stuva://home/Downloads/a b.zip', x'{a}', 0),
                      (2, 'b', '1', 1, 2, 'file:///tmp/b%25.tar.gz', x'{b}', 0),
                      (3, 'c', '1', 1, 3, 'https://example.com/c.zip', x'{c}', 0);
               INSERT INTO history (id, sequence, package, version, url, installed_at)
               VALUES (1, 1, 'a', '1', 'stuva://home/Downloads/a b.zip', 0),
                      (2, 2, 'd', '1', 'file:///gone/d.zip', 0),
                      (3, 3, 'e', '1', 'file:///tmp/e.zip', 0);
               INSERT INTO archives (url, file, name, final_url, size, sha256)
               VALUES ('stuva://home/Downloads/a b.zip', 'f1', 'a b.zip', 'stuva://home/Downloads/a b.zip', 1, x'{a}'),
                      ('file:///elsewhere/a%20b.zip', 'f2', 'a b.zip', 'file:///elsewhere/a%20b.zip', 1, x'{a}'),
                      ('file:///tmp/e.zip', 'f3', 'e.zip', 'file:///tmp/e.zip', 1, x'{e}');"#,
            a = d(1),
            b = d(2),
            c = d(3),
            e = d(5),
        ))
        .unwrap();

        let db = Db::open(&path).await.unwrap();
        let db = db.within(&dirs("/h", &[])).await.unwrap();

        let urls = db.installs().await.unwrap().into_iter().map(|i| i.url);
        let urls = urls.map(|url| crate::source::describe(&url));
        assert_eq!(
            urls.collect::<Vec<_>>(),
            [
                "a b.zip (local)",
                "b%.tar.gz (local)",
                "https://example.com/c.zip"
            ]
        );

        // The same file from two places is one archive, and the other is left to
        // be pruned.
        let c = Connection::open(&path).unwrap();
        let archives = rows(
            &c,
            "SELECT url || ' ' || final_url || ' ' || file FROM archives ORDER BY file",
        );
        let a = local(1, "a b.zip");
        let e = local(5, "e.zip");
        let left = "stuva://home/Downloads/a b.zip";
        assert_eq!(
            archives,
            [
                format!("{left} {left} f1"),
                format!("{a} {a} f2"),
                format!("{e} {e} f3")
            ]
        );

        // What is not known about is left as it is.
        let history = rows(&c, "SELECT url FROM history ORDER BY sequence");
        assert_eq!(history, [a, String::from("file:///gone/d.zip"), e]);
    }

    /// Nothing that is in the way is to make a database unusable.
    #[tokio::test]
    async fn converts_what_it_can() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = earlier(&path, 5);
        c.execute(
            r#"INSERT INTO packages VALUES ('a');
               INSERT INTO installs (id, package, version, active, sequence, url, sha256, installed_at)
               VALUES (1, 'a', '1', 1, 1, 'file://', zeroblob(32), 0);
               INSERT INTO install_config VALUES (1, 'seen', '[1]');
               INSERT INTO wines VALUES ('a', '/h/wine'), ('b', 'stuva://home/wine'), ('c', 'relative');
               INSERT INTO entrypoints VALUES (1, 'a', 1, 'x', 'a');
               INSERT INTO entrypoint_config VALUES (1, 'wine', '1'), (1, 'prefix', '"b"');"#,
        )
        .unwrap();
        let before = paths(&c);

        let db = Db::open(&path).await.unwrap();
        let db = db.within(&dirs("/h", &[])).await.unwrap();
        assert_eq!(paths(&c), before);
        assert_eq!(db.installs().await.unwrap()[0].url, "file://");
    }

    /// Everything that is a path, the way that the rest of stuva sees it.
    async fn resolved(db: &Db) -> Vec<String> {
        let mut out = Vec::new();

        for install in db.installs().await.unwrap() {
            let name = &install.name;
            out.push(format!("install {}", install.url));

            for placed in db.exposed(install.id).await.unwrap() {
                out.push(format!("exposed {name} {}", placed.path));
                let owner = db.owner(placed.path).await.unwrap();
                assert_eq!(owner.unwrap().0, *name);
            }

            for target in db.snapshot(install.id).await.unwrap().seen.targets() {
                out.push(format!("link {target}"));
            }

            for entry in db.entrypoints(name).await.unwrap().explicit {
                let wine = entry.choices.wine.iter().map(Runner::as_str);
                out.extend(wine.map(|wine| format!("chosen {wine}")));
                let prefix = entry.choices.prefix.iter();
                out.extend(prefix.map(|prefix| format!("chosen {prefix}")));
            }
        }

        let wines = db.wines().await.unwrap().into_iter();
        out.extend(wines.map(|(_, path)| format!("wine {path}")));

        for row in db.archives().await.unwrap() {
            out.push(format!("archive {} {}", row.url, row.final_url));
            assert_eq!(db.archive(row.url.clone()).await.unwrap(), Some(row));
        }

        let retained = db.retained(9).await.unwrap().into_iter();
        out.extend(retained.map(|url| format!("retained {url}")));
        out.sort();
        out
    }

    /// What has been stored is still found after the directories have been
    /// changed, even if it would be stored as something else now.
    #[tokio::test]
    async fn finds_paths_in_any_form() {
        let stored = Db::memory().await.unwrap();
        let at = async |vars: &[(&str, &str)]| stored.clone().within(&dirs("/h", vars)).await;

        // Programs are in what is the data directory later on.
        let before = at(&[("XDG_BIN_HOME", "/h/x/bin")]).await.unwrap();
        let url = || String::from("file:///h/x/a.zip");

        let archive = |size| ArchiveRow {
            url: url(),
            file: String::from("f"),
            name: String::from("a.zip"),
            final_url: url(),
            size,
            sha256: [0; 32],
            etag: None,
            last_modified: None,
        };

        let placed = |area, dest: &str| Placed {
            link: Link {
                area,
                dest: RelativePathBuf::from(dest),
                ..link()
            },
            path: format!("/h/x/bin/{dest}"),
            checksum: None,
        };

        let install = NewInstall {
            url: url(),
            ..install("a", "1")
        };
        let id = before
            .install(install, vec![placed(Area::Bin, "a")])
            .await
            .unwrap();
        before.put_archive(archive(1)).await.unwrap();
        let wine = || String::from("/h/x/wine");
        before.add_wine(String::from("a"), wine()).await.unwrap();

        let vars = [("XDG_BIN_HOME", "/h/x/bin"), ("XDG_DATA_HOME", "/h/x")];
        let after = at(&vars).await.unwrap();
        assert_eq!(after.exposed(id).await.unwrap(), [placed(Area::Bin, "a")]);

        for db in [&before, &after] {
            let owner = db.owner(String::from("/h/x/bin/a")).await.unwrap();
            assert_eq!(owner.unwrap().0, "a");
            assert_eq!(db.owner(String::from("/h/x/bin/b")).await.unwrap(), None);
            assert_eq!(db.archive(url()).await.unwrap(), Some(archive(1)));
            let error = db.add_wine(String::from("b"), wine()).await.unwrap_err();
            let error = format!("{error:#}");
            assert!(
                error.contains("/h/x/wine has already been added"),
                "{error}"
            );
        }

        // There still is only one of it.
        after.put_archive(archive(2)).await.unwrap();
        assert_eq!(after.archives().await.unwrap(), [archive(2)]);
        before.put_archive(archive(1)).await.unwrap();
        after.delete_archives(vec![url()]).await.unwrap();
        assert!(after.archives().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_paths_that_can_not_be_resolved() {
        let stored = Db::memory().await.unwrap();
        let db = stored.clone().within(&dirs("/h", &[])).await.unwrap();

        let entry = Entrypoint {
            name: String::from("x"),
            path: RelativePathBuf::from("a"),
            choices: Choices {
                prefix: Some(String::from("/h/saves")),
                ..Choices::default()
            },
        };
        let install = NewInstall {
            url: String::from("file:///h/a.zip"),
            changes: Changes {
                add: vec![entry],
                ..Changes::default()
            },
            ..install("a", "1")
        };
        db.install(install, vec![]).await.unwrap();
        db.add_wine(String::from("w"), String::from("/h/wine"))
            .await
            .unwrap();

        // The same as above without any home directory.
        let mut homeless = dirs("/h", &[]);
        homeless.home = None;
        let db = stored.within(&homeless).await.unwrap();

        let error = format!("{:#}", db.entrypoints("a").await.unwrap_err());
        assert!(error.contains("the entrypoint x of a"), "{error}");
        assert!(error.contains("is HOME set?"), "{error}");
        let error = format!("{:#}", db.wines().await.unwrap_err());
        assert!(error.contains("looking for w"), "{error}");

        // This only tells where it came from, so it is not in the way.
        let installs = db.installs().await.unwrap();
        assert_eq!(installs[0].url, "stuva://home/a.zip");
    }

    #[tokio::test]
    async fn lists_in_the_order_of_installing() {
        let db = Db::memory().await.unwrap();

        // Neither sorted by what they are called, nor by their identifiers.
        let mut versions = ["5", "2", "8", "1", "9", "4", "7", "3", "6"].map(String::from);

        for version in &versions {
            db.install(install("a", version), vec![]).await.unwrap();
        }

        let listed = async || {
            let installs = db.installs_of("a").await.unwrap();
            installs.into_iter().map(|i| i.version).collect::<Vec<_>>()
        };
        assert_eq!(listed().await, versions);

        // It is installed last once it is installed again.
        db.install(install("a", "2"), vec![]).await.unwrap();
        versions[1..].rotate_left(1);
        assert_eq!(listed().await, versions);

        let last = install("a", "6").url;
        db.delete_install(String::from("a"), String::from("6"))
            .await
            .unwrap();
        assert!(!db.retained(1).await.unwrap().contains(&last));
        assert!(db.retained(2).await.unwrap().contains(&last));
    }

    #[tokio::test]
    async fn only_what_was_chosen_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = Db::open(&path).await.unwrap();
        db.install(install("a", "1"), vec![]).await.unwrap();

        let c = Connection::open(&path).unwrap();
        let stored = || {
            rows(
                &c,
                "SELECT key || ' ' || value FROM package_config
                 UNION ALL SELECT key || ' ' || value FROM install_config
                 UNION ALL SELECT key || ' ' || value FROM entrypoint_config
                 UNION ALL SELECT name || ' entrypoint' FROM entrypoints ORDER BY 1",
            )
        };
        let least = [r#"strategy "flat""#, "through_current true"];
        assert_eq!(stored(), least);

        let mut classified = Classified::default();
        classified.insert(Classification {
            path: String::from("x"),
            kind: Class::Entry,
            priority: None,
        });

        let all = NewInstall {
            repo: Some(String::from("o/a")),
            policy: Policy {
                platform: Some(Platform::WINDOWS),
                desktop: Some(false),
                asset: Some(String::from("a-*.tar")),
                release: Some(String::from("cli-v*")),
                stow: true,
                current: How::Copy,
            },
            changes: Changes {
                remove: Some(String::from("d")),
                classified: Some(classified),
                ..Changes::default()
            },
            ..install("a", "1")
        };
        db.install(all, vec![]).await.unwrap();
        assert_eq!(
            stored(),
            [
                r#"asset_pattern "a-*.tar""#,
                r#"classified [{"as":"entry","path":"x"}]"#,
                r#"current "copy""#,
                "d entrypoint",
                "desktop false",
                r#"platform "windows""#,
                r#"release_pattern "cli-v*""#,
                "removed true",
                r#"repo "o/a""#,
                "stow true",
                r#"strategy "flat""#,
                "through_current true",
            ]
        );

        let reset = NewInstall {
            changes: Changes {
                reset: vec![String::from("d")],
                classified: Some(Classified::default()),
                ..Changes::default()
            },
            ..install("a", "1")
        };
        db.install(reset, vec![]).await.unwrap();
        assert_eq!(stored(), least);

        db.delete_install(String::from("a"), String::from("1"))
            .await
            .unwrap();
        assert!(stored().is_empty());
        assert!(rows(&c, "SELECT name FROM packages").is_empty());
    }

    #[tokio::test]
    async fn leaves_what_it_does_not_know_of() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = Db::open(&path).await.unwrap();

        let entry = |name: &str, title: &str| Entrypoint {
            name: name.to_owned(),
            path: RelativePathBuf::from("x"),
            choices: Choices {
                title: Some(title.to_owned()),
                ..Choices::default()
            },
        };
        let changes = Changes {
            add: vec![entry("b", "c")],
            remove: Some(String::from("d")),
            ..Changes::default()
        };
        let first = NewInstall {
            changes,
            ..install("a", "1")
        };
        let id = db.install(first, vec![]).await.unwrap();

        let c = Connection::open(&path).unwrap();
        c.execute(
            "INSERT INTO package_config VALUES ('a', 'later', '{\"x\": [1]}');
             INSERT INTO install_config SELECT id, 'later', '1' FROM installs;
             INSERT INTO entrypoints (id, package, explicit, name) VALUES (1, 'a', 0, 'e');
             INSERT INTO entrypoint_config SELECT id, 'later', 'null' FROM entrypoints",
        )
        .unwrap();

        let found = db.entrypoints("a").await.unwrap();
        assert_eq!(found.explicit, [entry("b", "c")]);
        assert!(found.modified.is_empty());
        assert_eq!(found.removed.len(), 1);
        assert_eq!(db.policy("a").await.unwrap(), Policy::default());
        assert_eq!(db.installs().await.unwrap().len(), 1);

        db.install(install("a", "2"), vec![]).await.unwrap();
        let changes = Changes {
            rename: Some((String::from("b"), String::from("f"))),
            add: vec![entry("f", "g")],
            modify: Some(Modified::new("e")),
            ..Changes::default()
        };
        db.activate(String::from("a"), id, vec![], changes, None)
            .await
            .unwrap();
        assert_eq!(
            db.entrypoints("a").await.unwrap().explicit,
            [entry("f", "g")]
        );

        let later = "SELECT e.name FROM entrypoint_config JOIN entrypoints AS e ON e.id = entrypoint_id WHERE key = 'later' ORDER BY 1";
        assert_eq!(rows(&c, later), ["d", "e", "f"]);
        let later = "SELECT value FROM package_config WHERE key = 'later'";
        assert_eq!(rows(&c, later), [r#"{"x": [1]}"#]);
    }

    #[tokio::test]
    async fn refuses_what_it_can_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let db = Db::open(&path).await.unwrap();

        let changes = Changes {
            add: vec![Entrypoint {
                name: String::from("b"),
                path: RelativePathBuf::from("x"),
                choices: Choices::default(),
            }],
            ..Changes::default()
        };
        let install = NewInstall {
            changes,
            ..install("a", "1")
        };
        db.install(install, vec![]).await.unwrap();
        let c = Connection::open(&path).unwrap();

        for (key, value) in [
            ("platform", r#""beos""#),
            ("stow", r#""partly""#),
            ("desktop", "null"),
        ] {
            c.execute("DELETE FROM package_config").unwrap();
            c.execute(format!(
                "INSERT INTO package_config VALUES ('a', '{key}', '{value}')"
            ))
            .unwrap();

            let error = db.policy("a").await.unwrap_err().to_string();
            let expected = format!("the database has a with an unknown {key} ({value}), was it");
            assert!(error.starts_with(&expected), "{error}");
        }

        for (key, value) in [
            ("kind", r#""flatpak""#),
            ("icon", r#""../a.svg""#),
            ("title", "true"),
            ("description", "1"),
            ("wine", r#""bottles""#),
            ("prefix", "1"),
        ] {
            c.execute("DELETE FROM entrypoint_config").unwrap();
            c.execute(format!(
                "INSERT INTO entrypoint_config SELECT id, '{key}', '{value}' FROM entrypoints"
            ))
            .unwrap();

            let error = db.entrypoints("a").await.unwrap_err().to_string();
            let expected = format!("the entrypoint b of a with an unknown {key} ({value})");
            assert!(error.contains(&expected), "{error}");
        }

        c.execute("INSERT INTO install_config SELECT id, 'repo', '1' FROM installs")
            .unwrap();
        let error = db.installs().await.unwrap_err().to_string();
        assert!(error.contains("a 1 with an unknown repo (1)"), "{error}");
    }

    /// The versions of `a`, with the one that was used last first.
    async fn recent(db: &Db) -> Vec<String> {
        let mut versions = db.installs_of("a").await.unwrap();
        versions.sort_by_key(|i| std::cmp::Reverse(i.activated));
        versions.into_iter().map(|i| i.version).collect()
    }

    #[tokio::test]
    async fn remembers_what_was_used() {
        let db = Db::memory().await.unwrap();

        let a1 = db.install(install("a", "1"), vec![]).await.unwrap();
        db.install(install("a", "2"), vec![]).await.unwrap();
        db.install(install("b", "1"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["2", "1"]);

        db.activate(String::from("a"), a1, vec![], Changes::default(), None)
            .await
            .unwrap();
        assert_eq!(recent(&db).await, ["1", "2"]);

        db.install(install("a", "3"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["3", "1", "2"]);

        // Installing a version again is also to use it.
        db.install(install("a", "2"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["2", "3", "1"]);
    }

    #[tokio::test]
    async fn migrates_what_was_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");

        let c = earlier(&path, 1);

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

        db.install(install("a", "4"), vec![]).await.unwrap();
        assert_eq!(recent(&db).await, ["4", "1", "3", "2"]);
    }

    #[tokio::test]
    async fn retention() {
        let db = Db::memory().await.unwrap();

        for name in ["a", "f", "c", "e", "b", "d"] {
            let i = install(name, "1");

            db.put_archive(ArchiveRow {
                url: i.url.clone(),
                file: name.to_owned(),
                name: name.to_owned(),
                final_url: i.url.clone(),
                size: 1,
                sha256: [0; 32],
                etag: None,
                last_modified: None,
            })
            .await
            .unwrap();

            db.install(i, vec![]).await.unwrap();

            // Leave only `a` installed.
            if name != "a" {
                db.delete_install(name.to_owned(), String::from("1"))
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
        assert_eq!(names(db.retained(2).await.unwrap()), ["a", "b", "d"]);
        assert_eq!(
            names(db.retained(4).await.unwrap()),
            ["a", "b", "c", "d", "e"]
        );
    }

    #[tokio::test]
    async fn renames_package_and_references() {
        let mut env = Env::default();
        env.home = Some(PathBuf::from("/h"));
        let dirs = Dirs::new(&env, &crate::config::Config::default()).unwrap();
        let db = Db::memory().await.unwrap().within(&dirs).await.unwrap();

        let icon = Asset {
            id: Db::asset_id().unwrap(),
            address: Address::parse("stuva://asset/a/icon/logo").unwrap(),
            file: Icon::from_text("07070707070707070707070707070707.png").unwrap(),
        };

        let policy = Policy {
            platform: Some(Platform::WINDOWS),
            desktop: Some(true),
            asset: Some(String::from("a-*.zip")),
            release: Some(String::from("v*")),
            stow: false,
            current: How::Copy,
        };

        let mut a1 = install("a", "1");
        a1.policy = policy.clone();
        a1.changes = Changes {
            asset: Some(icon.clone()),
            add: vec![Entrypoint {
                name: String::from("run"),
                path: RelativePathBuf::from("bin/run"),
                choices: Choices {
                    icon: Some(icon.clone()),
                    ..Choices::default()
                },
            }],
            remove: Some(String::from("a")),
            ..Changes::default()
        };

        let a1_id = db.install(a1, vec![]).await.unwrap();
        let mut a2 = install("a", "2");
        a2.policy = policy;
        let a2_id = db
            .install(
                a2,
                vec![Placed {
                    link: link(),
                    path: String::from("/h/.local/bin/a"),
                    checksum: Some([1; 16]),
                }],
            )
            .await
            .unwrap();

        db.decide(
            String::from("a"),
            crate::kept::Rules {
                keep: vec![String::from("save.dat")],
                ignore: vec![String::from("cache/*")],
            },
        )
        .await
        .unwrap();

        let old_wine = dirs
            .current("a")
            .join("bin/wine")
            .to_str()
            .unwrap()
            .to_owned();
        let new_wine = dirs
            .current("c")
            .join("bin/wine")
            .to_str()
            .unwrap()
            .to_owned();
        db.add_wine(String::from("custom"), old_wine.clone())
            .await
            .unwrap();

        let mut b1 = install("b", "1");
        b1.changes = Changes {
            add: vec![Entrypoint {
                name: String::from("game"),
                path: RelativePathBuf::from("game.exe"),
                choices: Choices {
                    wine: Some(Runner::Path(old_wine)),
                    ..Choices::default()
                },
            }],
            ..Changes::default()
        };
        let b1_id = db
            .install(
                b1,
                vec![Placed {
                    link: link(),
                    path: String::from("/h/.local/bin/game"),
                    checksum: Some([2; 16]),
                }],
            )
            .await
            .unwrap();

        db.rename_package(super::PackageRename {
            from: String::from("a"),
            to: String::from("c"),
            default_wine: None,
            active: Some((
                a2_id,
                vec![Placed {
                    link: link(),
                    path: String::from("/h/.local/bin/a"),
                    checksum: Some([3; 16]),
                }],
            )),
            wines: vec![(String::from("custom"), new_wine.clone())],
            choices: vec![super::RewrittenChoice {
                package: String::from("b"),
                explicit: true,
                name: String::from("game"),
                wine: Some(Runner::Path(new_wine.clone())),
                prefix: None,
            }],
            dependents: vec![(
                String::from("b"),
                b1_id,
                vec![Placed {
                    link: link(),
                    path: String::from("/h/.local/bin/game"),
                    checksum: Some([4; 16]),
                }],
            )],
        })
        .await
        .unwrap();

        assert!(db.installs_of("a").await.unwrap().is_empty());

        let installs = db.installs_of("c").await.unwrap();
        assert_eq!(installs.len(), 2);
        assert_eq!(installs[0].id, a1_id);
        assert!(!installs[0].active);
        assert_eq!(installs[1].id, a2_id);
        assert!(installs[1].active);

        let policy = db.policy("c").await.unwrap();
        assert_eq!(policy.platform, Some(Platform::WINDOWS));
        assert_eq!(policy.desktop, Some(true));
        assert_eq!(policy.asset.as_deref(), Some("a-*.zip"));
        assert_eq!(policy.release.as_deref(), Some("v*"));
        assert_eq!(policy.current, How::Copy);

        let rules = db.rules("c").await.unwrap();
        assert_eq!(rules.keep, ["save.dat"]);
        assert_eq!(rules.ignore, ["cache/*"]);

        let assets = db.assets().await.unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].id, icon.id);
        assert_eq!(assets[0].to_string(), "stuva://asset/c/icon/logo");

        let entrypoints = db.entrypoints("c").await.unwrap();
        assert_eq!(entrypoints.explicit.len(), 1);
        assert_eq!(
            entrypoints.explicit[0]
                .choices
                .icon
                .as_ref()
                .map(Asset::to_string)
                .as_deref(),
            Some("stuva://asset/c/icon/logo")
        );
        assert!(entrypoints.removed.contains("a"));

        assert_eq!(db.exposed(a2_id).await.unwrap()[0].checksum, Some([3; 16]));
        assert_eq!(db.exposed(b1_id).await.unwrap()[0].checksum, Some([4; 16]));

        assert_eq!(
            db.wines().await.unwrap(),
            vec![(String::from("custom"), new_wine.clone())]
        );

        let b_entries = db.entrypoints("b").await.unwrap();
        assert_eq!(
            b_entries.explicit[0].choices.wine,
            Some(Runner::Path(new_wine))
        );
    }
}
