-- What was decided about how to install a project, which applies to every
-- version of it. This is there for as long as any of them is installed.
CREATE TABLE policies (
    name TEXT PRIMARY KEY,
    -- The platform to install it for, unless it is the one stuva runs on.
    platform TEXT,
    -- Whether to add graphical programs to the menu, or null if it has not
    -- been decided.
    desktop INTEGER CHECK (desktop IN (0, 1)),
    -- The name of the recipe to use, `none` to not use any, or null if the
    -- user has not been asked to choose.
    recipe TEXT,
    -- What the recipe that was used last had to say, which is not repeated.
    advice TEXT NOT NULL DEFAULT ''
) STRICT, WITHOUT ROWID;
