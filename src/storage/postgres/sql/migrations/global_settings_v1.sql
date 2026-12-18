CREATE TABLE server_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    runtime_config_migration_version BIGINT,
    host TEXT,
    port BIGINT,
    tls_backend TEXT,
    compat_profile TEXT,
    active_route_scenario_id BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE access_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    proxy_url TEXT,
    proxy_username TEXT,
    proxy_password TEXT,
    admin_api_key TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE dispatch_limits (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    stream_pre_output_hold_secs BIGINT,
    inference_upstream_max_attempts BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE cache_limits (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    prompt_cache_target_read_ratio DOUBLE PRECISION,
    prompt_cache_token_scale DOUBLE PRECISION,
    prompt_cache_max_simulated_input_tokens BIGINT,
    prompt_cache_cap_jitter_min_tokens BIGINT,
    prompt_cache_cap_jitter_max_tokens BIGINT,
    prompt_cache_scale_min_input_tokens BIGINT,
    prompt_cache_max_entries_per_account BIGINT,
    prompt_cache_max_entries_global BIGINT,
    prompt_cache_entry_ttl_secs BIGINT,
    prompt_cache_estimated_bytes_limit BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE retention_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    usage_record_limit BIGINT,
    high_cache_threshold BIGINT,
    audit_log_retention_enabled BOOLEAN,
    audit_log_retention_days BIGINT,
    usage_record_retention_enabled BOOLEAN,
    usage_record_retention_days BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE scheduler_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    enabled BOOLEAN,
    global_max_concurrent_requests BIGINT,
    max_queued_requests BIGINT,
    capacity_mode TEXT,
    dispatch_max_wait_secs BIGINT,
    transient_failure_priority_penalty BIGINT,
    quality_aware_scheduling_enabled BOOLEAN,
    quality_ewma_alpha DOUBLE PRECISION,
    quality_sample_ttl_secs BIGINT,
    quality_min_samples BIGINT,
    quality_priority_weight DOUBLE PRECISION,
    quality_load_weight DOUBLE PRECISION,
    quality_error_weight DOUBLE PRECISION,
    quality_latency_weight DOUBLE PRECISION,
    quality_probation_weight DOUBLE PRECISION,
    quality_top_k BIGINT,
    degrade_window_secs BIGINT,
    degrade_error_rate_threshold DOUBLE PRECISION,
    degrade_probation_secs BIGINT,
    max_probation_secs BIGINT,
    probe_share_percent BIGINT,
    recovery_ramp_secs BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE retry_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    retry_max_attempts BIGINT,
    retry_status_codes INTEGER[],
    retry_on_network_error BOOLEAN,
    retry_on_protocol_error BOOLEAN,
    same_pool_retry_count BIGINT,
    same_pool_retry_status_codes INTEGER[],
    same_pool_retry_delay_ms BIGINT,
    stream_pre_output_retry_enabled BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE account_feature_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    fingerprint_probe_answer BOOLEAN,
    knowledge_ladder_answer BOOLEAN,
    server_tool_loop BOOLEAN,
    identity_guard BOOLEAN,
    structured_answer BOOLEAN,
    identity_answer BOOLEAN,
    seed_identity_prompt BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE health_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    auto_disable_enabled BOOLEAN,
    auto_disable_on_auth_error BOOLEAN,
    auto_disable_on_security_lock BOOLEAN,
    auto_disable_on_quota_exhausted BOOLEAN,
    auto_disable_on_misconfigured_endpoint BOOLEAN,
    auto_disable_failure_threshold BIGINT,
    auto_disable_window_secs BIGINT,
    auto_disable_duration_secs BIGINT,
    rate_limit_cooldown_secs BIGINT,
    server_error_cooldown_secs BIGINT,
    network_error_cooldown_secs BIGINT,
    protocol_error_cooldown_secs BIGINT,
    model_unavailable_cooldown_mode TEXT,
    model_unavailable_cooldown_secs BIGINT,
    auto_disable_on_channel_disabled BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE transport_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    request_timeout_secs BIGINT,
    stream_request_timeout_secs BIGINT,
    stream_idle_timeout_secs BIGINT,
    stream_first_output_timeout_secs BIGINT,
    stream_response_mode TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE projection_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    usage_projection_uplift_percent BIGINT,
    usage_projection_cost_floor_enabled BOOLEAN,
    usage_projection_cost_floor_margin_percent BIGINT,
    usage_projection_output_uplift_min_tokens BIGINT,
    usage_projection_output_uplift_percent BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE diagnostic_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    usage_debug_enabled BOOLEAN,
    usage_debug_dir TEXT,
    usage_debug_max_body_bytes BIGINT,
    usage_debug_max_files BIGINT,
    wire_debug_enabled BOOLEAN,
    wire_debug_dir TEXT,
    wire_debug_max_body_bytes BIGINT,
    wire_debug_max_files BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE admission_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    rpm BIGINT,
    max_concurrent_requests BIGINT,
    max_queued_requests BIGINT,
    queue_timeout_ms BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE cache_creation_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    enabled BOOLEAN,
    scope_mode TEXT,
    min_successful_requests_between_creation BIGINT,
    min_creation_interval_secs BIGINT,
    min_creation_delta_tokens BIGINT,
    max_creation_tokens_per_event BIGINT,
    creation_budget_window_secs BIGINT,
    max_creation_tokens_per_window BIGINT,
    expire_after_idle_secs BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE postgres_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    max_connections BIGINT,
    usage_max_connections BIGINT,
    migrate_on_start BOOLEAN,
    compress_usage_rollups_on_start BOOLEAN,
    url TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE scheduler_redis_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    key_prefix TEXT,
    url TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE observability_redis_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    key_prefix TEXT,
    url TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE injection_settings (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    apply_to_count_tokens BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE model_mapping_defaults (
    singleton BOOLEAN CHECK(singleton) NOT NULL,
    enabled BOOLEAN,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (singleton)
);

CREATE TABLE pool_capacity_limits (
    platform TEXT NOT NULL,
    global_max_concurrent_requests BIGINT,
    max_queued_requests BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (platform)
);

CREATE TABLE injection_defaults (
    injection_id TEXT NOT NULL,
    enabled BOOLEAN NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (injection_id)
);

CREATE TABLE injection_texts (
    text_key TEXT NOT NULL,
    content TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (text_key)
);

CREATE TABLE default_model_mappings (
    position INTEGER NOT NULL,
    enabled BOOLEAN NOT NULL,
    source TEXT NOT NULL,
    target TEXT NOT NULL,
    kind TEXT NOT NULL,
    note TEXT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (position)
);

CREATE TABLE request_api_key_secrets (
    secret_ref TEXT NOT NULL,
    secret TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (secret_ref)
);

CREATE TABLE request_api_keys (
    source TEXT CHECK(source IN ('primary','additional','policy')) NOT NULL,
    position INTEGER NOT NULL,
    secret_ref TEXT NOT NULL REFERENCES request_api_key_secrets(secret_ref) DEFERRABLE INITIALLY DEFERRED,
    key_id TEXT NOT NULL,
    name TEXT,
    enabled BOOLEAN,
    allowed_routes TEXT[],
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (source, position)
);

CREATE TABLE request_api_key_admission (
    position INTEGER NOT NULL,
    rpm BIGINT,
    max_concurrent_requests BIGINT,
    max_queued_requests BIGINT,
    queue_timeout_ms BIGINT,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (position)
);

CREATE TABLE request_api_key_limits (
    position INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    metric TEXT NOT NULL,
    period TEXT NOT NULL,
    limit_value DOUBLE PRECISION NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    PRIMARY KEY (position, ordinal)
);

CREATE TABLE default_feature_policies (
    LIKE route_feature_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_feature_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_missing_max_tokens_policies (
    LIKE route_missing_max_tokens_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_missing_max_tokens_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_reasoning_compat_policies (
    LIKE route_reasoning_compat_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_reasoning_compat_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_payload_guard_policies (
    LIKE route_payload_guard_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_payload_guard_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_payload_shaping_policies (
    LIKE route_payload_shaping_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_payload_shaping_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_image_processing_policies (
    LIKE route_image_processing_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_image_processing_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_usage_policies (
    LIKE route_usage_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template, policy_scope)
);
ALTER TABLE default_usage_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_usage_fields (
    LIKE route_usage_fields INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template, policy_scope, field_kind)
);
ALTER TABLE default_usage_fields
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_policies (
    LIKE route_cache_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_simulation_policies (
    LIKE route_cache_simulation_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_simulation_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_creation_controls (
    LIKE route_cache_creation_controls INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template, policy_scope)
);
ALTER TABLE default_cache_creation_controls
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_bounds_policies (
    LIKE route_cache_bounds_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_bounds_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_prefix_tool_policies (
    LIKE route_cache_prefix_tool_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_prefix_tool_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_stable_segment_policies (
    LIKE route_cache_stable_segment_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_stable_segment_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_hit_shaping_policies (
    LIKE route_cache_hit_shaping_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_hit_shaping_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_zero_usage_sides (
    LIKE route_cache_zero_usage_sides INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template, usage_side)
);
ALTER TABLE default_cache_zero_usage_sides
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_ttl_policies (
    LIKE route_cache_ttl_policies INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template)
);
ALTER TABLE default_cache_ttl_policies
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE default_cache_plus_usage_profiles (
    LIKE route_cache_plus_usage_profiles INCLUDING DEFAULTS INCLUDING CONSTRAINTS,
    template TEXT NOT NULL,
    PRIMARY KEY (template, profile_scope, field_kind)
);
ALTER TABLE default_cache_plus_usage_profiles
    DROP COLUMN set_id, DROP COLUMN route_id, DROP COLUMN IF EXISTS updated_at,
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;
