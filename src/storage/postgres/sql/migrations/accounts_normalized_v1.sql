-- Storage version 0 marks old account rows that have not been copied to typed relations.
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS storage_version SMALLINT NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS tags TEXT[] NOT NULL DEFAULT '{}';
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS proxy_url TEXT;
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS cost_multiplier DOUBLE PRECISION NOT NULL DEFAULT 1;
ALTER TABLE accounts ADD COLUMN IF NOT EXISTS overrides JSONB NOT NULL DEFAULT '{}'::jsonb;
ALTER TABLE target_model_settings ADD COLUMN IF NOT EXISTS has_token_limits BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE upstream_targets
    ADD CONSTRAINT upstream_targets_account_fk
    FOREIGN KEY (target_id) REFERENCES accounts(id) ON DELETE CASCADE;
CREATE INDEX IF NOT EXISTS idx_accounts_pending_storage
    ON accounts (id) WHERE storage_version = 0;
