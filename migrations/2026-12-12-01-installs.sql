-- A package is something that is installed, regardless of the version, and an
-- install is one version of it. These were called projects and packages before.
--
-- Identifiers are random from now on. They used to be numbered in the order that
-- things were added, which some queries went by, so that order moves to a column
-- of its own. Should two of them turn out to be the same, then none of this is
-- done, and the next attempt picks others.

-- What is called packages comes first, so that the name is free for projects.
-- Everything which refers to a table follows along when it is renamed.
ALTER TABLE packages RENAME TO installs;
ALTER TABLE package_config RENAME TO install_config;
ALTER TABLE install_config RENAME COLUMN package_id TO install_id;
ALTER TABLE files RENAME COLUMN package_id TO install_id;
ALTER TABLE links RENAME COLUMN package_id TO install_id;
ALTER TABLE exposed RENAME COLUMN package_id TO install_id;

ALTER TABLE projects RENAME TO packages;
ALTER TABLE project_config RENAME TO package_config;
ALTER TABLE package_config RENAME COLUMN project TO package;

-- The rest is made again. References are not enforced while this runs, but they
-- are checked before it is committed.
CREATE TABLE new_installs (
    id INTEGER PRIMARY KEY,
    package TEXT NOT NULL REFERENCES packages (name),
    version TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    activated INTEGER NOT NULL DEFAULT 0,
    sequence INTEGER NOT NULL UNIQUE,
    url TEXT NOT NULL,
    sha256 BLOB NOT NULL,
    installed_at INTEGER NOT NULL,
    UNIQUE (package, version)
) STRICT, WITHOUT ROWID;

INSERT INTO new_installs (id, package, version, active, activated, sequence, url, sha256, installed_at)
SELECT random(), name, version, active, activated, id, url, sha256, installed_at FROM installs;

-- The identifier it had is now its place in the order.
UPDATE install_config SET install_id = (SELECT n.id FROM new_installs AS n WHERE n.sequence = install_config.install_id);
UPDATE files SET install_id = (SELECT n.id FROM new_installs AS n WHERE n.sequence = files.install_id);
UPDATE links SET install_id = (SELECT n.id FROM new_installs AS n WHERE n.sequence = links.install_id);
UPDATE exposed SET install_id = (SELECT n.id FROM new_installs AS n WHERE n.sequence = exposed.install_id);

DROP TABLE installs;
ALTER TABLE new_installs RENAME TO installs;
CREATE UNIQUE INDEX installs_active ON installs (package) WHERE active = 1;

CREATE TABLE new_entrypoints (
    id INTEGER PRIMARY KEY,
    package TEXT NOT NULL REFERENCES packages (name) ON DELETE CASCADE,
    explicit INTEGER NOT NULL CHECK (explicit IN (0, 1)),
    name TEXT NOT NULL,
    path TEXT,
    UNIQUE (package, explicit, name),
    CHECK (explicit = 0 OR path IS NOT NULL)
) STRICT, WITHOUT ROWID;

INSERT INTO new_entrypoints (id, package, explicit, name, path)
SELECT random(), project, explicit, name, path FROM entrypoints;

UPDATE entrypoint_config SET entrypoint_id = (
    SELECT n.id FROM entrypoints AS e
    JOIN new_entrypoints AS n ON n.package = e.project AND n.explicit = e.explicit AND n.name = e.name
    WHERE e.id = entrypoint_config.entrypoint_id
);

DROP TABLE entrypoints;
ALTER TABLE new_entrypoints RENAME TO entrypoints;

CREATE TABLE history (
    id INTEGER PRIMARY KEY,
    sequence INTEGER NOT NULL UNIQUE,
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    url TEXT NOT NULL,
    installed_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

INSERT INTO history (id, sequence, package, version, url, installed_at)
SELECT random(), id, name, version, url, installed_at FROM installations;

DROP TABLE installations;
