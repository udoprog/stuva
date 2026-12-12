-- Everything that is only looked up by what it belongs to moves to a table of
-- keys and values. This also adds what is decided about projects and their
-- entrypoints, and tells what is in place apart from what was planned.

CREATE TABLE projects (
    name TEXT PRIMARY KEY
) STRICT, WITHOUT ROWID;

INSERT INTO projects (name) SELECT DISTINCT name FROM packages;

CREATE TABLE project_config (
    project TEXT NOT NULL REFERENCES projects (name) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (project, key)
) STRICT, WITHOUT ROWID;

CREATE TABLE package_config (
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (package_id, key)
) STRICT, WITHOUT ROWID;

INSERT INTO package_config (package_id, key, value)
SELECT id, 'strategy', json_quote(strategy) FROM packages
UNION ALL
SELECT id, 'repo', json_quote(repo) FROM packages WHERE repo IS NOT NULL
UNION ALL
SELECT id, 'tag', json_quote(tag) FROM packages WHERE tag IS NOT NULL
UNION ALL
SELECT id, 'asset', json_quote(asset) FROM packages WHERE asset IS NOT NULL;

-- References can't be added to a table, so it is made again. They are not
-- enforced while this runs, which is why nothing else goes along with the old
-- one, but they are checked before it is committed.
CREATE TABLE new_packages (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL REFERENCES projects (name),
    version TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    activated INTEGER NOT NULL DEFAULT 0,
    url TEXT NOT NULL,
    sha256 BLOB NOT NULL,
    installed_at INTEGER NOT NULL,
    UNIQUE (name, version)
) STRICT;

INSERT INTO new_packages (id, name, version, active, activated, url, sha256, installed_at)
SELECT id, name, version, active, activated, url, sha256, installed_at FROM packages;

DROP TABLE packages;
ALTER TABLE new_packages RENAME TO packages;
CREATE UNIQUE INDEX packages_active ON packages (name) WHERE active = 1;

CREATE TABLE exposed (
    path TEXT PRIMARY KEY,
    package_id INTEGER NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    area TEXT NOT NULL,
    dest TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    checksum BLOB,
    UNIQUE (package_id, area, dest)
) STRICT, WITHOUT ROWID;

INSERT INTO exposed (path, package_id, area, dest, source, kind, checksum)
SELECT path, package_id, area, dest, source, kind, checksum FROM links
WHERE path IS NOT NULL;

DROP INDEX links_path;
ALTER TABLE links DROP COLUMN path;
ALTER TABLE links DROP COLUMN checksum;

CREATE TABLE entrypoints (
    id INTEGER PRIMARY KEY,
    project TEXT NOT NULL REFERENCES projects (name) ON DELETE CASCADE,
    explicit INTEGER NOT NULL CHECK (explicit IN (0, 1)),
    name TEXT NOT NULL,
    path TEXT,
    UNIQUE (project, explicit, name),
    CHECK (explicit = 0 OR path IS NOT NULL)
) STRICT;

CREATE TABLE entrypoint_config (
    entrypoint_id INTEGER NOT NULL REFERENCES entrypoints (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL CHECK (json_valid(value)),
    PRIMARY KEY (entrypoint_id, key)
) STRICT, WITHOUT ROWID;
