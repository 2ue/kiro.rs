#[allow(unused_imports)]
use super::*;
pub(crate) use crate::common::serde_defaults::default_true;

pub(crate) fn default_tls_backend() -> TlsBackend {
    TlsBackend::Rustls
}

pub const STREAM_PRE_OUTPUT_HOLD_MAX_SECS: u64 = 60;

pub(crate) fn default_stream_pre_output_hold_secs() -> u64 {
    15
}

/// 狂暴模式轮数上限。
///
/// 总尝试量是 `账号数 × region数 × 轮数`，放开轮数会让单个下游请求打出成百上千次
/// 上游调用。管理端校验与运行时 clamp 共用此常量，避免两处阈值漂移。

/// 狂暴模式跨轮间隔上限 60s：sleep 期间并发 lease 仍被占用，不能无限拉长。

pub(crate) fn default_inference_upstream_max_attempts() -> u32 {
    4
}

pub(crate) fn default_payload_shaping_enabled() -> bool {
    true
}

pub(crate) fn default_historical_tool_result_max_chars() -> usize {
    8_000
}

pub(crate) fn default_historical_tool_result_head_lines() -> usize {
    80
}

pub(crate) fn default_historical_tool_result_tail_lines() -> usize {
    40
}

pub(crate) fn default_tool_definitions_budget_bytes() -> usize {
    20_000
}

pub(crate) fn default_tool_description_max_chars() -> usize {
    4_000
}

pub(crate) fn default_tool_schema_annotation_max_chars() -> usize {
    1_000
}

pub(crate) fn default_web_fetch_body_max_chars() -> usize {
    12_000
}

pub(crate) fn default_current_tool_result_max_chars() -> usize {
    80_000
}

pub(crate) fn default_current_user_content_max_chars() -> usize {
    120_000
}

pub(crate) fn default_current_document_max_chars() -> usize {
    80_000
}

pub(crate) fn default_current_images_max_bytes() -> usize {
    180_000
}

pub(crate) fn default_payload_guard_enabled() -> bool {
    true
}

pub(crate) fn default_missing_max_tokens_value() -> i32 {
    DEFAULT_MISSING_MAX_TOKENS_VALUE
}

pub(crate) fn default_payload_guard_mode() -> PayloadGuardMode {
    PayloadGuardMode::OnTooLong
}

pub(crate) fn default_payload_guard_max_bytes() -> usize {
    450 * 1024
}

pub(crate) fn default_payload_guard_safety_margin_bytes() -> usize {
    32 * 1024
}

pub(crate) fn default_payload_guard_trim_history() -> bool {
    true
}

pub(crate) fn default_payload_guard_external_enabled() -> bool {
    true
}

pub(crate) fn default_compat_profile() -> CompatProfile {
    CompatProfile::ClaudeCode
}

pub(crate) fn default_model_resolution_mode() -> ModelResolutionMode {
    ModelResolutionMode::Compatible
}

pub(crate) fn default_prompt_cache_target_read_ratio() -> f64 {
    0.98
}

pub(crate) fn default_cache_hit_target_ratio() -> f64 {
    0.9
}

pub(crate) fn default_cache_hit_ratio_jitter() -> f64 {
    0.04
}

pub(crate) fn default_cache_hit_min_tokens() -> i32 {
    1024
}

pub(crate) fn default_cache_hit_min_cost_ratio() -> f64 {
    1.0
}

pub(crate) fn default_prefix_tool_coverage_ratio() -> f64 {
    1.0
}

pub(crate) fn default_prefix_tool_reported_input_min_tokens() -> i32 {
    32
}

pub(crate) fn default_prefix_tool_reported_input_max_tokens() -> i32 {
    4_096
}

pub(crate) fn default_stable_segment_coverage_ratio() -> f64 {
    0.90
}

pub(crate) fn default_stable_segment_max_coverage_tokens() -> i32 {
    120_000
}

pub(crate) fn default_stable_segment_min_total_input_tokens() -> i32 {
    4_096
}

pub(crate) fn default_stable_segment_min_segment_tokens() -> i32 {
    1_024
}

pub(crate) fn default_stable_segment_max_new_creation_tokens_per_request() -> i32 {
    30_000
}

pub(crate) fn default_stable_segment_history_message_limit() -> usize {
    40
}

pub(crate) fn default_stable_segment_default_ttl_secs() -> u64 {
    300
}

pub(crate) fn default_stable_segment_extended_ttl_secs() -> u64 {
    3_600
}

pub(crate) fn default_stable_segment_reported_input_min_tokens() -> i32 {
    32
}

