ALTER TABLE route_scenario_fields
    ADD COLUMN IF NOT EXISTS value_kind TEXT,
    ADD COLUMN IF NOT EXISTS boolean_value BOOLEAN,
    ADD COLUMN IF NOT EXISTS integer_value BIGINT,
    ADD COLUMN IF NOT EXISTS numeric_value TEXT,
    ADD COLUMN IF NOT EXISTS text_value TEXT;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'route_scenario_fields'
          AND column_name = 'value'
    ) THEN
        EXECUTE $migration$
            UPDATE route_scenario_fields
            SET value_kind = CASE jsonb_typeof(value)
                    WHEN 'null' THEN 'null'
                    WHEN 'boolean' THEN 'boolean'
                    WHEN 'number' THEN 'numeric'
                    WHEN 'string' THEN 'text'
                    WHEN 'array' THEN 'array'
                    WHEN 'object' THEN 'object'
                END,
                boolean_value = CASE WHEN jsonb_typeof(value) = 'boolean'
                    THEN (value #>> '{}')::boolean END,
                numeric_value = CASE WHEN jsonb_typeof(value) = 'number'
                    THEN value #>> '{}' END,
                text_value = CASE WHEN jsonb_typeof(value) = 'string'
                    THEN value #>> '{}' END
        $migration$;
        ALTER TABLE route_scenario_fields DROP COLUMN value;
    END IF;
END $$;

ALTER TABLE route_scenario_fields
    ALTER COLUMN value_kind SET NOT NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conrelid = 'route_scenario_fields'::regclass
          AND conname = 'route_scenario_fields_typed_value_check'
    ) THEN
        ALTER TABLE route_scenario_fields
            ADD CONSTRAINT route_scenario_fields_typed_value_check CHECK (
                (value_kind IN ('null', 'array', 'object')
                    AND boolean_value IS NULL AND integer_value IS NULL
                    AND numeric_value IS NULL AND text_value IS NULL)
                OR (value_kind = 'boolean'
                    AND boolean_value IS NOT NULL AND integer_value IS NULL
                    AND numeric_value IS NULL AND text_value IS NULL)
                OR (value_kind = 'integer'
                    AND boolean_value IS NULL AND integer_value IS NOT NULL
                    AND numeric_value IS NULL AND text_value IS NULL)
                OR (value_kind = 'numeric'
                    AND boolean_value IS NULL AND integer_value IS NULL
                    AND numeric_value IS NOT NULL AND text_value IS NULL)
                OR (value_kind = 'text'
                    AND boolean_value IS NULL AND integer_value IS NULL
                    AND numeric_value IS NULL AND text_value IS NOT NULL)
            );
    END IF;
END $$;

ALTER TABLE route_scenarios DROP COLUMN IF EXISTS content;
