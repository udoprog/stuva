-- The icon that the user has chosen for an entrypoint as a PNG or an SVG, or null
-- to go by what comes with it. This is what the one in the assets directory is
-- made from, so that it is always the one for what is in here.
ALTER TABLE entrypoints ADD COLUMN icon BLOB;
ALTER TABLE modified_entrypoints ADD COLUMN icon BLOB;
