
CREATE TABLE IF NOT EXISTS runtime_config (
    id TEXT PRIMARY KEY,
    config JSONB NOT NULL,
    version BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE runtime_config
    ADD COLUMN IF NOT EXISTS version BIGINT NOT NULL DEFAULT 1;


CREATE TABLE IF NOT EXISTS accounts (
    platform TEXT NOT NULL DEFAULT 'claude',
    tags TEXT[] NOT NULL DEFAULT '{}',
    proxy_url TEXT,
    cost_multiplier DOUBLE PRECISION NOT NULL DEFAULT 1,
    overrides JSONB NOT NULL DEFAULT '{}'::jsonb,
    id BIGSERIAL PRIMARY KEY,
    revision BIGINT NOT NULL DEFAULT 1,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    auth_type TEXT NOT NULL DEFAULT 'bearer',
    enabled BOOLEAN NOT NULL DEFAULT true,
    priority INTEGER NOT NULL DEFAULT 100,
    max_concurrent_requests INTEGER NOT NULL DEFAULT 10,
    usage_projection_mode TEXT NOT NULL DEFAULT 'current_path_policy',
    stream_response_mode TEXT,
    raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max' CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost')),
    skip_non_stream_usage_projection BOOLEAN NOT NULL DEFAULT false,
    auto_disable_policy TEXT NOT NULL DEFAULT 'inherit',
    pre_output_stream_retry_mode TEXT NOT NULL DEFAULT 'inherit',
    header_profile TEXT NOT NULL DEFAULT 'generic',
    append_beta_query BOOLEAN NOT NULL DEFAULT false,
    header_overrides JSONB NOT NULL DEFAULT '{}'::jsonb,
    wire_profile TEXT NOT NULL DEFAULT 'default',
    tls_profile TEXT NOT NULL DEFAULT 'default',
    auto_disabled BOOLEAN NOT NULL DEFAULT false,
    auto_disabled_reason TEXT,
    auto_disabled_at TIMESTAMPTZ,
    auto_disabled_until TIMESTAMPTZ,
    auto_disabled_last_error TEXT,
    normalize_model_version_dots BOOLEAN NOT NULL DEFAULT false,
    model_mapping_mode TEXT NOT NULL DEFAULT 'passthrough_mapping',
    model_mapping_require_match BOOLEAN NOT NULL DEFAULT false,
    model_mapping_rules JSONB NOT NULL DEFAULT '[]'::jsonb,
    model_filter_mode TEXT NOT NULL DEFAULT 'allowlist' CHECK (model_filter_mode IN ('allowlist','denylist')),
    supported_models JSONB NOT NULL DEFAULT '[]'::jsonb,
    route_mode TEXT NOT NULL DEFAULT 'allow_all',
    route_rules JSONB NOT NULL DEFAULT '[]'::jsonb,
    notes TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ
);

ALTER TABLE accounts ADD COLUMN IF NOT EXISTS model_filter_mode TEXT NOT NULL DEFAULT 'allowlist' CHECK (model_filter_mode IN ('allowlist','denylist'));

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auth_type TEXT NOT NULL DEFAULT 'bearer';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS enabled BOOLEAN NOT NULL DEFAULT true;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS priority INTEGER NOT NULL DEFAULT 100;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS max_concurrent_requests INTEGER NOT NULL DEFAULT 10;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS usage_projection_mode TEXT NOT NULL DEFAULT 'current_path_policy';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS stream_response_mode TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max' CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost'));
ALTER TABLE accounts DROP CONSTRAINT IF EXISTS accounts_raw_usage_source_check;
ALTER TABLE accounts ADD CONSTRAINT accounts_raw_usage_source_check
    CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost'));


ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS skip_non_stream_usage_projection BOOLEAN NOT NULL DEFAULT false;



ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disable_policy TEXT NOT NULL DEFAULT 'inherit';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS pre_output_stream_retry_mode TEXT NOT NULL DEFAULT 'inherit';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS header_profile TEXT NOT NULL DEFAULT 'generic';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS append_beta_query BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS header_overrides JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS wire_profile TEXT NOT NULL DEFAULT 'default';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS tls_profile TEXT NOT NULL DEFAULT 'default';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_reason TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_at TIMESTAMPTZ;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_until TIMESTAMPTZ;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_last_error TEXT;


ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS normalize_model_version_dots BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_mode TEXT NOT NULL DEFAULT 'passthrough_mapping';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_require_match BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_rules JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS supported_models JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS route_mode TEXT NOT NULL DEFAULT 'allow_all';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS route_rules JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS notes TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT now();

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_accounts_active_priority
    ON accounts (priority ASC, id ASC)
    WHERE deleted_at IS NULL AND enabled = true;

CREATE INDEX IF NOT EXISTS idx_accounts_auto_disabled
    ON accounts (auto_disabled, auto_disabled_until)
    WHERE deleted_at IS NULL;

-- accounts 仅保留旧库身份、稳定序列与导入按名查找。策略、凭据和运行状态从关系表读取。
-- 这些表不承载 JSONB 配置，数组、映射和覆盖项均按行保存。
CREATE TABLE IF NOT EXISTS upstream_targets (
    target_id BIGINT PRIMARY KEY,
    adapter_id TEXT NOT NULL,
    name TEXT NOT NULL,
    notes TEXT,
    tags TEXT[] NOT NULL DEFAULT '{}',
    base_url TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    priority INTEGER NOT NULL DEFAULT 100,
    max_concurrent_requests INTEGER NOT NULL DEFAULT 10,
    cost_multiplier DOUBLE PRECISION NOT NULL DEFAULT 1,
    revision BIGINT NOT NULL DEFAULT 1,
    deleted_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT upstream_targets_positive_concurrency CHECK (max_concurrent_requests > 0),
    CONSTRAINT upstream_targets_positive_cost CHECK (cost_multiplier > 0)
);
ALTER TABLE upstream_targets ADD COLUMN IF NOT EXISTS notes TEXT;

