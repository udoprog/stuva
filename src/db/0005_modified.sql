-- What the user has called an entrypoint in the menu, or null to go by what it
-- is.
ALTER TABLE entrypoints ADD COLUMN title TEXT;

-- What the user has changed about what is exposed in a project on its own. What
-- is null has not been, and is up to each version.
CREATE TABLE modified_entrypoints (
    package TEXT NOT NULL,
    -- What it is run by if the user has not changed that.
    automatic TEXT NOT NULL,
    name TEXT,
    path TEXT,
    kind TEXT,
    desktop INTEGER CHECK (desktop IN (0, 1)),
    title TEXT,
    PRIMARY KEY (package, automatic)
) STRICT, WITHOUT ROWID;
