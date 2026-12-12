-- What the user has added to run programs for Windows with.
CREATE TABLE wines (
    name TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE
) STRICT, WITHOUT ROWID;
