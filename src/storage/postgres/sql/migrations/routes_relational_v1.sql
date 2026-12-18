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
