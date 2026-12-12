-- What is in place for the versions that are in use. This can be something else
-- than what was planned for them, which is what is left in `links`.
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

INSERT INTO exposed (path, package_id, area, dest, source, kind, checksum)
SELECT path, package_id, area, dest, source, kind, checksum FROM links
WHERE path IS NOT NULL;

DROP INDEX links_path;
ALTER TABLE links DROP COLUMN path;
ALTER TABLE links DROP COLUMN checksum;

-- Whether projects are only unpacked, without exposing anything other than the
-- entrypoints that the user has named.
ALTER TABLE policies ADD COLUMN stow INTEGER NOT NULL DEFAULT 0 CHECK (stow IN (0, 1));

-- What the user has named in a project, which applies to every version of it.
CREATE TABLE entrypoints (
    package TEXT NOT NULL,
    -- What it is run by.
    name TEXT NOT NULL,
    -- What it runs, relative to the directory of the package.
    path TEXT NOT NULL,
    -- How to run it, or null to go by what it is.
    kind TEXT,
    -- Whether to add it to the menu, or null if that is up to the project.
    desktop INTEGER CHECK (desktop IN (0, 1)),
    PRIMARY KEY (package, name)
) STRICT, WITHOUT ROWID;

-- The names of what would be exposed in a project on its own, if the user had
-- not removed it.
CREATE TABLE removed_entrypoints (
    package TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (package, name)
) STRICT, WITHOUT ROWID;

-- Whether scripts in it run something through Wine, and are to use the prefix
-- of the project for that. What was planned tells for those already installed.
ALTER TABLE packages ADD COLUMN wine_prefix INTEGER NOT NULL DEFAULT 0 CHECK (wine_prefix IN (0, 1));
UPDATE packages SET wine_prefix = 1 WHERE id IN (SELECT package_id FROM links WHERE kind = 'wine-wrapper');
