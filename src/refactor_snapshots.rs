//! 平台化重构的行为快照（docs/platform-refactor/05-第一期实施步骤.md R0）。
//!
//! 重构前生成快照文件，重构的每一步都必须逐字节复现：`Config::default()` 序列化结果、
//! 每条内置路由与一条自定义路由的整形参数、入口路由的状态码与记录的 endpoint。
//! `REFACTOR_SNAPSHOT_UPDATE=1` 时重写快照文件，只在 R0 使用。

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

fn snapshot_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/refactor_snapshots")
        .join(name)
}

pub(crate) fn assert_snapshot(name: &str, actual: &Value) {
    let path = snapshot_path(name);
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(actual).expect("serialize snapshot")
    );
    if std::env::var("REFACTOR_SNAPSHOT_UPDATE").is_ok_and(|value| value == "1") {
        std::fs::create_dir_all(path.parent().expect("snapshot dir")).expect("create dir");
        std::fs::write(&path, rendered).expect("write snapshot");
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(
        expected == rendered,
        "snapshot {name} changed:\n--- expected\n{expected}\n--- actual\n{rendered}"
    );
}

#[test]
fn config_default_serialization_snapshot() {
    let config = crate::model::config::Config::default();
    let value = serde_json::to_value(&config).expect("serialize default config");
    assert_snapshot("config_default.json", &value);
}

pub(crate) fn shaping_parameter_snapshot(route: &crate::account::AccountRouteRequest) -> Value {
    json!({
        "endpoint": route.ctx.endpoint,
        "streamHint": route.ctx.adapter.request_cache().routing(&route.ctx.facts).stream_hint,
        "zeroUsageRepair": route.zero_usage_repair,
        "reportedUsage": route.reported_usage,
        "promptCacheStrategyType": route.prompt_cache_strategy_type,
        "promptCacheSimulationMode": format!("{:?}", route.prompt_cache_simulation_mode),
        "promptCacheRouteNamespace": route.prompt_cache_route_namespace,
        "cacheTtlMode": route.cache_ttl_mode,
        "promptCacheTargetReadRatio": route.prompt_cache_target_read_ratio,
        "promptCacheTokenScale": route.prompt_cache_token_scale,
        "promptCacheMaxSimulatedInputTokens": route.prompt_cache_max_simulated_input_tokens,
        "promptCacheCapJitterMinTokens": route.prompt_cache_cap_jitter_min_tokens,
        "promptCacheCapJitterMaxTokens": route.prompt_cache_cap_jitter_max_tokens,
        "promptCacheScaleMinInputTokens": route.prompt_cache_scale_min_input_tokens,
        "promptCacheCreationControl": route.prompt_cache_creation_control,
        "promptCacheBounds": format!("{:?}", route.prompt_cache_bounds),
        "prefixToolCachePolicy": route.prefix_tool_cache_policy,
        "prefixToolPlusCachePolicy": route.prefix_tool_plus_cache_policy,
        "stableSegmentCachePolicy": route.stable_segment_cache_policy,
        "cacheHitShapingPolicy": route.cache_hit_shaping_policy,
        "streamPreOutputHold": route.stream_pre_output_hold.map(|hold| hold.as_millis() as u64),
        "payloadGuardInitialConfig": format!("{:?}", route.features.payload_guard_initial_config),
    })
}
