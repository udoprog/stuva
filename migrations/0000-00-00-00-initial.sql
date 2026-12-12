-- The schema as it is now, which is what a new database is built from. None of
-- the other files in here are run on one, they are only recorded.
--
-- Those are for databases that already exist, so a change to the schema is two
-- edits: one to this file, and the same change in a new file named after the
-- date, like 2026-12-12-00-config.sql. What has been released is never changed.
--
-- A column is for what a query looks up, joins or orders by, or that a
-- constraint is about. Everything else is in the `*_config` table of what it
-- belongs to, as JSON by a key. Those are in src/db/config.rs, and adding one
-- takes no migration. What has not been chosen has no row.

-- What is installed, regardless of which versions. This is there for as long as
-- any of them is.
CREATE TABLE projects (
    name TEXT PRIMARY KEY
) STRICT, WITHOUT ROWID;

-- What was decided about how to install a project, which applies to every
-- version of it.
CREATE TABLE project_config (
    project TEXT NOT NULL REFERENCES projects (name) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (project, key)
) STRICT, WITHOUT ROWID;

-- Versions of projects which are unpacked.
CREATE TABLE packages (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL REFERENCES projects (name),
    version TEXT NOT NULL,
    -- Whether this is the version which is exposed.
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    -- The order in which versions were last made the active one, which tells
    -- which of them were used most recently.
    activated INTEGER NOT NULL DEFAULT 0,
    -- Where the archive comes from, and what it contained.
    url TEXT NOT NULL,
    sha256 BLOB NOT NULL,
    -- Seconds since the Unix epoch.
    installed_at INTEGER NOT NULL,
    UNIQUE (name, version)
) STRICT;

CREATE UNIQUE INDEX packages_active ON packages (name) WHERE active = 1;

-- What else is known about how a version was installed.
CREATE TABLE package_config (
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (package_id, key)
) STRICT, WITHOUT ROWID;

-- Everything unpacked from the archive of a package, which is what the files
-- on disk are compared to in order to tell if they have changed.
CREATE TABLE files (
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    -- Relative to the directory of the package.
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    executable INTEGER NOT NULL CHECK (executable IN (0, 1)),
    -- The xxh3 checksum of a file, or else the target of a symbolic link.
    checksum BLOB,
    target TEXT,
    PRIMARY KEY (package_id, path),
    CHECK ((checksum IS NULL) <> (target IS NULL))
) STRICT, WITHOUT ROWID;

-- What was planned for packages to expose to the rest of the system, regardless
-- of what the user has decided.
CREATE TABLE links (
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY (package_id, area, dest)
) STRICT, WITHOUT ROWID;

-- What is in place for the versions that are in use. This can be something else
-- than what was planned for them, which is what is in `links`.
CREATE TABLE exposed (
    path TEXT PRIMARY KEY,
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- The checksum of what is there, if it is a generated file.
    checksum BLOB,
    UNIQUE (package_id, area, dest)
) STRICT, WITHOUT ROWID;

-- What the user has decided about what is run in a project, which applies to
-- every version of it.
CREATE TABLE entrypoints (
    id INTEGER PRIMARY KEY,
    project TEXT NOT NULL REFERENCES projects (name) ON DELETE CASCADE,
    -- Whether the user has named it, rather than a recipe or a strategy. There
    -- can be one of each with the same name.
    explicit INTEGER NOT NULL CHECK (explicit IN (0, 1)),
    -- What an explicit one is run by, and what an automatic one is called by
    -- what comes up with it.
    name TEXT NOT NULL,
    -- What it runs, relative to the directory of the package. This is up to each
    -- version for an automatic one, unless the user has changed it.
    path TEXT,
    UNIQUE (project, explicit, name),
    CHECK (explicit = 0 OR path IS NOT NULL)
) STRICT;

-- What has been chosen about an entrypoint.
CREATE TABLE entrypoint_config (
    entrypoint_id INTEGER NOT NULL REFERENCES entrypoints (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (entrypoint_id, key)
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

-- A log of installations, which decides how long archives are kept.
CREATE TABLE installations (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    url TEXT NOT NULL,
    installed_at INTEGER NOT NULL
) STRICT;
