ALTER TABLE admin_audit_logs
    ADD COLUMN IF NOT EXISTS account_event TEXT,
    ADD COLUMN IF NOT EXISTS account_source TEXT,
    ADD COLUMN IF NOT EXISTS platform TEXT,
    ADD COLUMN IF NOT EXISTS target_label TEXT,
    ADD COLUMN IF NOT EXISTS credential_label TEXT,
    ADD COLUMN IF NOT EXISTS resource_revision BIGINT,
    ADD COLUMN IF NOT EXISTS config_generation BIGINT,
    ADD COLUMN IF NOT EXISTS structured_version SMALLINT NOT NULL DEFAULT 0;
