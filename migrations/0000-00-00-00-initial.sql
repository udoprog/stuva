-- The schema as it is now, which is what a new database is built from. None of
-- the other files in here are run on one, they are only recorded.
--
-- Those are for databases that already exist, so a change to the schema is two
-- edits: one to this file, and the same change in a new file named after the
-- date, like 2026-12-12-00-config.sql. What has been released is never changed.
--
-- A column is for what a query looks up, joins or orders by, or that a
-- constraint is about. Everything else is in the `*_config` table of what it
-- belongs to, or in `config` if it is about stuva as a whole, as JSON by a key.
-- Those are in src/db/config.rs, and adding one takes no migration. What has
-- not been chosen has no row.
--
-- Paths are written as the URIs in src/uri.rs, such as stuva://bin/fd, and only
-- are absolute if they are not in any of the directories of the user. Those of
-- local archives are in the same columns as the URLs of others. Reading and
-- writing them goes through src/db/paths.rs.
--
-- A package is something that is installed, regardless of the version, and an
-- install is one version of it.
--
-- An `id` is 64 random bits that are picked in src/db/id.rs. Nothing can be told
-- from one, so what has an order also has a column for that. Tables do not have
-- a rowid, so that leaving out the identifier is an error.

-- What is chosen for stuva as a whole, rather than for any package.
CREATE TABLE config (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL CHECK (json_valid(value))
) STRICT, WITHOUT ROWID;

-- Packages, each of which is there for as long as there is any install of it.
CREATE TABLE packages (
    name TEXT PRIMARY KEY
) STRICT, WITHOUT ROWID;

-- What was decided about how to install a package, which applies to every
-- install of it.
CREATE TABLE package_config (
    package TEXT NOT NULL REFERENCES packages (name) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (package, key)
) STRICT, WITHOUT ROWID;

-- Packages at one version, which are unpacked.
CREATE TABLE installs (
    id INTEGER PRIMARY KEY,
    package TEXT NOT NULL REFERENCES packages (name),
    version TEXT NOT NULL,
    -- Whether this is the install of the package which is exposed.
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    -- The order in which installs were last made the active one, which tells
    -- which of them were used most recently.
    activated INTEGER NOT NULL DEFAULT 0,
    -- The order in which they were installed, which is what they are listed by.
    sequence INTEGER NOT NULL UNIQUE,
    -- Where the archive comes from, and what it contained. One from this
    -- computer is `local:///<sha256>/<name>`, since where it was is often not
    -- where it stays.
    url TEXT NOT NULL,
    sha256 BLOB NOT NULL,
    -- Seconds since the Unix epoch. Several can have the same, so this is not
    -- what tells the order.
    installed_at INTEGER NOT NULL,
    UNIQUE (package, version)
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX installs_active ON installs (package) WHERE active = 1;

-- What else is known about an install.
CREATE TABLE install_config (
    install_id INTEGER NOT NULL REFERENCES installs (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (install_id, key)
) STRICT, WITHOUT ROWID;

-- Everything unpacked from the archive of an install, which is what the files on
-- disk are compared to in order to tell if they have changed.
CREATE TABLE files (
    install_id INTEGER NOT NULL REFERENCES installs (id) ON DELETE CASCADE,
    -- Relative to the directory of the install.
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    executable INTEGER NOT NULL CHECK (executable IN (0, 1)),
    -- The xxh3 checksum of a file, or else the target of a symbolic link.
    checksum BLOB,
    target TEXT,
    PRIMARY KEY (install_id, path),
    CHECK ((checksum IS NULL) <> (target IS NULL))
) STRICT, WITHOUT ROWID;

-- What was planned for installs to expose to the rest of the system, regardless
-- of what the user has decided.
CREATE TABLE links (
    install_id INTEGER NOT NULL REFERENCES installs (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY (install_id, area, dest)
) STRICT, WITHOUT ROWID;

-- What is in place for the installs that are in use. This can be something else
-- than what was planned for them, which is what is in `links`.
CREATE TABLE exposed (
    -- By its area, like stuva://<area>/<dest>.
    path TEXT PRIMARY KEY,
    install_id INTEGER NOT NULL REFERENCES installs (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- The checksum of what is there, if it is a generated file.
    checksum BLOB,
    UNIQUE (install_id, area, dest)
) STRICT, WITHOUT ROWID;

-- What the user has decided about what is run in a package, which applies to
-- every install of it.
CREATE TABLE entrypoints (
    id INTEGER PRIMARY KEY,
    package TEXT NOT NULL REFERENCES packages (name) ON DELETE CASCADE,
    -- Whether the user has named it, rather than a strategy. There
    -- can be one of each with the same name.
    explicit INTEGER NOT NULL CHECK (explicit IN (0, 1)),
    -- What an explicit one is run by, and what an automatic one is called by
    -- what comes up with it.
    name TEXT NOT NULL,
    -- What it runs, relative to the directory of the install. This is up to each
    -- install for an automatic one, unless the user has changed it.
    path TEXT,
    UNIQUE (package, explicit, name),
    CHECK (explicit = 0 OR path IS NOT NULL)
) STRICT, WITHOUT ROWID;

-- What has been chosen about an entrypoint.
CREATE TABLE entrypoint_config (
    entrypoint_id INTEGER NOT NULL REFERENCES entrypoints (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (entrypoint_id, key)
) STRICT, WITHOUT ROWID;

-- What the user has chosen that is in no archive, which stuva has the only copy
-- of.
CREATE TABLE assets (
    id INTEGER PRIMARY KEY,
    -- What it goes away along with, or null if it can be used by every package.
    package TEXT REFERENCES packages (name) ON DELETE CASCADE,
    -- What it can be used as, and what it is called out of those. Its URI is made
    -- up of these, like stuva://asset/<package>/<kind>/<name>.
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    -- What its file is called, which follows from what is in it.
    file TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX assets_name ON assets (COALESCE(package, ''), kind, name);

-- What the user has added to run programs for Windows with, other than what is
-- found. This has nothing to do with any package.
CREATE TABLE wines (
    name TEXT PRIMARY KEY,
    -- Where the `wine` or `proton` is.
    path TEXT NOT NULL UNIQUE
) STRICT, WITHOUT ROWID;

-- Archives in the cache, by the URL they were downloaded from.
CREATE TABLE archives (
    url TEXT PRIMARY KEY,
    -- The name of the file in the cache.
    file TEXT NOT NULL,
    -- What the server calls it.
    name TEXT NOT NULL,
    -- Where the server sent us in the end.
    final_url TEXT NOT NULL,
    size INTEGER NOT NULL,
    sha256 BLOB NOT NULL,
    etag TEXT,
    last_modified TEXT
) STRICT, WITHOUT ROWID;

-- Everything that has been installed, including what is no longer there. This
-- decides how long archives are kept.
CREATE TABLE history (
    id INTEGER PRIMARY KEY,
    -- The order in which it was installed.
    sequence INTEGER NOT NULL UNIQUE,
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    url TEXT NOT NULL,
    installed_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
