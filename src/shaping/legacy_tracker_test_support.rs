#![cfg(test)]

#[cfg(test)]
pub(crate) use crate::platform::claude::shaping_inputs::request_qualifies_for_prompt_cache;
pub use crate::shaping::tracker::*;

pub(crate) fn canonicalize_cache_value(value: &serde_json::Value) -> String {
    let adapter = crate::platform::adapter(crate::platform::Platform::Claude);
    crate::common::cache_value::canonicalize_cache_value(
        value,
        adapter.shaping_inputs().canonical_ignored_keys(),
    )
}

#[cfg(test)]
pub(crate) use crate::platform::claude::shaping_inputs::min_cacheable_tokens_for_model;

#[cfg(test)]
mod request_compat {
    use super::*;
    use crate::config::{PrefixToolCachePolicy, StableSegmentCachePolicy};
    use crate::platform::claude::shaping_inputs::{
        flatten_cache_blocks, has_metadata_conversation_id, is_first_turn,
        prefix_tool_cache_blocks, stable_segment_cache_blocks,
    };
    use crate::platform::claude::types::MessagesRequest;

    impl PromptCacheTracker {
        #[allow(dead_code)]
        pub fn build_profile(
            &self,
            req: &MessagesRequest,
            total_input_tokens: i32,
        ) -> Option<PromptCacheProfile> {
            self.build_profile_with_policy(req, total_input_tokens, false, &req.model)
        }

        #[cfg(test)]
        pub fn build_high_cache_profile(
            &self,
            req: &MessagesRequest,
            total_input_tokens: i32,
        ) -> Option<PromptCacheProfile> {
            self.build_high_cache_profile_for_model(req, total_input_tokens, &req.model)
        }

        pub fn build_high_cache_profile_for_model(
            &self,
            req: &MessagesRequest,
            total_input_tokens: i32,
            cache_model: &str,
        ) -> Option<PromptCacheProfile> {
            self.build_profile_with_policy(req, total_input_tokens, true, cache_model)
        }

        pub fn compute_prefix_tool_with_bounds(
            &self,
            scope: Option<PromptCacheScope>,
            req: &MessagesRequest,
            total_input_tokens: i32,
            cache_model: &str,
            bounds: PromptCacheBounds,
            policy: PrefixToolCachePolicy,
        ) -> PrefixToolPromptCachePlan {
            self.compute_prefix_tool_from_blocks(
                scope,
                prefix_tool_cache_blocks(req, policy.normalized()),
                crate::shaping::tracker::CacheProfileInput {
                    total_input_tokens,
                    min_cacheable_tokens: min_cacheable_tokens_for_model(cache_model),
                    ignored_keys: &["cache_control"],
                    canonicalization_mode:
                        crate::common::cache_value::CacheCanonicalizationMode::LegacyVolatile,
                    implicit_cache_profile: false,
                },
                bounds,
                policy,
            )
        }

        pub fn build_stable_segment_profile_for_model(
            &self,
            req: &MessagesRequest,
            total_input_tokens: i32,
            cache_model: &str,
            policy: StableSegmentCachePolicy,
        ) -> Option<PromptCacheProfile> {
            let policy = policy.normalized();
            self.build_profile_from_blocks(
                stable_segment_cache_blocks(req, policy),
                crate::shaping::tracker::CacheProfileInput {
                    total_input_tokens,
                    min_cacheable_tokens: min_cacheable_tokens_for_model(cache_model),
                    ignored_keys: &["cache_control"],
                    canonicalization_mode:
                        crate::common::cache_value::CacheCanonicalizationMode::LegacyVolatile,
                    implicit_cache_profile: false,
                },
                false,
                false,
                false,
            )
        }

        #[allow(dead_code)]
        pub fn compute_stable_segment_with_bounds(
            &self,
            scope: Option<PromptCacheScope>,
            req: &MessagesRequest,
            total_input_tokens: i32,
            cache_model: &str,
            bounds: PromptCacheBounds,
            policy: StableSegmentCachePolicy,
        ) -> StableSegmentPromptCachePlan {
            let profile = self.build_stable_segment_profile_for_model(
                req,
                total_input_tokens,
                cache_model,
                policy,
            );
            self.compute_stable_segment_with_profile_bounds(scope, profile, bounds, policy)
        }

        fn build_profile_with_policy(
            &self,
            req: &MessagesRequest,
            total_input_tokens: i32,
            synthesize_stable_prefix: bool,
            cache_model: &str,
        ) -> Option<PromptCacheProfile> {
            let suppress_first_turn_fallback_read = synthesize_stable_prefix
                && !has_metadata_conversation_id(req)
                && is_first_turn(req);
            self.build_profile_from_blocks(
                flatten_cache_blocks(req),
                crate::shaping::tracker::CacheProfileInput {
                    total_input_tokens,
                    min_cacheable_tokens: min_cacheable_tokens_for_model(cache_model),
                    ignored_keys: &["cache_control"],
                    canonicalization_mode:
                        crate::common::cache_value::CacheCanonicalizationMode::LegacyVolatile,
                    implicit_cache_profile: false,
                },
                synthesize_stable_prefix,
                true,
                suppress_first_turn_fallback_read,
            )
        }
    }
}
