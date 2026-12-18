ALTER TABLE runtime_config ALTER COLUMN config DROP NOT NULL;

CREATE TABLE IF NOT EXISTS configuration_storage_state (
    singleton BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
    migrated BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO configuration_storage_state (singleton, migrated)
VALUES (true, false)
ON CONFLICT (singleton) DO NOTHING;

CREATE TABLE IF NOT EXISTS configuration_resources (
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('global', 'route')),
    owner_id BIGINT NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (owner_kind, owner_id)
);

CREATE TABLE IF NOT EXISTS configuration_fields (
    owner_kind TEXT NOT NULL,
    owner_id BIGINT NOT NULL,
    field_path TEXT NOT NULL,
    value_kind TEXT NOT NULL CHECK (value_kind IN ('null', 'boolean', 'integer', 'numeric', 'text', 'array', 'object')),
    boolean_value BOOLEAN,
    integer_value BIGINT,
    numeric_value TEXT,
    text_value TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (owner_kind, owner_id, field_path),
    FOREIGN KEY (owner_kind, owner_id) REFERENCES configuration_resources(owner_kind, owner_id) ON DELETE CASCADE,
    CHECK (
        (value_kind IN ('null', 'array', 'object') AND boolean_value IS NULL AND integer_value IS NULL AND numeric_value IS NULL AND text_value IS NULL)
        OR (value_kind = 'boolean' AND boolean_value IS NOT NULL AND integer_value IS NULL AND numeric_value IS NULL AND text_value IS NULL)
        OR (value_kind = 'integer' AND boolean_value IS NULL AND integer_value IS NOT NULL AND numeric_value IS NULL AND text_value IS NULL)
        OR (value_kind = 'numeric' AND boolean_value IS NULL AND integer_value IS NULL AND numeric_value IS NOT NULL AND text_value IS NULL)
        OR (value_kind = 'text' AND boolean_value IS NULL AND integer_value IS NULL AND numeric_value IS NULL AND text_value IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS configuration_fields_path_lookup_idx
    ON configuration_fields (field_path, owner_kind, owner_id);
