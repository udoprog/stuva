-- Paths are stored as the URIs in src/uri.rs, which do not tell whose they are,
-- so that they hold if everything is moved somewhere else.

-- What is exposed is in the directory of its area. Two can only be in the same
-- place there if that directory was changed in between, so there is no telling
-- which of them is in the one there is now.
UPDATE exposed SET path = 'stuva://' || area || '/' || dest
WHERE area IN ('bin', 'data')
    AND substr(path, 1, 1) = '/'
    AND substr(path, -length(dest) - 1) = '/' || dest
    AND NOT EXISTS (
        SELECT 1 FROM exposed AS e
        WHERE e.area = exposed.area AND e.dest = exposed.dest AND e.path <> exposed.path
    );

-- The rest depends on what the directories are, so it is done by src/db.rs once
-- the database is opened. This is how it knows that it has to.
PRAGMA user_version = 1;