CREATE TABLE IF NOT EXISTS target_credentials (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    auth_type TEXT NOT NULL,
    secret_value TEXT NOT NULL DEFAULT '',
    secret_ref TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_transport_settings (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    request_timeout_secs BIGINT,
    stream_request_timeout_secs BIGINT,
    stream_idle_timeout_secs BIGINT,
    stream_first_output_timeout_secs BIGINT,
    wire_profile TEXT NOT NULL DEFAULT 'default',
    tls_profile TEXT NOT NULL DEFAULT 'default',
    proxy_url TEXT,
    header_profile TEXT NOT NULL DEFAULT 'generic',
    append_beta_query BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_retry_settings (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    same_pool_retry_count INTEGER,
    pre_output_stream_retry_mode TEXT NOT NULL DEFAULT 'inherit',
    auto_disable_policy TEXT NOT NULL DEFAULT 'inherit',
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
ALTER TABLE target_retry_settings
    ADD COLUMN IF NOT EXISTS auto_disable_policy TEXT NOT NULL DEFAULT 'inherit';

CREATE TABLE IF NOT EXISTS target_headers (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    normalized_name TEXT NOT NULL,
    original_name TEXT NOT NULL,
    header_value TEXT,
    secret_ref TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (target_id, normalized_name),
    CONSTRAINT target_headers_name_nonempty CHECK (btrim(normalized_name) <> '')
);

CREATE TABLE IF NOT EXISTS target_model_settings (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    filter_mode TEXT NOT NULL DEFAULT 'allowlist',
    mapping_mode TEXT NOT NULL DEFAULT 'passthrough_mapping',
    mapping_require_match BOOLEAN NOT NULL DEFAULT false,
    normalize_version_dots BOOLEAN NOT NULL DEFAULT false,
    has_token_limits BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE target_model_settings ADD COLUMN IF NOT EXISTS has_token_limits BOOLEAN NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS target_model_rules (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    rule_kind TEXT NOT NULL DEFAULT 'supported_model',
    pattern TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (target_id, position),
    CONSTRAINT target_model_rules_pattern_nonempty CHECK (btrim(pattern) <> '')
);

CREATE TABLE IF NOT EXISTS target_model_mappings (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    source_model TEXT NOT NULL,
    target_model TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    rule_kind TEXT NOT NULL DEFAULT 'alias',
    note TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (target_id, position),
    CONSTRAINT target_model_mappings_source_nonempty CHECK (btrim(source_model) <> ''),
    CONSTRAINT target_model_mappings_target_nonempty CHECK (btrim(target_model) <> '')
);

CREATE TABLE IF NOT EXISTS target_model_token_limits (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    source_pattern TEXT NOT NULL,
    min_max_tokens INTEGER NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (target_id, position)
);

CREATE TABLE IF NOT EXISTS target_usage_defaults (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    usage_projection_mode TEXT NOT NULL DEFAULT 'current_path_policy',
    raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max',
    stream_response_mode TEXT,
    cost_floor_enabled BOOLEAN,
    cost_floor_margin_percent INTEGER,
    uplift_percent INTEGER,
    output_uplift_min_tokens INTEGER,
    output_uplift_percent INTEGER,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_identity_defaults (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    identity_guard BOOLEAN,
    strip_antml_namespace BOOLEAN,
    flatten_system_prompt BOOLEAN,
    seed_identity_prompt BOOLEAN,
    fill_message_shape BOOLEAN,
    normalize_sse_framing BOOLEAN,
    substitute_thinking_signature BOOLEAN,
    degrade_document_blocks BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_route_policies (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    route_mode TEXT NOT NULL DEFAULT 'allow_all',
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_route_rules (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    route_pattern TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (target_id, position),
    CONSTRAINT target_route_rules_pattern_nonempty CHECK (btrim(route_pattern) <> '')
);

CREATE TABLE IF NOT EXISTS target_health_state (
    target_id BIGINT PRIMARY KEY REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    auto_disabled BOOLEAN NOT NULL DEFAULT false,
    auto_disabled_reason TEXT,
    auto_disabled_at TIMESTAMPTZ,
    auto_disabled_until TIMESTAMPTZ,
    auto_disabled_last_error TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS target_legacy_fields (
    target_id BIGINT NOT NULL REFERENCES upstream_targets(target_id) ON DELETE CASCADE,
    source_field TEXT NOT NULL,
    field_name TEXT NOT NULL,
    raw_value JSONB NOT NULL,
    PRIMARY KEY (target_id, source_field, field_name)
);

CREATE TABLE IF NOT EXISTS account_storage_migration_reports (
    report_id BIGSERIAL PRIMARY KEY,
    target_id BIGINT,
    issue_code TEXT NOT NULL,
    old_value_hash TEXT,
    normalized_value_hash TEXT,
    detail TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_account_storage_migration_report
    ON account_storage_migration_reports (target_id, issue_code, old_value_hash)
    WHERE target_id IS NOT NULL AND old_value_hash IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_upstream_targets_active_priority
    ON upstream_targets (priority ASC, target_id ASC)
    WHERE deleted_at IS NULL AND enabled = true;
CREATE INDEX IF NOT EXISTS idx_target_model_rules_pattern
    ON target_model_rules (target_id, pattern)
    WHERE enabled = true;
CREATE INDEX IF NOT EXISTS idx_target_route_rules_pattern
    ON target_route_rules (target_id, route_pattern)
    WHERE enabled = true;

CREATE OR REPLACE VIEW account_export_projection AS
SELECT t.target_id AS id, t.adapter_id AS platform, t.name, t.base_url,
       COALESCE(c.secret_value, '') AS api_key, COALESCE(c.auth_type, 'bearer') AS auth_type,
       t.enabled, t.priority, t.max_concurrent_requests,
       COALESCE(u.usage_projection_mode, 'pass_through') AS usage_projection_mode,
       u.stream_response_mode, COALESCE(u.raw_usage_source, 'legacy_max') AS raw_usage_source,
       COALESCE(m.filter_mode, 'allowlist') AS model_filter_mode,
       COALESCE(r.auto_disable_policy, 'inherit') AS auto_disable_policy,
       COALESCE(r.pre_output_stream_retry_mode, 'inherit') AS pre_output_stream_retry_mode,
       COALESCE(x.header_profile, 'generic') AS header_profile, COALESCE(x.append_beta_query, false) AS append_beta_query,
       COALESCE((SELECT jsonb_object_agg(h.original_name, h.header_value ORDER BY h.position)
                 FROM target_headers h WHERE h.target_id=t.target_id), '{}'::jsonb) AS header_overrides,
       COALESCE(x.wire_profile, 'default') AS wire_profile, COALESCE(x.tls_profile, 'default') AS tls_profile,
       COALESCE(hs.auto_disabled, false) AS auto_disabled, hs.auto_disabled_reason, hs.auto_disabled_at,
       hs.auto_disabled_until, hs.auto_disabled_last_error,
       COALESCE(m.normalize_version_dots, false) AS normalize_model_version_dots,
       COALESCE(m.mapping_mode, 'passthrough_mapping') AS model_mapping_mode,
       COALESCE(m.mapping_require_match, false) AS model_mapping_require_match,
       COALESCE((SELECT jsonb_agg(jsonb_build_object('source', mm.source_model, 'target', mm.target_model,
                    'enabled', mm.enabled, 'kind', mm.rule_kind, 'note', mm.note) ORDER BY mm.position)
                 FROM target_model_mappings mm WHERE mm.target_id=t.target_id), '[]'::jsonb) AS model_mapping_rules,
       COALESCE((SELECT jsonb_agg(mr.pattern ORDER BY mr.position)
                 FROM target_model_rules mr WHERE mr.target_id=t.target_id AND mr.enabled), '[]'::jsonb) AS supported_models,
       COALESCE(rp.route_mode, 'allow_all') AS route_mode,
       COALESCE((SELECT jsonb_agg(rr.route_pattern ORDER BY rr.position)
                 FROM target_route_rules rr WHERE rr.target_id=t.target_id AND rr.enabled), '[]'::jsonb) AS route_rules,
       t.tags, x.proxy_url, t.cost_multiplier, t.notes,
       COALESCE((SELECT jsonb_object_agg(l.field_name, l.raw_value)
                 FROM target_legacy_fields l
                 WHERE l.target_id=t.target_id AND l.source_field='overrides'), '{}'::jsonb)
       || jsonb_strip_nulls(jsonb_build_object(
           'requestTimeoutSecs', x.request_timeout_secs,
           'streamRequestTimeoutSecs', x.stream_request_timeout_secs,
           'streamIdleTimeoutSecs', x.stream_idle_timeout_secs,
           'streamFirstOutputTimeoutSecs', x.stream_first_output_timeout_secs,
           'samePoolRetryCount', r.same_pool_retry_count,
           'usageProjectionUpliftPercent', u.uplift_percent,
           'usageProjectionCostFloorEnabled', u.cost_floor_enabled,
           'usageProjectionCostFloorMarginPercent', u.cost_floor_margin_percent,
           'usageProjectionOutputUpliftMinTokens', u.output_uplift_min_tokens,
           'usageProjectionOutputUpliftPercent', u.output_uplift_percent,
           'identityGuard', i.identity_guard,
           'stripAntmlNamespace', i.strip_antml_namespace,
           'flattenSystemPrompt', i.flatten_system_prompt,
           'seedIdentityPrompt', i.seed_identity_prompt,
           'fillMessageShape', i.fill_message_shape,
           'normalizeSseFraming', i.normalize_sse_framing,
           'substituteThinkingSignature', i.substitute_thinking_signature,
           'degradeDocumentBlocks', i.degrade_document_blocks,
           'modelMinMaxTokens', CASE WHEN m.has_token_limits THEN
                 COALESCE((SELECT jsonb_agg(jsonb_build_object('source', ml.source_pattern,
                         'minMaxTokens', ml.min_max_tokens) ORDER BY ml.position)
                 FROM target_model_token_limits ml WHERE ml.target_id=t.target_id), '[]'::jsonb) END
       )) AS overrides,
       t.revision, t.created_at, t.updated_at, t.deleted_at
FROM upstream_targets t
JOIN target_credentials c USING (target_id)
JOIN target_transport_settings x USING (target_id)
JOIN target_retry_settings r USING (target_id)
JOIN target_model_settings m USING (target_id)
JOIN target_usage_defaults u USING (target_id)
JOIN target_route_policies rp USING (target_id)
JOIN target_health_state hs USING (target_id)
JOIN target_identity_defaults i USING (target_id);



CREATE TABLE IF NOT EXISTS usage_records (
    platform TEXT NOT NULL DEFAULT 'claude',
    id TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL,
    endpoint TEXT NOT NULL,
    stream BOOLEAN NOT NULL,
    model TEXT NOT NULL,
    conversation_id TEXT,
    account_id BIGINT,
    account_label TEXT,
    status TEXT NOT NULL,
    usage_source TEXT NOT NULL,
    total_input_tokens INTEGER NOT NULL,
    compat_input_tokens INTEGER NOT NULL,
    billable_input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_input_tokens INTEGER NOT NULL,
    cache_creation_input_tokens INTEGER NOT NULL,
    cache_creation_5m_input_tokens INTEGER NOT NULL,
    cache_creation_1h_input_tokens INTEGER NOT NULL,
    estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    pricing_available BOOLEAN NOT NULL DEFAULT false,
    pricing_model TEXT,
    duration_ms BIGINT NOT NULL DEFAULT 0,
    simulated BOOLEAN NOT NULL DEFAULT false,
    error_type TEXT,
    error_message TEXT,
    error_detail TEXT,
    data JSONB,
    deleted_at TIMESTAMPTZ,
    rollup_active BOOLEAN NOT NULL DEFAULT true,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS endpoint TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS stream BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS model TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS conversation_id TEXT,
    ADD COLUMN IF NOT EXISTS account_id BIGINT,
    ADD COLUMN IF NOT EXISTS account_label TEXT,
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'unknown',
    ADD COLUMN IF NOT EXISTS usage_source TEXT NOT NULL DEFAULT 'none',
    ADD COLUMN IF NOT EXISTS total_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS compat_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS output_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_read_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_5m_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_1h_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS pricing_available BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS pricing_model TEXT,
    ADD COLUMN IF NOT EXISTS duration_ms BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS error_type TEXT,
    ADD COLUMN IF NOT EXISTS error_message TEXT,
    ADD COLUMN IF NOT EXISTS error_detail TEXT,
    ADD COLUMN IF NOT EXISTS data JSONB,
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS rollup_active BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS request_api_key_id TEXT,
    ADD COLUMN IF NOT EXISTS credential_id BIGINT,
    ADD COLUMN IF NOT EXISTS credential_label TEXT,
    ADD COLUMN IF NOT EXISTS target_id BIGINT,
    ADD COLUMN IF NOT EXISTS target_name TEXT,
    ADD COLUMN IF NOT EXISTS route_kind TEXT,
    ADD COLUMN IF NOT EXISTS route_subtype TEXT,
    ADD COLUMN IF NOT EXISTS route_prefix TEXT,
    ADD COLUMN IF NOT EXISTS route_id BIGINT,
    ADD COLUMN IF NOT EXISTS requested_max_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS downstream_stop_reason TEXT,
    ADD COLUMN IF NOT EXISTS route_id BIGINT,
    ADD COLUMN IF NOT EXISTS requested_max_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS downstream_stop_reason TEXT,
    ADD COLUMN IF NOT EXISTS config_generation BIGINT,
    ADD COLUMN IF NOT EXISTS upstream_model TEXT,
    ADD COLUMN IF NOT EXISTS external_outbound_model TEXT,
    ADD COLUMN IF NOT EXISTS upstream_response_model TEXT,
    ADD COLUMN IF NOT EXISTS model_resolution_source TEXT,
    ADD COLUMN IF NOT EXISTS model_resolution_note TEXT,
    ADD COLUMN IF NOT EXISTS first_token_latency_ms BIGINT,
    ADD COLUMN IF NOT EXISTS response_latency_ms BIGINT,
    ADD COLUMN IF NOT EXISTS usage_projection_applied BOOLEAN,
    ADD COLUMN IF NOT EXISTS error_status_code INTEGER,
    ADD COLUMN IF NOT EXISTS error_source TEXT,
    ADD COLUMN IF NOT EXISTS error_id TEXT,
    ADD COLUMN IF NOT EXISTS raw_usage_source TEXT,
    ADD COLUMN IF NOT EXISTS legacy_platform_present BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS structured_version SMALLINT NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS usage_attempts (
    request_id TEXT NOT NULL REFERENCES usage_records(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    target_id BIGINT,
    target_name TEXT,
    outbound_model TEXT,
    status INTEGER,
    action TEXT NOT NULL,
    duration_ms BIGINT NOT NULL DEFAULT 0,
    error_type TEXT,
    error_message TEXT,
    raw_upstream_error JSONB,
    PRIMARY KEY (request_id, ordinal)
);

CREATE TABLE IF NOT EXISTS usage_billing (
    request_id TEXT PRIMARY KEY REFERENCES usage_records(id) ON DELETE CASCADE,
    raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    cost_floor_applied BOOLEAN NOT NULL DEFAULT false,
    pricing_available BOOLEAN NOT NULL DEFAULT false,
    pricing_model TEXT,
    raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max',
    usage_projection_mode TEXT NOT NULL DEFAULT 'off',
    usage_projection_applied BOOLEAN NOT NULL DEFAULT false,
    usage_estimated BOOLEAN NOT NULL DEFAULT false,
    usage_estimate_reason TEXT,
    request_input_tokens INTEGER,
    stream_response_mode TEXT,
    usage_candidate_path TEXT,
    body_usage_projection_applied BOOLEAN NOT NULL DEFAULT false,
    reported_cost_present BOOLEAN NOT NULL DEFAULT true,
    raw_cost_present BOOLEAN NOT NULL DEFAULT true
);

CREATE TABLE IF NOT EXISTS usage_token_snapshots (
    request_id TEXT NOT NULL REFERENCES usage_records(id) ON DELETE CASCADE,
    basis TEXT NOT NULL,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    billable_input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_input_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_input_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_5m_input_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_1h_input_tokens INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (request_id, basis)
);

CREATE TABLE IF NOT EXISTS usage_latency_details (
    request_id TEXT PRIMARY KEY REFERENCES usage_records(id) ON DELETE CASCADE,
    upstream_header_ms BIGINT,
    downstream_first_byte_ms BIGINT,
    first_upstream_chunk_ms BIGINT,
    first_output_delta_ms BIGINT,
    first_thinking_delta_ms BIGINT,
    first_visible_text_delta_ms BIGINT,
    stream_retry_attempts BIGINT,
    terminal_reason TEXT,
    upstream_message_status TEXT,
    trace JSONB NOT NULL DEFAULT '{}'::jsonb
);

CREATE TABLE IF NOT EXISTS usage_error_details (
    request_id TEXT PRIMARY KEY REFERENCES usage_records(id) ON DELETE CASCADE,
    upstream_error_type TEXT,
    upstream_error_message TEXT,
    upstream_error_detail TEXT,
    upstream_error_id TEXT,
    upstream_error_source TEXT,
    upstream_error_status_code INTEGER,
    public_error_type TEXT,
    public_error_message TEXT,
    public_error_status_code INTEGER,
    raw_upstream_error JSONB,
    metadata JSONB
);

CREATE TABLE IF NOT EXISTS usage_artifacts (
    request_id TEXT NOT NULL REFERENCES usage_records(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    source TEXT,
    format_version TEXT,
    payload BYTEA,
    payload_json JSONB,
    size_bytes BIGINT,
    truncated BOOLEAN NOT NULL DEFAULT false,
    missing BOOLEAN NOT NULL DEFAULT false,
    expires_at TIMESTAMPTZ,
    PRIMARY KEY (request_id, kind, ordinal)
);

CREATE TABLE IF NOT EXISTS usage_cleanup_watermarks (
    scope TEXT PRIMARY KEY,
    cutoff_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS usage_cleanup_jobs (
    job_id TEXT PRIMARY KEY,
    mode TEXT NOT NULL CHECK (mode IN ('soft_delete', 'hard_delete')),
    include_summary BOOLEAN NOT NULL DEFAULT false,
    cutoff_at TIMESTAMPTZ NOT NULL,
    batch_size INTEGER NOT NULL CHECK (batch_size > 0 AND batch_size <= 10000),
    max_batches INTEGER NOT NULL CHECK (max_batches > 0 AND max_batches <= 10000),
    max_rows BIGINT CHECK (max_rows IS NULL OR max_rows >= 0),
    pause_ms_between_batches BIGINT NOT NULL CHECK (
        pause_ms_between_batches >= 0 AND pause_ms_between_batches <= 10000
    ),
    status TEXT NOT NULL CHECK (
        status IN ('queued', 'running', 'paused', 'completed', 'cancelled', 'failed')
    ),
    phase TEXT NOT NULL DEFAULT 'postgres' CHECK (
        phase IN ('postgres', 'redis_admin_cache', 'redis_snapshots', 'complete')
    ),
    matched_rows BIGINT,
    remaining_rows BIGINT,
    processed_rows BIGINT NOT NULL DEFAULT 0,
    last_batch_rows BIGINT NOT NULL DEFAULT 0,
    batches INTEGER NOT NULL DEFAULT 0,
    cancel_requested BOOLEAN NOT NULL DEFAULT false,
    stop_reason TEXT,
    last_error TEXT,
    redis_deleted_keys BIGINT NOT NULL DEFAULT 0,
    redis_delete_commands BIGINT NOT NULL DEFAULT 0,
    redis_max_command_keys INTEGER NOT NULL DEFAULT 0,
    redis_scan_passes INTEGER NOT NULL DEFAULT 0,
    redis_used_del_fallback BOOLEAN NOT NULL DEFAULT false,
    redis_pass_limit_reached BOOLEAN NOT NULL DEFAULT false,
    lease_owner TEXT,
    lease_until TIMESTAMPTZ,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_single_active
    ON usage_cleanup_jobs ((1))
    WHERE status IN ('queued', 'running');
CREATE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_started
    ON usage_cleanup_jobs (started_at DESC, job_id DESC);
CREATE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_recovery
    ON usage_cleanup_jobs (status, lease_until, started_at)
    WHERE status IN ('queued', 'running');

CREATE TABLE IF NOT EXISTS usage_rollup_totals (
    dimension TEXT NOT NULL,
    dimension_key TEXT NOT NULL,
    dimension_label TEXT,
    requests BIGINT NOT NULL DEFAULT 0,
    success_requests BIGINT NOT NULL DEFAULT 0,
    error_requests BIGINT NOT NULL DEFAULT 0,
    stream_requests BIGINT NOT NULL DEFAULT 0,
    non_stream_requests BIGINT NOT NULL DEFAULT 0,
    priced_requests BIGINT NOT NULL DEFAULT 0,
    unpriced_requests BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    simulated_requests BIGINT NOT NULL DEFAULT 0,
    upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    total_input_tokens BIGINT NOT NULL DEFAULT 0,
    billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_output_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    account_requests BIGINT NOT NULL DEFAULT 0,
    account_priced_requests BIGINT NOT NULL DEFAULT 0,
    account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    duration_ms_count BIGINT NOT NULL DEFAULT 0,
    duration_ms_max BIGINT NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (dimension, dimension_key)
);

ALTER TABLE usage_rollup_totals
    ADD COLUMN IF NOT EXISTS dimension_label TEXT,
    ADD COLUMN IF NOT EXISTS requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS success_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS error_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS non_stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    ADD COLUMN IF NOT EXISTS total_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_output_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    ADD COLUMN IF NOT EXISTS account_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_count BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_max BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE IF NOT EXISTS usage_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    dimension TEXT NOT NULL,
    dimension_key TEXT NOT NULL,
    dimension_label TEXT,
    requests BIGINT NOT NULL DEFAULT 0,
    success_requests BIGINT NOT NULL DEFAULT 0,
    error_requests BIGINT NOT NULL DEFAULT 0,
    stream_requests BIGINT NOT NULL DEFAULT 0,
    non_stream_requests BIGINT NOT NULL DEFAULT 0,
    priced_requests BIGINT NOT NULL DEFAULT 0,
    unpriced_requests BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    simulated_requests BIGINT NOT NULL DEFAULT 0,
    upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    total_input_tokens BIGINT NOT NULL DEFAULT 0,
    billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_output_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    account_requests BIGINT NOT NULL DEFAULT 0,
    account_priced_requests BIGINT NOT NULL DEFAULT 0,
    account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    duration_ms_count BIGINT NOT NULL DEFAULT 0,
    duration_ms_max BIGINT NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, dimension, dimension_key)
);

ALTER TABLE usage_rollup_time_buckets
    ADD COLUMN IF NOT EXISTS dimension_label TEXT,
    ADD COLUMN IF NOT EXISTS requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS success_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS error_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS non_stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    ADD COLUMN IF NOT EXISTS total_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_output_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    ADD COLUMN IF NOT EXISTS account_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_count BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_max BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE IF NOT EXISTS usage_cache_read_totals (
    cache_read_input_tokens INTEGER NOT NULL PRIMARY KEY,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS usage_cache_read_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    cache_read_input_tokens INTEGER NOT NULL,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, cache_read_input_tokens)
);

CREATE TABLE IF NOT EXISTS usage_duration_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    duration_ms INTEGER NOT NULL,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, duration_ms)
);

CREATE TABLE IF NOT EXISTS model_pricing (
    model TEXT PRIMARY KEY,
    input_cost_per_token DOUBLE PRECISION NOT NULL,
    output_cost_per_token DOUBLE PRECISION NOT NULL,
    cache_creation_input_token_cost DOUBLE PRECISION NOT NULL,
    cache_read_input_token_cost DOUBLE PRECISION NOT NULL,
    source TEXT NOT NULL,
    source_url TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS cache_creation_1h_input_token_cost DOUBLE PRECISION NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS model_pricing_sync_status (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    source_url TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    model_count INTEGER NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS model_capabilities (
    listed BOOLEAN NOT NULL DEFAULT true,
    model TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    description TEXT,
    max_input_tokens INTEGER,
    max_output_tokens INTEGER,
    supports_prompt_caching BOOLEAN,
    supported_input_types TEXT[] NOT NULL DEFAULT '{}',
    source TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS model_capabilities_sync_status (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    model_count INTEGER NOT NULL DEFAULT 0,





    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);







CREATE TABLE IF NOT EXISTS account_quality_samples (
    account_id BIGINT NOT NULL,
    sampled_at TIMESTAMPTZ NOT NULL,
    recent_error_rate DOUBLE PRECISION NOT NULL DEFAULT 0,
    ttft_ewma_ms DOUBLE PRECISION,
    latency_ewma_ms DOUBLE PRECISION,
    sample_count BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, sampled_at)
);

CREATE INDEX IF NOT EXISTS idx_account_quality_samples_sampled_at
    ON account_quality_samples (sampled_at);

CREATE TABLE IF NOT EXISTS admin_audit_logs (
    id BIGSERIAL PRIMARY KEY,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    object_type TEXT NOT NULL,
    object_id TEXT,
    success BOOLEAN NOT NULL,
    error_message TEXT,
    detail JSONB NOT NULL DEFAULT '{}'::jsonb,
    account_event TEXT,
    account_source TEXT,
    platform TEXT,
    target_label TEXT,
    credential_label TEXT,
    resource_revision BIGINT,
    config_generation BIGINT,
    structured_version SMALLINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE admin_audit_logs
    ADD COLUMN IF NOT EXISTS account_event TEXT,
    ADD COLUMN IF NOT EXISTS account_source TEXT,
    ADD COLUMN IF NOT EXISTS platform TEXT,
    ADD COLUMN IF NOT EXISTS target_label TEXT,
    ADD COLUMN IF NOT EXISTS credential_label TEXT,
    ADD COLUMN IF NOT EXISTS resource_revision BIGINT,
    ADD COLUMN IF NOT EXISTS config_generation BIGINT,
    ADD COLUMN IF NOT EXISTS structured_version SMALLINT NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_created_at
    ON admin_audit_logs (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_action_created
    ON admin_audit_logs (action, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_platform_event_created
    ON admin_audit_logs (platform, account_event, created_at DESC)
    WHERE account_event IS NOT NULL;

CREATE TABLE IF NOT EXISTS route_scenarios (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    content JSONB NOT NULL DEFAULT '{}'::jsonb,
    revision BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Route configuration is stored by resource. The legacy runtime_config row remains
-- readable while this migration is rolled out.
CREATE TABLE IF NOT EXISTS route_sets (
    set_id BIGINT PRIMARY KEY,
    kind TEXT NOT NULL DEFAULT 'active',
    revision BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT route_sets_kind_check CHECK (kind IN ('active', 'scenario'))
);

INSERT INTO route_sets (set_id, kind)
VALUES (1, 'active')
ON CONFLICT (set_id) DO NOTHING;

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

CREATE TABLE IF NOT EXISTS routes (
    set_id BIGINT NOT NULL REFERENCES route_sets(set_id) ON DELETE CASCADE,
    route_id BIGINT NOT NULL,
    normalized_prefix TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    platform TEXT NOT NULL DEFAULT 'claude',
    enabled BOOLEAN NOT NULL DEFAULT true,
    position INTEGER NOT NULL DEFAULT 0,
    target_mode TEXT NOT NULL DEFAULT 'allow_all',
    target_match_all BOOLEAN NOT NULL DEFAULT false,
    model_mode TEXT NOT NULL DEFAULT 'allow_all',
    model_match_all BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (set_id, route_id),
    UNIQUE (set_id, normalized_prefix) DEFERRABLE INITIALLY DEFERRED,
    CONSTRAINT routes_target_mode_check CHECK (target_mode IN ('allow_all', 'allow_list', 'deny_list')),
    CONSTRAINT routes_model_mode_check CHECK (model_mode IN ('allow_all', 'allow_list', 'deny_list')),
    CONSTRAINT routes_prefix_nonempty CHECK (btrim(normalized_prefix) <> '')
);

CREATE INDEX IF NOT EXISTS idx_routes_active_prefix
    ON routes (set_id, normalized_prefix);

CREATE TABLE IF NOT EXISTS route_target_rules (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    position INTEGER NOT NULL,
    target_id BIGINT,
    match_all BOOLEAN NOT NULL DEFAULT false,
    enabled BOOLEAN NOT NULL DEFAULT true,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (set_id, route_id, position),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_target_rule_value_check CHECK (match_all OR target_id IS NOT NULL)
);

CREATE TABLE IF NOT EXISTS route_model_rules (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    position INTEGER NOT NULL,
    rule_kind TEXT NOT NULL DEFAULT 'supported_model',
    pattern TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT true,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (set_id, route_id, position),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_model_rule_pattern_nonempty CHECK (btrim(pattern) <> '')
);

CREATE TABLE IF NOT EXISTS route_injection_items (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    injection_id TEXT NOT NULL,
    enabled BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (set_id, route_id, injection_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_injection_id_nonempty CHECK (btrim(injection_id) <> '')
);

CREATE TABLE IF NOT EXISTS route_retry_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    max_attempts BIGINT NOT NULL CHECK (max_attempts BETWEEN 0 AND 4294967295),
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS config_changes (
    generation BIGINT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id BIGINT NOT NULL,
    operation TEXT NOT NULL CHECK (operation IN ('insert','update','delete')),
    resource_revision BIGINT NOT NULL,
    PRIMARY KEY (generation, resource_type, resource_id)
);

CREATE TABLE IF NOT EXISTS route_feature_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    missing_max_tokens_state TEXT NOT NULL DEFAULT 'inherit',
    reasoning_compat_state TEXT NOT NULL DEFAULT 'inherit',
    history_sanitize BOOLEAN,
    thinking_model_name BOOLEAN,
    thinking_trigger TEXT,
    return_request_model BOOLEAN,
    payload_guard_state TEXT NOT NULL DEFAULT 'inherit',
    payload_shaping_state TEXT NOT NULL DEFAULT 'inherit',
    image_processing_state TEXT NOT NULL DEFAULT 'inherit',
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_feature_missing_tokens_state_check CHECK (missing_max_tokens_state IN ('inherit', 'clear', 'set')),
    CONSTRAINT route_feature_reasoning_state_check CHECK (reasoning_compat_state IN ('inherit', 'clear', 'set')),
    CONSTRAINT route_feature_payload_guard_state_check CHECK (payload_guard_state IN ('inherit', 'clear', 'set')),
    CONSTRAINT route_feature_payload_shaping_state_check CHECK (payload_shaping_state IN ('inherit', 'clear', 'set')),
    CONSTRAINT route_feature_image_processing_state_check CHECK (image_processing_state IN ('inherit', 'clear', 'set')),
    CONSTRAINT route_feature_thinking_trigger_check CHECK (thinking_trigger IS NULL OR thinking_trigger IN ('real_request', 'always', 'off'))
);

CREATE TABLE IF NOT EXISTS route_missing_max_tokens_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    policy TEXT NOT NULL,
    default_value INTEGER NOT NULL,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_missing_max_tokens_policy_check CHECK (policy IN ('reject', 'default_value')),
    CONSTRAINT route_missing_max_tokens_default_check CHECK (default_value BETWEEN 1 AND 200000)
);

CREATE TABLE IF NOT EXISTS route_reasoning_compat_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    drop_effort_none BOOLEAN NOT NULL,
    thinking_type_aliases BOOLEAN NOT NULL,
    repair_thinking_budget BOOLEAN NOT NULL,
    normalize_message_roles BOOLEAN NOT NULL,
    normalize_message_content BOOLEAN NOT NULL,
    normalize_effort_case BOOLEAN NOT NULL,
    drop_unknown_effort BOOLEAN NOT NULL,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_payload_guard_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    enabled BOOLEAN NOT NULL,
    mode TEXT NOT NULL,
    max_bytes BIGINT NOT NULL,
    safety_margin_bytes BIGINT NOT NULL,
    trim_history BOOLEAN NOT NULL,
    external_enabled BOOLEAN NOT NULL,
    too_long_handling TEXT NOT NULL,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_payload_guard_mode_check CHECK (mode IN ('preemptive', 'on_too_long')),
    CONSTRAINT route_payload_guard_too_long_check CHECK (too_long_handling IN ('client_compaction', 'trim_retry'))
);

CREATE TABLE IF NOT EXISTS route_payload_shaping_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    enabled BOOLEAN NOT NULL,
    truncate_historical_tool_results BOOLEAN NOT NULL,
    historical_tool_result_max_chars BIGINT NOT NULL,
    historical_tool_result_head_lines BIGINT NOT NULL,
    historical_tool_result_tail_lines BIGINT NOT NULL,
    discard_historical_thinking BOOLEAN NOT NULL,
    compress_tool_definitions BOOLEAN NOT NULL,
    tool_definitions_budget_bytes BIGINT NOT NULL,
    tool_description_max_chars BIGINT NOT NULL,
    tool_schema_annotation_max_chars BIGINT NOT NULL,
    web_fetch_trim_enabled BOOLEAN NOT NULL,
    web_fetch_body_max_chars BIGINT NOT NULL,
    fit_current_payload_to_budget BOOLEAN NOT NULL,
    truncate_current_tool_results BOOLEAN NOT NULL,
    current_tool_result_max_chars BIGINT NOT NULL,
    truncate_current_user_content BOOLEAN NOT NULL,
    current_user_content_max_chars BIGINT NOT NULL,
    truncate_current_documents BOOLEAN NOT NULL,
    current_document_max_chars BIGINT NOT NULL,
    truncate_current_images BOOLEAN NOT NULL,
    current_images_max_bytes BIGINT NOT NULL,
    oversized_image_handling TEXT NOT NULL,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_payload_shaping_oversized_image_check CHECK (oversized_image_handling IN ('drop-with-placeholder', 'reject'))
);

CREATE TABLE IF NOT EXISTS route_image_processing_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    mode TEXT NOT NULL,
    safe_materialize_file_sources BOOLEAN NOT NULL,
    safe_download_remote_sources BOOLEAN NOT NULL,
    safe_normalize_base64_media_types BOOLEAN NOT NULL,
    resize_enabled BOOLEAN NOT NULL,
    resize_max_long_side BIGINT NOT NULL,
    resize_max_bytes BIGINT NOT NULL,
    resize_jpeg_quality INTEGER NOT NULL,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_image_processing_mode_check CHECK (mode IN ('safe', 'light')),
    CONSTRAINT route_image_processing_quality_check CHECK (resize_jpeg_quality BETWEEN 1 AND 100)
);

CREATE TABLE IF NOT EXISTS route_usage_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    policy_scope TEXT NOT NULL DEFAULT 'route',
    enabled BOOLEAN,
    skip_non_stream_usage_projection BOOLEAN,
    strict_cache_eligibility_stream BOOLEAN,
    strict_cache_eligibility_non_stream BOOLEAN,
    final_cache_read_max_tokens INTEGER,
    final_cache_read_jitter_min_tokens INTEGER,
    final_cache_read_jitter_max_tokens INTEGER,
    final_cache_creation_max_tokens INTEGER,
    final_cache_creation_jitter_min_tokens INTEGER,
    final_cache_creation_jitter_max_tokens INTEGER,
    final_output_guard_enabled BOOLEAN,
    output_uplift_min_tokens INTEGER,
    output_uplift_percent INTEGER,
    final_output_max_tokens INTEGER,
    final_output_jitter_min_tokens INTEGER,
    final_output_jitter_max_tokens INTEGER,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (set_id, route_id, policy_scope),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_usage_scope_check CHECK (policy_scope IN ('route', 'cache'))
);

CREATE TABLE IF NOT EXISTS route_usage_fields (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    policy_scope TEXT NOT NULL,
    field_kind TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'preserve',
    max_tokens INTEGER NOT NULL DEFAULT 0,
    target_tokens INTEGER NOT NULL DEFAULT 0,
    normal_max_multiplier DOUBLE PRECISION NOT NULL DEFAULT 1.1,
    move_delta_to_cache_read BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (set_id, route_id, policy_scope, field_kind),
    FOREIGN KEY (set_id, route_id, policy_scope)
        REFERENCES route_usage_policies(set_id, route_id, policy_scope) ON DELETE CASCADE,
    CONSTRAINT route_usage_field_scope_check CHECK (policy_scope IN ('route', 'cache')),
    CONSTRAINT route_usage_field_kind_check CHECK (field_kind IN ('input', 'output', 'cache_read', 'cache_creation')),
    CONSTRAINT route_usage_field_mode_check CHECK (mode IN ('raw', 'preserve', 'sample-max', 'sample-target'))
);

CREATE TABLE IF NOT EXISTS route_cache_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    cache_type TEXT,
    route_namespace BOOLEAN,
    prefix_tool_plus_coverage_ratio DOUBLE PRECISION,
    prefix_tool_plus_max_coverage_tokens INTEGER,
    prefix_tool_plus_incremental_create_enabled BOOLEAN,
    prefix_tool_plus_cache_current_user_stable_prefix BOOLEAN,
    prefix_tool_plus_current_user_stable_prefix_max_tokens INTEGER,
    prefix_tool_plus_suppressed_creation_target TEXT,
    prefix_tool_plus_non_stream_mode TEXT,
    prefix_tool_plus_small_request_enabled BOOLEAN,
    prefix_tool_plus_small_request_max_input_tokens INTEGER,
    prefix_tool_plus_small_request_disable_cache BOOLEAN,
    prefix_tool_plus_small_request_mode TEXT,
    cold_request_guard_enabled BOOLEAN,
    cold_request_guard_present BOOLEAN NOT NULL DEFAULT false,
    zero_usage_repair_present BOOLEAN NOT NULL DEFAULT false,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_cache_suppressed_target_check CHECK (prefix_tool_plus_suppressed_creation_target IS NULL OR prefix_tool_plus_suppressed_creation_target IN ('input', 'cache_read', 'drop')),
    CONSTRAINT route_cache_non_stream_mode_check CHECK (prefix_tool_plus_non_stream_mode IS NULL OR prefix_tool_plus_non_stream_mode IN ('inherit', 'custom', 'raw')),
    CONSTRAINT route_cache_small_request_mode_check CHECK (prefix_tool_plus_small_request_mode IS NULL OR prefix_tool_plus_small_request_mode IN ('inherit', 'custom', 'raw'))
);

CREATE TABLE IF NOT EXISTS route_cache_simulation_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    enabled BOOLEAN,
    target_read_ratio DOUBLE PRECISION,
    token_scale DOUBLE PRECISION,
    max_simulated_input_tokens INTEGER,
    cap_jitter_min_tokens INTEGER,
    cap_jitter_max_tokens INTEGER,
    scale_min_input_tokens INTEGER,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_cache_creation_controls (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    policy_scope TEXT NOT NULL,
    enabled BOOLEAN,
    scope_mode TEXT,
    min_successful_requests_between_creation INTEGER,
    min_creation_interval_secs BIGINT,
    min_creation_delta_tokens INTEGER,
    max_creation_tokens_per_event INTEGER,
    creation_budget_window_secs BIGINT,
    max_creation_tokens_per_window INTEGER,
    expire_after_idle_secs BIGINT,
    PRIMARY KEY (set_id, route_id, policy_scope),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_cache_creation_control_scope_check CHECK (policy_scope IN ('cache', 'prefix_tool_plus')),
    CONSTRAINT route_cache_creation_control_mode_check CHECK (scope_mode IS NULL OR scope_mode IN ('credential_conversation_model', 'conversation_model'))
);

CREATE TABLE IF NOT EXISTS route_cache_bounds_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    max_entries_per_account BIGINT,
    max_entries_global BIGINT,
    entry_ttl_secs BIGINT,
    estimated_bytes_limit BIGINT,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_cache_prefix_tool_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    coverage_ratio DOUBLE PRECISION,
    max_coverage_tokens INTEGER,
    incremental_create_enabled BOOLEAN,
    max_new_creation_tokens_per_request INTEGER,
    cache_current_user_stable_prefix BOOLEAN,
    current_user_stable_prefix_max_tokens INTEGER,
    reported_input_min_tokens INTEGER,
    reported_input_max_tokens INTEGER,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_cache_stable_segment_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    coverage_ratio DOUBLE PRECISION,
    max_coverage_tokens INTEGER,
    min_total_input_tokens INTEGER,
    min_segment_tokens INTEGER,
    incremental_create_enabled BOOLEAN,
    max_new_creation_tokens_per_request INTEGER,
    include_tools BOOLEAN,
    include_system BOOLEAN,
    include_history BOOLEAN,
    history_message_limit BIGINT,
    honor_explicit_cache_control BOOLEAN,
    auto_cache_system BOOLEAN,
    auto_cache_tools BOOLEAN,
    auto_cache_history_message_ends BOOLEAN,
    cache_current_user_stable_prefix BOOLEAN,
    current_user_stable_prefix_max_tokens INTEGER,
    default_ttl_secs BIGINT,
    extended_ttl_secs BIGINT,
    reported_input_min_tokens INTEGER,
    reported_input_max_tokens INTEGER,
    token_scale DOUBLE PRECISION,
    max_simulated_input_tokens INTEGER,
    cap_jitter_min_tokens INTEGER,
    cap_jitter_max_tokens INTEGER,
    scale_min_input_tokens INTEGER,
    output_uplift_percent INTEGER,
    output_uplift_min_tokens INTEGER,
    final_cache_read_max_tokens INTEGER,
    final_cache_read_jitter_min_tokens INTEGER,
    final_cache_read_jitter_max_tokens INTEGER,
    final_cache_creation_max_tokens INTEGER,
    final_cache_creation_jitter_min_tokens INTEGER,
    final_cache_creation_jitter_max_tokens INTEGER,
    final_output_max_tokens INTEGER,
    final_output_jitter_min_tokens INTEGER,
    final_output_jitter_max_tokens INTEGER,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_cache_hit_shaping_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    enabled BOOLEAN,
    target_hit_ratio DOUBLE PRECISION,
    ratio_jitter DOUBLE PRECISION,
    min_cache_read_tokens INTEGER,
    min_cache_creation_tokens INTEGER,
    min_cost_ratio DOUBLE PRECISION,
    max_read_multiplier DOUBLE PRECISION,
    min_creation_ratio DOUBLE PRECISION,
    read_aware_cost_floor BOOLEAN,
    cost_floor_top_up_input BOOLEAN,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS route_cache_zero_usage_sides (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    usage_side TEXT NOT NULL,
    enabled BOOLEAN,
    fallback TEXT,
    min_tokens INTEGER,
    max_tokens INTEGER,
    ratio_percent DOUBLE PRECISION,
    PRIMARY KEY (set_id, route_id, usage_side),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_cache_zero_usage_side_check CHECK (usage_side IN ('input', 'output')),
    CONSTRAINT route_cache_zero_usage_fallback_check CHECK (fallback IS NULL OR fallback IN ('keep', 'range', 'ratio'))
);

CREATE TABLE IF NOT EXISTS route_cache_ttl_policies (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    account_mode TEXT,
    PRIMARY KEY (set_id, route_id),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_cache_ttl_mode_check CHECK (account_mode IS NULL OR account_mode IN ('follow_request_default_5m', 'follow_request_default_1h', 'force_5m', 'force_1h', 'upstream_then_request_default_5m'))
);

CREATE TABLE IF NOT EXISTS route_cache_plus_usage_profiles (
    set_id BIGINT NOT NULL,
    route_id BIGINT NOT NULL,
    profile_scope TEXT NOT NULL,
    profile_mode TEXT,
    cap_overflow_to_input BOOLEAN,
    min_cost_ratio DOUBLE PRECISION,
    field_kind TEXT NOT NULL,
    multiplier DOUBLE PRECISION,
    jitter_ratio DOUBLE PRECISION,
    min_tokens INTEGER,
    max_tokens INTEGER,
    max_jitter_tokens INTEGER,
    PRIMARY KEY (set_id, route_id, profile_scope, field_kind),
    FOREIGN KEY (set_id, route_id) REFERENCES routes(set_id, route_id) ON DELETE CASCADE,
    CONSTRAINT route_cache_plus_profile_scope_check CHECK (profile_scope IN ('default', 'non_stream', 'small_request')),
    CONSTRAINT route_cache_plus_profile_mode_check CHECK (profile_mode IS NULL OR profile_mode IN ('inherit', 'custom', 'raw')),
    CONSTRAINT route_cache_plus_profile_field_check CHECK (field_kind IN ('input', 'output', 'cache_read', 'cache_creation'))
);
