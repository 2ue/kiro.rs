use super::*;
use serde_json::{Value, json};

fn profile(value: Value, mode: CacheCanonicalizationMode) -> PromptCacheProfile {
    PromptCacheTracker::default()
        .build_profile_from_blocks(
            vec![CacheBlock {
                value,
                tokens: 3000,
                ttl: Some(Duration::from_secs(300)),
                is_message_end: true,
            }],
            CacheProfileInput {
                total_input_tokens: 3000,
                min_cacheable_tokens: 2048,
                ignored_keys: &[],
                canonicalization_mode: mode,
                implicit_cache_profile: false,
            },
            false,
            true,
            false,
        )
        .unwrap()
}

#[test]
fn tracker_exact_mode_uses_fixed_hash_and_retains_business_ids() {
    let value = json!({"tool_index":7,"request_id":"req-1","a":[{"toolUseId":"call-1","id":"123e4567-e89b-12d3-a456-426614174000"}]});
    let first = profile(value.clone(), CacheCanonicalizationMode::Exact);
    assert_eq!(
        first.lookup_points[0].fingerprint,
        [
            65, 183, 155, 218, 154, 204, 49, 236, 217, 98, 196, 49, 145, 139, 141, 208, 185, 71,
            242, 15, 136, 233, 77, 171, 93, 73, 153, 206, 154, 167, 76, 141
        ]
    );
    let mut changed = value;
    changed["request_id"] = json!("req-2");
    assert_ne!(
        first.lookup_points[0].fingerprint,
        profile(changed, CacheCanonicalizationMode::Exact).lookup_points[0].fingerprint
    );
}

#[test]
fn tracker_legacy_fingerprint_matches_fixed_previous_bytes() {
    let value = json!({"tool_index":7,"request_id":"req-1","a":[{"toolUseId":"call-1","id":"123e4567-e89b-12d3-a456-426614174000"}]});
    let first = profile(value.clone(), CacheCanonicalizationMode::LegacyVolatile);
    assert_eq!(
        first.lookup_points[0].fingerprint,
        [
            224, 177, 40, 80, 208, 217, 177, 81, 27, 129, 113, 93, 183, 22, 6, 54, 191, 117, 50,
            151, 233, 19, 129, 231, 145, 109, 123, 146, 179, 248, 66, 17
        ]
    );
    let mut changed = value;
    changed["request_id"] = json!("req-2");
    assert_eq!(
        first.lookup_points[0].fingerprint,
        profile(changed, CacheCanonicalizationMode::LegacyVolatile).lookup_points[0].fingerprint
    );
}
