-- The order in which versions were last made the active one, which tells which
-- of them were used most recently.
ALTER TABLE packages ADD COLUMN activated INTEGER NOT NULL DEFAULT 0;

-- This was not recorded before, so go by when they were installed. What is
-- active is the last one that was used no matter when that was.
UPDATE packages SET activated = id;
UPDATE packages SET activated = (SELECT MAX(id) FROM packages) + id WHERE active = 1;