pub(crate) fn default_stable_segment_reported_input_max_tokens() -> i32 {
    256
}

pub(crate) fn default_stable_segment_token_scale() -> f64 {
    1.0
}

pub(crate) fn default_prompt_cache_token_scale() -> f64 {
    1.6
}

pub(crate) fn default_prompt_cache_max_simulated_input_tokens() -> i32 {
    300_000
}

pub(crate) fn default_prompt_cache_cap_jitter_min_tokens() -> i32 {
    12_000
}

pub(crate) fn default_prompt_cache_cap_jitter_max_tokens() -> i32 {
    24_000
}

pub(crate) fn default_prompt_cache_scale_min_input_tokens() -> i32 {
    20_000
}

pub(crate) fn default_prompt_cache_creation_min_successes_between() -> u32 {
    3
}

pub(crate) fn default_prompt_cache_creation_min_interval_secs() -> u64 {
    60
}

pub(crate) fn default_prompt_cache_creation_min_delta_tokens() -> i32 {
    12_000
}

pub(crate) fn default_prompt_cache_creation_max_tokens_per_event() -> i32 {
    30_000
}

pub(crate) fn default_prompt_cache_creation_budget_window_secs() -> u64 {
    300
}

pub(crate) fn default_prompt_cache_creation_max_tokens_per_window() -> i32 {
    120_000
}

pub(crate) fn default_prompt_cache_creation_expire_after_idle_secs() -> u64 {
    3_600
}

pub(crate) fn default_prompt_cache_max_entries_per_account() -> usize {
    200
}

pub(crate) fn default_prompt_cache_max_entries_global() -> usize {
    20_000
}

pub(crate) fn default_prompt_cache_entry_ttl_secs() -> u64 {
    86_400
}

pub(crate) fn default_prompt_cache_estimated_bytes_limit() -> u64 {
    256 * 1024 * 1024
}

pub(crate) fn default_usage_record_limit() -> usize {
    5000
}

pub(crate) fn default_high_cache_threshold() -> i32 {
    10_000
}

pub const MIN_AUDIT_LOG_RETENTION_DAYS: u32 = 1;
pub const MAX_AUDIT_LOG_RETENTION_DAYS: u32 = 3650;

pub(crate) fn default_audit_log_retention_days() -> u32 {
    15
}

pub const MIN_USAGE_RECORD_RETENTION_DAYS: u32 = 1;
pub const MAX_USAGE_RECORD_RETENTION_DAYS: u32 = 3650;

pub(crate) fn default_usage_record_retention_days() -> u32 {
    90
}

pub(crate) fn default_account_auto_disable_failure_threshold() -> u32 {
    1
}

pub(crate) fn default_account_auto_disable_window_secs() -> u64 {
    60
}

pub(crate) fn default_account_global_max_concurrent_requests() -> u32 {
    1024
}

pub(crate) fn default_account_max_queued_requests() -> u32 {
    256
}

pub(crate) fn default_account_dispatch_max_wait_secs() -> u64 {
    60
}

pub(crate) fn default_account_retry_max_attempts() -> u32 {
    3
}

pub(crate) fn default_account_retry_status_codes() -> Vec<u16> {
    // 500 is treated as the default 5xx family retry guard by retry_pipeline.
    // 404 is included because some upstreams surface model-unavailable and
    // invalid-model failures as exact Not Found responses.
    vec![404, 408, 425, 429, 500, 502, 503, 504, 529]
}

pub(crate) fn default_account_same_pool_retry_count() -> u32 {
    1
}

pub(crate) fn default_account_same_pool_retry_status_codes() -> Vec<u16> {
    // 500 is treated as the default 5xx family retry guard by retry_pipeline.
    vec![408, 425, 429, 500, 502, 503, 504, 529]
}

pub(crate) fn default_account_same_pool_retry_delay_ms() -> u64 {
    500
}

pub(crate) fn default_account_quality_aware_scheduling_enabled() -> bool {
    // This feature changes scheduling decisions and performs background Redis
    // sampling. Keep upgrades backwards-compatible unless an operator opts in.
    false
}

pub(crate) fn default_account_quality_ewma_alpha() -> f64 {
    // 有效窗口约为最近 10 个请求：足够快地跟上真实劣化，
    // 又不会被单次抖动带偏。
    0.2
}

pub(crate) fn default_account_quality_sample_ttl_secs() -> u64 {
    600
}

pub(crate) fn default_account_quality_min_samples() -> u64 {
    5
}

pub(crate) fn default_account_quality_priority_weight() -> f64 {
    1.0
}

pub(crate) fn default_account_quality_load_weight() -> f64 {
    100.0
}

