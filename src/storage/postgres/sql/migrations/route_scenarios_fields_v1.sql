CREATE SEQUENCE IF NOT EXISTS route_scenario_set_ids;

CREATE TABLE IF NOT EXISTS route_scenario_versions (
    scenario_id BIGINT NOT NULL REFERENCES route_scenarios(id) ON DELETE CASCADE,
    revision BIGINT NOT NULL CHECK (revision > 0),
    set_id BIGINT NOT NULL UNIQUE REFERENCES route_sets(set_id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (scenario_id, revision)
);

CREATE TABLE IF NOT EXISTS route_scenario_fields (
    set_id BIGINT NOT NULL REFERENCES route_sets(set_id) ON DELETE RESTRICT,
    field_path TEXT NOT NULL,
    value JSONB NOT NULL,
    PRIMARY KEY (set_id, field_path)
);

CREATE INDEX IF NOT EXISTS idx_route_scenario_fields_path
    ON route_scenario_fields (field_path, set_id);

CREATE INDEX IF NOT EXISTS idx_route_scenario_versions_current
    ON route_scenario_versions (scenario_id, revision DESC);

CREATE OR REPLACE FUNCTION route_scenario_json_children(input_json JSONB)
RETURNS TABLE(field_key TEXT, field_value JSONB)
LANGUAGE plpgsql
IMMUTABLE
AS $$
BEGIN
    IF jsonb_typeof(input_json) = 'object' THEN
        RETURN QUERY
        SELECT replace(replace(entry.key, '~', '~0'), '/', '~1'), entry.value
        FROM jsonb_each(input_json) AS entry(key, value);
    ELSIF jsonb_typeof(input_json) = 'array' THEN
        RETURN QUERY
        SELECT (entry.ordinality - 1)::TEXT, entry.value
        FROM jsonb_array_elements(input_json) WITH ORDINALITY AS entry(value, ordinality);
    END IF;
END;
$$;

DO $$
DECLARE
    scenario_row RECORD;
    snapshot_set_id BIGINT;
BEGIN
    PERFORM setval(
        'route_scenario_set_ids',
        GREATEST(COALESCE((SELECT MAX(set_id) FROM route_sets), 1), 1),
        true
    );

    FOR scenario_row IN
        SELECT s.id, s.revision, s.content
        FROM route_scenarios s
        WHERE NOT EXISTS (
            SELECT 1
            FROM route_scenario_versions v
            WHERE v.scenario_id = s.id
              AND v.revision = s.revision
        )
    LOOP
        snapshot_set_id := nextval('route_scenario_set_ids');
        INSERT INTO route_sets (set_id, kind, revision)
        VALUES (snapshot_set_id, 'scenario', scenario_row.revision)
        ON CONFLICT (set_id) DO NOTHING;

        INSERT INTO route_scenario_versions (scenario_id, revision, set_id)
        VALUES (scenario_row.id, scenario_row.revision, snapshot_set_id)
        ON CONFLICT (scenario_id, revision) DO NOTHING;

        WITH RECURSIVE nodes(field_path, value) AS (
            SELECT ''::TEXT, COALESCE(scenario_row.content, '{}'::jsonb)
            UNION ALL
            SELECT nodes.field_path || '/' || child.field_key, child.field_value
            FROM nodes
            CROSS JOIN LATERAL route_scenario_json_children(nodes.value) child
        )
        INSERT INTO route_scenario_fields (set_id, field_path, value)
        SELECT snapshot_set_id, field_path,
               CASE WHEN jsonb_typeof(value) = 'object' THEN '{}'::jsonb
                    WHEN jsonb_typeof(value) = 'array' THEN '[]'::jsonb
                    ELSE value END
        FROM nodes
        ON CONFLICT (set_id, field_path) DO NOTHING;
    END LOOP;

    DROP FUNCTION route_scenario_json_children(JSONB);
END $$;
