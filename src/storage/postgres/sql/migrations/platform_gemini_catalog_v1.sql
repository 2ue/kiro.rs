ALTER TABLE accounts
    DROP CONSTRAINT IF EXISTS accounts_platform_check;
ALTER TABLE accounts
    ADD CONSTRAINT accounts_platform_check CHECK (platform IN ('claude', 'gemini'));
ALTER TABLE accounts
    DROP CONSTRAINT IF EXISTS accounts_platform_auth_check;
ALTER TABLE accounts
    ADD CONSTRAINT accounts_platform_auth_check CHECK (CASE platform
        WHEN 'claude' THEN
            auth_type IN ('bearer', 'x_api_key')
            AND header_profile IN ('generic', 'anthropic_passthrough', 'claude_code_mimic')
        WHEN 'gemini' THEN
            auth_type IN ('x_goog_api_key', 'query_key', 'bearer')
            AND header_profile = 'generic'
            AND NOT append_beta_query
        ELSE false
    END);
ALTER TABLE usage_records
    DROP CONSTRAINT IF EXISTS usage_records_platform_check;
ALTER TABLE usage_records
    ADD CONSTRAINT usage_records_platform_check CHECK (platform IN ('claude', 'gemini')) NOT VALID;
ALTER TABLE model_capabilities
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'claude';
ALTER TABLE model_capabilities
    DROP CONSTRAINT IF EXISTS model_capabilities_platform_check;
ALTER TABLE model_capabilities
    ADD CONSTRAINT model_capabilities_platform_check CHECK (platform IN ('claude', 'gemini'));
ALTER TABLE model_capabilities
    DROP CONSTRAINT IF EXISTS model_capabilities_pkey;
ALTER TABLE model_capabilities
    ADD CONSTRAINT model_capabilities_pkey PRIMARY KEY (platform, model);
ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'claude';
ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS tier_threshold_tokens INTEGER;
ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS input_cost_per_token_above_threshold DOUBLE PRECISION;
ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS output_cost_per_token_above_threshold DOUBLE PRECISION;
ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS cache_read_input_token_cost_above_threshold DOUBLE PRECISION;
ALTER TABLE model_pricing
    DROP CONSTRAINT IF EXISTS model_pricing_platform_check;
ALTER TABLE model_pricing
    ADD CONSTRAINT model_pricing_platform_check CHECK (platform IN ('claude', 'gemini'));
ALTER TABLE model_pricing
    DROP CONSTRAINT IF EXISTS model_pricing_pkey;
ALTER TABLE model_pricing
    ADD CONSTRAINT model_pricing_pkey PRIMARY KEY (platform, model);