pub(crate) fn default_account_quality_error_weight() -> f64 {
    // 失败率 0→30% 贡献 30 分，约等于 30 级优先级差或 3 倍中位数首字延迟，
    // 保证"报错多"的判断优先级天然高于"首字慢"。
    100.0
}

pub(crate) fn default_account_quality_latency_weight() -> f64 {
    // 相对值制：候选集中位数为 1.0。慢一倍（2.0）贡献 10 分。
    10.0
}

pub(crate) fn default_account_quality_probation_weight() -> f64 {
    50.0
}

pub(crate) fn default_account_quality_top_k() -> u32 {
    3
}

pub(crate) fn default_account_degrade_window_secs() -> u64 {
    120
}

pub(crate) fn default_account_degrade_error_rate_threshold() -> f64 {
    0.5
}

pub(crate) fn default_account_degrade_probation_secs() -> u64 {
    180
}

pub(crate) fn default_account_max_probation_secs() -> u64 {
    900
}

pub(crate) fn default_account_probe_share_percent() -> u32 {
    5
}

pub(crate) fn default_account_recovery_ramp_secs() -> u64 {
    60
}

pub(crate) fn default_account_transient_failure_priority_penalty() -> u32 {
    20
}

pub(crate) fn default_account_rate_limit_cooldown_secs() -> u64 {
    30
}

pub(crate) fn default_account_server_error_cooldown_secs() -> u64 {
    10
}

pub(crate) fn default_account_network_error_cooldown_secs() -> u64 {
    10
}

pub(crate) fn default_account_protocol_error_cooldown_secs() -> u64 {
    10
}

pub(crate) fn default_account_model_unavailable_cooldown_secs() -> u64 {
    10
}

pub(crate) fn default_account_request_timeout_secs() -> u64 {
    180
}

pub(crate) fn default_account_stream_idle_timeout_secs() -> u64 {
    180
}

pub(crate) fn default_account_stream_first_output_timeout_secs() -> u64 {
    45
}

pub(crate) fn default_account_stream_pre_output_retry_enabled() -> bool {
    true
}

pub(crate) fn default_account_usage_projection_uplift_percent() -> u32 {
    25
}

pub(crate) fn default_account_usage_projection_cost_floor_margin_percent() -> u32 {
    10
}

pub(crate) fn default_account_usage_debug_dir() -> String {
    "/tmp/claude-pool/account-usage-debug".to_string()
}

pub(crate) fn default_account_usage_debug_max_body_bytes() -> u32 {
    8 * 1024
}

pub(crate) fn default_account_usage_debug_max_files() -> u32 {
    1_000
}

pub(crate) fn default_account_wire_debug_dir() -> String {
    "/tmp/claude-pool/account-wire-debug".to_string()
}

pub(crate) fn default_account_wire_debug_max_body_bytes() -> u32 {
    8 * 1024
}

pub(crate) fn default_account_wire_debug_max_files() -> u32 {
    1_000
}

pub(crate) fn default_postgres_max_connections() -> u32 {
    16
}

pub(crate) fn default_postgres_usage_max_connections() -> u32 {
    6
}

pub(crate) fn default_redis_key_prefix() -> String {
    "claude_pool:local".to_string()
}

pub(crate) fn default_observability_redis_key_prefix() -> String {
    "claude_pool:observability".to_string()
}

pub(crate) fn default_reported_usage_normal_max_multiplier() -> f64 {
    1.1
}

pub(crate) fn default_final_cache_read_max_tokens() -> i32 {
    700_000
}

pub(crate) fn default_final_cache_creation_max_tokens() -> i32 {
    400_000
}

pub(crate) fn default_reported_usage_final_cache_creation_jitter_min_tokens() -> i32 {
    20_000
}

pub(crate) fn default_reported_usage_final_cache_creation_jitter_max_tokens() -> i32 {
    45_000
}

pub(crate) fn default_reported_usage_output_uplift_min_tokens() -> i32 {
    1_000
}

pub(crate) fn default_reported_usage_output_uplift_percent() -> u32 {
    50
}

pub(crate) fn default_reported_usage_final_output_max_tokens() -> i32 {
    200_000
}

pub(crate) fn default_reported_usage_final_output_jitter_min_tokens() -> i32 {
    5_000
}

pub(crate) fn default_reported_usage_final_output_jitter_max_tokens() -> i32 {
    12_000
}

pub(crate) fn normalize_reported_usage_normal_max_multiplier(value: f64) -> f64 {
    if value.is_finite() && value >= 1.0 {
        value.min(10.0)
    } else {
        default_reported_usage_normal_max_multiplier()
    }
}
