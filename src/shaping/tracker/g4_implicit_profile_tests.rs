use super::*;
use serde_json::json;

fn input(
    implicit_cache_profile: bool,
    canonicalization_mode: CacheCanonicalizationMode,
) -> CacheProfileInput<'static> {
    CacheProfileInput {
        total_input_tokens: 6000,
        min_cacheable_tokens: 1,
        ignored_keys: &[],
        canonicalization_mode,
        implicit_cache_profile,
    }
}
fn unmarked_blocks() -> Vec<CacheBlock> {
    vec![
        CacheBlock {
            value: json!({"kind":"system","text":"stable"}),
            tokens: 2000,
            ttl: None,
            is_message_end: false,
        },
        CacheBlock {
            value: json!({"kind":"message","role":"user","text":"history"}),
            tokens: 2000,
            ttl: None,
            is_message_end: true,
        },
    ]
}
fn prefix_policy() -> PrefixToolCachePolicy {
    PrefixToolCachePolicy {
        coverage_ratio: 1.0,
        max_coverage_tokens: 0,
        ..Default::default()
    }
}
fn stable_policy() -> StableSegmentCachePolicy {
    StableSegmentCachePolicy {
        coverage_ratio: 1.0,
        max_coverage_tokens: 0,
        min_total_input_tokens: 1,
        min_segment_tokens: 1,
        max_new_creation_tokens_per_request: 0,
        ..Default::default()
    }
}
fn scope(label: &str) -> Option<PromptCacheScope> {
    Some(PromptCacheScope::new(label.into(), None))
}

#[test]
fn unmarked_prefix_tool_profile_is_internal_and_second_request_hits() {
    let tracker = PromptCacheTracker::default();
    let bounds = PromptCacheBounds::default();
    let first = tracker.compute_prefix_tool_from_blocks(
        scope("prefix"),
        unmarked_blocks(),
        input(true, CacheCanonicalizationMode::Exact),
        bounds,
        prefix_policy(),
    );
    let profile = first.profile.as_ref().unwrap();
    assert_eq!(profile.breakpoints.len(), 1);
    assert_eq!(profile.breakpoints[0].ttl, DEFAULT_PROMPT_CACHE_TTL);
    assert_eq!(profile.lookup_points.len(), 2);
    assert_eq!(first.usage().cache_read_input_tokens, 0);
    assert_eq!(first.usage().cache_creation_input_tokens, 4000);
    tracker.commit_prefix_tool_success_with_bounds(scope("prefix"), &first, bounds);
    let second = tracker.compute_prefix_tool_from_blocks(
        scope("prefix"),
        unmarked_blocks(),
        input(true, CacheCanonicalizationMode::Exact),
        bounds,
        prefix_policy(),
    );
    assert_eq!(second.usage().cache_read_input_tokens, 4000);
    assert_eq!(second.usage().cache_creation_input_tokens, 0);
    assert!(unmarked_blocks().iter().all(|block| block.ttl.is_none()));
}

