-- There are no recipes for kinds of projects any more, so what they did for what
-- is installed becomes something that the user has decided.

-- What they kept. The user went before them, so what is ignored still is.
INSERT OR REPLACE INTO package_config (package, key, value)
SELECT package, 'keep', json_group_array(rule)
FROM (
    SELECT c.package, r.value AS rule
    FROM package_config AS c, json_each(c.value) AS r
    WHERE c.key = 'keep' OR (c.key = 'recipe_keep' AND NOT EXISTS (
        SELECT 1 FROM package_config AS i, json_each(i.value) AS e
        WHERE i.package = c.package AND i.key = 'ignore' AND (
            lower(r.value) = lower(e.value)
            OR substr(lower(r.value), 1, length(e.value) + 1) = lower(e.value) || '/'
        )
    ))
    GROUP BY c.package, r.value
    ORDER BY c.package, min(c.key), min(r.key)
)
GROUP BY package;

-- The programs of those that had a recipe which named them. Nothing else knows
-- what to run in them, so they are stowed with those programs named.
CREATE TEMP TABLE by_recipe AS
SELECT i.id, i.package, i.version FROM installs AS i
JOIN install_config AS c ON c.install_id = i.id AND c.key = 'strategy' AND c.value ->> '$' = 'recipe'
WHERE i.active = 1 AND NOT EXISTS (
    SELECT 1 FROM package_config AS s
    WHERE s.package = i.package AND s.key = 'stow' AND s.value = 'true'
);

CREATE TEMP TABLE programs AS
SELECT b.package, x.dest AS name, x.source AS path, (
    SELECT e.id FROM entrypoints AS e
    LEFT JOIN entrypoint_config AS r ON r.entrypoint_id = e.id AND r.key = 'rename'
    WHERE e.package = b.package AND e.explicit = 0 AND COALESCE(r.value ->> '$', e.name) = x.dest
        AND NOT EXISTS (
            SELECT 1 FROM entrypoint_config AS g
            WHERE g.entrypoint_id = e.id AND g.key = 'removed' AND g.value = 'true'
        )
) AS modified
FROM by_recipe AS b
JOIN exposed AS x ON x.install_id = b.id AND x.area = 'bin'
WHERE NOT EXISTS (
    SELECT 1 FROM entrypoints AS e
    WHERE e.package = b.package AND e.explicit = 1 AND e.name = x.dest
);

-- Those that the user had changed something about keep what was changed.
UPDATE entrypoints SET explicit = 1, name = p.name, path = p.path
FROM programs AS p WHERE p.modified = entrypoints.id;

DELETE FROM entrypoint_config WHERE key = 'rename'
    AND entrypoint_id IN (SELECT modified FROM programs);

-- What they removed is not there to begin with.
DELETE FROM entrypoint_config WHERE entrypoint_id IN (
    SELECT id FROM entrypoints WHERE explicit = 0 AND package IN (SELECT package FROM by_recipe)
);

DELETE FROM entrypoints WHERE explicit = 0 AND package IN (SELECT package FROM by_recipe);

INSERT INTO entrypoints (id, package, explicit, name, path)
SELECT random(), package, 1, name, path FROM programs WHERE modified IS NULL;

INSERT OR REPLACE INTO package_config (package, key, value)
SELECT package, 'stow', 'true' FROM by_recipe;

-- Which file of a release it was is told by its name, apart from the version.
INSERT OR IGNORE INTO package_config (package, key, value)
SELECT b.package, 'asset_pattern', json_quote(replace(c.value ->> '$', b.version, '*'))
FROM by_recipe AS b
JOIN install_config AS c ON c.install_id = b.id AND c.key = 'asset'
WHERE instr(c.value ->> '$', b.version) > 0 AND c.value ->> '$' NOT GLOB '*[[*?]*';

DROP TABLE programs;
DROP TABLE by_recipe;

-- Scripts which were told what Wine prefix to use are of a kind of their own.
-- What is automatic already is planned as that, unless something else is run.
INSERT OR REPLACE INTO entrypoint_config (entrypoint_id, key, value)
SELECT e.id, 'kind', '"wine-script"' FROM entrypoints AS e
LEFT JOIN entrypoint_config AS r ON r.entrypoint_id = e.id AND r.key = 'rename'
WHERE (
    e.path IS NOT NULL
    OR EXISTS (SELECT 1 FROM entrypoint_config AS k WHERE k.entrypoint_id = e.id AND k.key = 'kind')
) AND EXISTS (
    SELECT 1 FROM exposed AS x
    JOIN installs AS i ON i.id = x.install_id
    WHERE i.package = e.package AND x.area = 'bin' AND x.kind = 'wine-wrapper'
        AND x.dest = COALESCE(r.value ->> '$', e.name)
);

DELETE FROM package_config WHERE key IN ('recipe', 'recipe_keep', 'advice');
DELETE FROM install_config WHERE key = 'wine_prefix';
