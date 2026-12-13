-- Assets have names from now on, and do not have to belong to any package. What
-- is in them is in the same files as before.
CREATE TABLE assets (
    id INTEGER PRIMARY KEY,
    package TEXT REFERENCES packages (name) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    file TEXT NOT NULL
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX assets_name ON assets (COALESCE(package, ''), kind, name);

-- There only were the icons that are chosen for something, which are all that is
-- known about them. Several entrypoints can have the same one.
INSERT INTO assets (id, package, kind, name, file)
SELECT random(), package, 'icon', CASE WHEN n = 1 THEN 'icon' ELSE 'icon-' || n END, file
FROM (
    SELECT package, file, row_number() OVER (PARTITION BY package ORDER BY file) AS n
    FROM (
        SELECT DISTINCT e.package, c.value ->> '$' AS file
        FROM entrypoint_config AS c
        JOIN entrypoints AS e ON e.id = c.entrypoint_id
        WHERE c.key = 'icon'
    )
);

UPDATE entrypoint_config SET value = (
    SELECT CAST(a.id AS TEXT) FROM assets AS a
    JOIN entrypoints AS e ON e.package = a.package
    WHERE e.id = entrypoint_config.entrypoint_id AND a.file = entrypoint_config.value ->> '$'
) WHERE key = 'icon';