#[test]
fn unmarked_stable_segment_profile_is_internal_and_second_request_hits() {
    let tracker = PromptCacheTracker::default();
    let bounds = PromptCacheBounds::default();
    let profile = tracker
        .build_profile_from_blocks(
            unmarked_blocks(),
            input(true, CacheCanonicalizationMode::Exact),
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(profile.breakpoints[0].ttl, DEFAULT_PROMPT_CACHE_TTL);
    assert_eq!(profile.lookup_points.len(), 2);
    let first = tracker.compute_stable_segment_with_profile_bounds(
        scope("segment"),
        Some(profile.clone()),
        bounds,
        stable_policy(),
    );
    assert_eq!(first.usage().cache_creation_input_tokens, 4000);
    tracker.commit_stable_segment_success_with_bounds(
        scope("segment"),
        &first,
        bounds,
        stable_policy(),
    );
    let second = tracker.compute_stable_segment_with_profile_bounds(
        scope("segment"),
        Some(profile),
        bounds,
        stable_policy(),
    );
    assert_eq!(second.usage().cache_read_input_tokens, 4000);
    assert_eq!(second.usage().cache_creation_input_tokens, 0);
}

#[test]
fn implicit_profile_capability_is_independent_from_canonicalization() {
    let tracker = PromptCacheTracker::default();
    for mode in [
        CacheCanonicalizationMode::LegacyVolatile,
        CacheCanonicalizationMode::Exact,
    ] {
        assert!(
            tracker
                .build_profile_from_blocks(
                    unmarked_blocks(),
                    input(false, mode),
                    false,
                    false,
                    false
                )
                .is_none()
        );
        assert!(
            tracker
                .build_profile_from_blocks(
                    unmarked_blocks(),
                    input(true, mode),
                    false,
                    false,
                    false
                )
                .is_some()
        );
        let legacy = tracker.compute_prefix_tool_from_blocks(
            scope("disabled"),
            unmarked_blocks(),
            input(false, mode),
            PromptCacheBounds::default(),
            prefix_policy(),
        );
        assert!(legacy.profile.is_none());
        assert_eq!(legacy.usage(), PromptCacheUsage::default());
    }
}

#[test]
fn explicit_ttl_keeps_existing_breakpoint_and_lookup_selection() {
    let tracker = PromptCacheTracker::default();
    let mut blocks = unmarked_blocks();
    blocks[1].ttl = Some(HOUR_PROMPT_CACHE_TTL);
    let profile = tracker
        .build_profile_from_blocks(
            blocks,
            input(true, CacheCanonicalizationMode::Exact),
            false,
            false,
            false,
        )
        .unwrap();
    assert_eq!(profile.breakpoints.len(), 1);
    assert_eq!(profile.breakpoints[0].ttl, HOUR_PROMPT_CACHE_TTL);
    assert_eq!(profile.lookup_points.len(), 1);
}

#[test]
fn partial_prefix_lookup_survives_history_append_without_matching_new_tail() {
    let tracker = PromptCacheTracker::default();
    let bounds = PromptCacheBounds::default();
    let first = tracker.compute_prefix_tool_from_blocks(
        scope("growing"),
        unmarked_blocks(),
        input(true, CacheCanonicalizationMode::Exact),
        bounds,
        prefix_policy(),
    );
    tracker.commit_prefix_tool_success_with_bounds(scope("growing"), &first, bounds);
    let mut changed = unmarked_blocks();
    changed[1].value = json!({"kind":"message","role":"user","text":"changed history"});
    let second = tracker.compute_prefix_tool_from_blocks(
        scope("growing"),
        changed,
        input(true, CacheCanonicalizationMode::Exact),
        bounds,
        prefix_policy(),
    );
    assert_eq!(second.usage().cache_read_input_tokens, 2000);
    assert_eq!(second.usage().cache_creation_input_tokens, 2000);
}

#[test]
fn gemini_current_user_tail_does_not_pollute_stable_prefix_lookup() {
    use crate::platform::gemini::shaping_inputs::GEMINI_SHAPING_INPUTS;
    use crate::platform::{CacheBlockStrategy, ShapingInputs};
    use bytes::Bytes;
    assert!(GEMINI_SHAPING_INPUTS.implicit_cache_profile());
    let request = |tail: &str| {
        Bytes::from(serde_json::to_vec(&json!({
        "systemInstruction":{"parts":[{"text":"stable system ".repeat(300)}]},
        "contents":[
            {"role":"user","parts":[{"text":"historical user"}]},
            {"role":"model","parts":[{"text":"historical model"}]},
            {"role":"user","parts":[{"text":"fixed stable prefix ".repeat(300)},{"functionResponse":{"name":"tool","response":{"tail":tail}}}]},
            {"role":"model","parts":[{"text":"uncommitted tail"}]}
        ]
    })).unwrap())
    };
    let prefix = PrefixToolCachePolicy {
        coverage_ratio: 1.0,
        cache_current_user_stable_prefix: true,
        current_user_stable_prefix_max_tokens: 64,
        ..Default::default()
    };
    let stable = StableSegmentCachePolicy {
        cache_current_user_stable_prefix: true,
        current_user_stable_prefix_max_tokens: 64,
        ..stable_policy()
    };
    for strategy in [
        CacheBlockStrategy::PrefixTool(prefix),
        CacheBlockStrategy::StableSegment(stable),
    ] {
        let tracker = PromptCacheTracker::default();
        let original = GEMINI_SHAPING_INPUTS
            .cache_blocks(&request("first-private-tail"), strategy)
            .unwrap();
        let changed = GEMINI_SHAPING_INPUTS
            .cache_blocks(&request("changed-private-tail"), strategy)
            .unwrap();
        assert!(
            original
                .iter()
                .chain(changed.iter())
                .all(|block| block.ttl.is_none())
        );
        assert!(
            original
                .iter()
                .chain(changed.iter())
                .all(|block| !block.value.to_string().contains("private-tail"))
        );
        let first = tracker
            .build_profile_from_blocks(
                original,
                input(true, CacheCanonicalizationMode::Exact),
                false,
                false,
                false,
            )
            .unwrap();
        let second = tracker
            .build_profile_from_blocks(
                changed,
                input(true, CacheCanonicalizationMode::Exact),
                false,
                false,
                false,
            )
            .unwrap();
        assert_eq!(first.lookup_points.len(), second.lookup_points.len());
        for (left, right) in first.lookup_points.iter().zip(&second.lookup_points) {
            assert_eq!(left.fingerprint, right.fingerprint);
            assert_eq!(left.cumulative_tokens, right.cumulative_tokens);
        }
    }
}
