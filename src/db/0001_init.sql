-- Versions of projects which are unpacked.
CREATE TABLE packages (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    -- Whether this is the version which is exposed.
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    strategy TEXT NOT NULL,
    -- Where the archive comes from, and what it contained.
    url TEXT NOT NULL,
    sha256 BLOB NOT NULL,
    -- The GitHub release that it is a part of, if any.
    repo TEXT,
    tag TEXT,
    asset TEXT,
    -- Seconds since the Unix epoch.
    installed_at INTEGER NOT NULL,
    UNIQUE (name, version)
) STRICT;

CREATE UNIQUE INDEX packages_active ON packages (name) WHERE active = 1;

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

-- What packages expose to the rest of the system.
CREATE TABLE links (
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    -- Where it actually is, while the package is active.
    path TEXT,
    -- The checksum of what is there, if it is a generated file.
    checksum BLOB,
    PRIMARY KEY (package_id, area, dest)
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX links_path ON links (path) WHERE path IS NOT NULL;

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
