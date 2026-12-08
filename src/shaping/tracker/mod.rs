use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::common::cache_value::{CacheCanonicalizationMode, canonicalize_cache_value_with_mode};
use crate::common::contracts::cache::CacheBlock;
use crate::config::{PrefixToolCachePolicy, StableSegmentCachePolicy};

const DEFAULT_PROMPT_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const HOUR_PROMPT_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const TARGET_READ_RATIO_SPREAD: f64 = 0.03;
const DEFAULT_MAX_ENTRIES_PER_ACCOUNT: usize = 200;
const DEFAULT_MAX_ENTRIES_GLOBAL: usize = 20_000;
const DEFAULT_MAX_ENTRY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_ESTIMATED_BYTES_LIMIT: u64 = 256 * 1024 * 1024;
const ESTIMATED_ENTRY_BYTES: u64 = 256;
/// 全表过期清理的最小间隔。读写路径逐条检查 `expires_at`，过期条目不会被命中；
/// 全表清理只负责回收内存，不需要每次进锁都遍历全部条目。
const PRUNE_EXPIRED_MIN_INTERVAL: chrono::Duration = chrono::Duration::seconds(1);

#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct PromptCacheScope {
    pub conversation_id: String,
    pub route_namespace: Option<String>,
}

impl PromptCacheScope {
    pub fn new(conversation_id: String, route_namespace: Option<String>) -> Self {
        Self {
            conversation_id,
            route_namespace,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PromptCacheEntry {
    expires_at: DateTime<Utc>,
    ttl: Duration,
    last_used_at: DateTime<Utc>,
    cached_tokens: i32,
}

#[derive(Debug, Clone)]
pub struct PromptCacheBreakpoint {
    ttl: Duration,
}

#[derive(Debug, Clone)]
struct PromptCacheLookupPoint {
    fingerprint: [u8; 32],
    cumulative_tokens: i32,
}

#[derive(Debug, Clone)]
pub struct PromptCacheProfile {
    breakpoints: Vec<PromptCacheBreakpoint>,
    lookup_points: Vec<PromptCacheLookupPoint>,
    total_input_tokens: i32,
    min_cacheable_tokens: i32,
    suppress_first_turn_fallback_read: bool,
}

impl PromptCacheProfile {
    pub(crate) fn cache_jitter_seed(&self) -> u64 {
        let Some(point) = self.lookup_points.last() else {
            return 0;
        };

        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&point.fingerprint[..8]);
        u64::from_be_bytes(bytes)
    }
}

#[derive(Debug, Clone)]
pub struct PrefixToolPromptCachePlan {
    profile: Option<PromptCacheProfile>,
    usage: PromptCacheUsage,
    committed_cache_tokens: i32,
}

impl PrefixToolPromptCachePlan {
    pub fn usage(&self) -> PromptCacheUsage {
        self.usage
    }

    pub fn cache_jitter_seed(&self) -> u64 {
        self.profile
            .as_ref()
            .map(PromptCacheProfile::cache_jitter_seed)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
pub struct StableSegmentPromptCachePlan {
    profile: Option<PromptCacheProfile>,
    usage: PromptCacheUsage,
    committed_cache_tokens: i32,
}

impl StableSegmentPromptCachePlan {
    pub fn usage(&self) -> PromptCacheUsage {
        self.usage
    }

    pub fn cache_jitter_seed(&self) -> u64 {
        self.profile
            .as_ref()
            .map(PromptCacheProfile::cache_jitter_seed)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PromptCacheUsage {
    pub cache_creation_input_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
    pub effective_cache_ratio: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct PromptCacheBounds {
    pub max_entries_per_account: usize,
    pub max_entries_global: usize,
    pub entry_ttl: Duration,
    pub estimated_bytes_limit: u64,
    /// Lifetime of entries written by this request, from the route's cache TTL mode. `None`
    /// keeps the TTL of the request's last breakpoint. Always capped at `entry_ttl`.
    pub write_ttl: Option<Duration>,
}

impl Default for PromptCacheBounds {
    fn default() -> Self {
        Self {
            max_entries_per_account: DEFAULT_MAX_ENTRIES_PER_ACCOUNT,
            max_entries_global: DEFAULT_MAX_ENTRIES_GLOBAL,
            entry_ttl: DEFAULT_MAX_ENTRY_TTL,
            estimated_bytes_limit: DEFAULT_ESTIMATED_BYTES_LIMIT,
            write_ttl: None,
        }
    }
}

impl PromptCacheBounds {
    pub fn from_config(
        max_entries_per_account: usize,
        max_entries_global: usize,
        entry_ttl_secs: u64,
        estimated_bytes_limit: u64,
    ) -> Self {
        Self {
            max_entries_per_account,
            max_entries_global,
            entry_ttl: Duration::from_secs(entry_ttl_secs.max(1)),
            estimated_bytes_limit,
            write_ttl: None,
        }
    }

    /// Sets the lifetime of entries this request writes (the route's resolved cache TTL).
    pub fn with_write_ttl(mut self, ttl: crate::common::contracts::usage::CacheWriteTtl) -> Self {
        self.write_ttl = Some(match ttl {
            crate::common::contracts::usage::CacheWriteTtl::FiveMinutes => DEFAULT_PROMPT_CACHE_TTL,
            crate::common::contracts::usage::CacheWriteTtl::OneHour => HOUR_PROMPT_CACHE_TTL,
        });
        self
    }

    fn effective_ttl(self, ttl: Duration) -> Duration {
        ttl.min(self.entry_ttl)
    }

    /// Lifetime for a new entry: the route's write TTL when set, else the breakpoint's TTL.
    fn write_entry_ttl(self, breakpoint_ttl: Duration) -> Duration {
        self.effective_ttl(self.write_ttl.unwrap_or(breakpoint_ttl))
    }

    fn max_entries_by_bytes(self) -> usize {
        if self.estimated_bytes_limit == 0 {
            return usize::MAX;
        }
        (self.estimated_bytes_limit / ESTIMATED_ENTRY_BYTES)
            .try_into()
            .unwrap_or(usize::MAX)
    }
}

type ScopeEntries = HashMap<PromptCacheScope, HashMap<[u8; 32], PromptCacheEntry>>;

#[derive(Debug, Default)]
pub struct PromptCacheTracker {
    entries: Mutex<PromptCacheState>,
}

/// 缓存条目及其维护元数据，全部由同一把锁保护。
///
/// `total_entries` 必须始终等于 `by_scope` 中的条目总数；所有增删都经过下面的方法，
/// 这样全局上限检查是 O(1)，只有真正超限时才排序淘汰。
#[derive(Debug, Default)]
struct PromptCacheState {
    by_scope: ScopeEntries,
    total_entries: usize,
    last_pruned_at: Option<DateTime<Utc>>,
}

impl PromptCacheState {
    fn prune_expired_if_due(&mut self, now: DateTime<Utc>) {
        // 墙钟回拨（NTP 校正）时 now < last，按"已到期"处理，避免节流窗口被无限拉长。
        if self
            .last_pruned_at
            .is_some_and(|last| now >= last && now - last < PRUNE_EXPIRED_MIN_INTERVAL)
        {
            return;
        }
        self.prune_expired(now);
    }

    fn prune_expired(&mut self, now: DateTime<Utc>) {
        prune_expired_locked(&mut self.by_scope, now);
        self.total_entries = total_cache_entries(&self.by_scope);
        self.last_pruned_at = Some(now);
    }

    fn insert(&mut self, scope: &PromptCacheScope, fingerprint: [u8; 32], entry: PromptCacheEntry) {
        let entries = match self.by_scope.get_mut(scope) {
            Some(entries) => entries,
            None => self.by_scope.entry(scope.clone()).or_default(),
        };
        if entries.insert(fingerprint, entry).is_none() {
            self.total_entries += 1;
        }
    }

    /// 只检查本次写入的 scope：其他 scope 在各自写入时已经满足单 scope 上限。
    /// 运行时调小 `max_entries_per_account` 后，其他 scope 要到下次写入才收缩；
    /// 期间总量仍受全局上限约束，读路径也不受影响。
    fn enforce_bounds(
        &mut self,
        written_scope: &PromptCacheScope,
        bounds: PromptCacheBounds,
        now: DateTime<Utc>,
    ) {
        if bounds.max_entries_per_account > 0
            && let Some(entries) = self.by_scope.get_mut(written_scope)
            && entries.len() > bounds.max_entries_per_account
        {
            // 全表清理是节流的，本 scope 里可能还留着已过期条目；先清掉它们，
            // 避免按 last_used_at 淘汰时误删仍有效的条目（与改动前每次全表清理的结果一致）。
            let before = entries.len();
            entries.retain(|_, entry| entry.expires_at > now);
            self.total_entries -= before - entries.len();
            let overflow = entries.len().saturating_sub(bounds.max_entries_per_account);
            if overflow > 0 {
                self.total_entries -=
                    remove_oldest_entries_locked(&mut self.by_scope, overflow, |scope| {
                        scope == written_scope
                    });
            } else if entries.is_empty() {
                self.by_scope.remove(written_scope);
            }
        }

        let global_entry_limit = if bounds.max_entries_global == 0 {
            usize::MAX
        } else {
            bounds.max_entries_global
        }
        .min(bounds.max_entries_by_bytes());
        if self.total_entries > global_entry_limit {
            // 超限时先回收过期条目，避免把仍有效的条目当作最旧条目淘汰（与改动前语义一致）。
            self.prune_expired(now);
        }
        if self.total_entries > global_entry_limit {
            let overflow = self.total_entries - global_entry_limit;
            self.total_entries -=
                remove_oldest_entries_locked(&mut self.by_scope, overflow, |_| true);
        }
        debug_assert_eq!(self.total_entries, total_cache_entries(&self.by_scope));
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CacheProfileInput<'a> {
    pub(crate) total_input_tokens: i32,
    pub(crate) min_cacheable_tokens: i32,
    pub(crate) ignored_keys: &'a [&'a str],
    pub(crate) canonicalization_mode: CacheCanonicalizationMode,
    pub(crate) implicit_cache_profile: bool,
}

impl PromptCacheTracker {
    pub(crate) fn compute_prefix_tool_from_blocks(
        &self,
        scope: Option<PromptCacheScope>,
        blocks: Vec<CacheBlock>,
        input: CacheProfileInput<'_>,
        bounds: PromptCacheBounds,
        policy: PrefixToolCachePolicy,
    ) -> PrefixToolPromptCachePlan {
        let CacheProfileInput {
            total_input_tokens,
            min_cacheable_tokens,
            ignored_keys,
            canonicalization_mode,
            implicit_cache_profile,
        } = input;
        let policy = policy.normalized();
        let profile = self.build_profile_from_blocks(
            blocks,
            CacheProfileInput {
                total_input_tokens,
                min_cacheable_tokens,
                ignored_keys,
                canonicalization_mode,
                implicit_cache_profile,
            },
            false,
            false,
            false,
        );
        let usage =
            self.compute_prefix_tool_profile_with_bounds(scope, profile.as_ref(), bounds, policy);
        PrefixToolPromptCachePlan {
            profile,
            usage,
            committed_cache_tokens: usage
                .cache_read_input_tokens
                .saturating_add(usage.cache_creation_input_tokens)
                .max(0),
        }
    }

    pub fn commit_prefix_tool_success_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        plan: &PrefixToolPromptCachePlan,
        bounds: PromptCacheBounds,
    ) {
        self.update_prefix_tool_profile_with_bounds(
            scope,
            plan.profile.as_ref(),
            bounds,
            plan.committed_cache_tokens,
        );
    }

    pub fn compute_stable_segment_with_profile_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<PromptCacheProfile>,
        bounds: PromptCacheBounds,
        policy: StableSegmentCachePolicy,
    ) -> StableSegmentPromptCachePlan {
        let policy = policy.normalized();
        let usage = self.compute_stable_segment_profile_with_bounds(
            scope,
            profile.as_ref(),
            bounds,
            policy,
        );
        StableSegmentPromptCachePlan {
            profile,
            usage,
            committed_cache_tokens: usage
                .cache_read_input_tokens
                .saturating_add(usage.cache_creation_input_tokens)
                .max(0),
        }
    }

    pub fn commit_stable_segment_success_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        plan: &StableSegmentPromptCachePlan,
        bounds: PromptCacheBounds,
        policy: StableSegmentCachePolicy,
    ) {
        self.update_stable_segment_profile_with_bounds(
            scope,
            plan.profile.as_ref(),
            bounds,
            policy,
            plan.committed_cache_tokens,
        );
    }

    pub(crate) fn build_profile_from_blocks(
        &self,
        blocks: Vec<CacheBlock>,
        input: CacheProfileInput<'_>,
        synthesize_stable_prefix: bool,
        lookup_every_block: bool,
        suppress_first_turn_fallback_read: bool,
    ) -> Option<PromptCacheProfile> {
        let CacheProfileInput {
            total_input_tokens,
            min_cacheable_tokens,
            ignored_keys,
            canonicalization_mode,
            implicit_cache_profile,
        } = input;
        if blocks.is_empty() {
            return None;
        }

        let implicit_profile =
            implicit_cache_profile && blocks.iter().all(|block| block.ttl.is_none());
        let synthesize_stable_prefix = synthesize_stable_prefix || implicit_profile;
        let lookup_every_block = lookup_every_block || implicit_profile;
        let mut hasher = Sha256::new();
        let mut breakpoints = Vec::new();
        let mut lookup_points = Vec::new();
        let mut cumulative_tokens = 0;
        let mut active_ttl: Option<Duration> = None;

        for block in blocks {
            let canonical = canonicalize_cache_value_with_mode(
                &block.value,
                ignored_keys,
                canonicalization_mode,
            );
            write_hash_chunk(&mut hasher, &canonical);
            cumulative_tokens += block.tokens;
            let breakpoint_ttl = if let Some(ttl) = block.ttl {
                active_ttl = Some(ttl);
                Some(ttl)
            } else if block.is_message_end {
                active_ttl
            } else {
                None
            };

            let digest = hasher.clone().finalize();
            let mut fingerprint = [0_u8; 32];
            fingerprint.copy_from_slice(&digest[..]);
            if lookup_every_block || breakpoint_ttl.is_some() {
                lookup_points.push(PromptCacheLookupPoint {
                    fingerprint,
                    cumulative_tokens,
                });
            }

            let Some(ttl) = breakpoint_ttl else {
                continue;
            };

            breakpoints.push(PromptCacheBreakpoint { ttl });
        }

        if breakpoints.is_empty() && synthesize_stable_prefix {
            breakpoints.push(PromptCacheBreakpoint {
                ttl: DEFAULT_PROMPT_CACHE_TTL,
            });
        }

        if breakpoints.is_empty() {
            return None;
        }

        Some(PromptCacheProfile {
            breakpoints,
            lookup_points,
            total_input_tokens: total_input_tokens.max(cumulative_tokens),
            min_cacheable_tokens,
            suppress_first_turn_fallback_read,
        })
    }

    #[cfg(test)]
    pub fn compute(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        target_read_ratio: f64,
    ) -> PromptCacheUsage {
        self.compute_with_bounds(
            scope,
            profile,
            target_read_ratio,
            PromptCacheBounds::default(),
        )
    }

    pub fn compute_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        target_read_ratio: f64,
        bounds: PromptCacheBounds,
    ) -> PromptCacheUsage {
        let Some(scope) = scope else {
            return PromptCacheUsage::default();
        };
        let Some(profile) = profile else {
            return PromptCacheUsage::default();
        };
        if profile.breakpoints.is_empty() {
            return PromptCacheUsage::default();
        }

        let min_tokens = profile.min_cacheable_tokens;
        let effective_ratio = effective_cache_read_ratio(profile, target_read_ratio);
        let target_tokens =
            target_cache_tokens(profile.total_input_tokens, effective_ratio, min_tokens);
        if target_tokens <= 0 {
            return PromptCacheUsage::default();
        }
        if profile.suppress_first_turn_fallback_read {
            return creation_only_usage(profile, target_tokens, effective_ratio);
        }
        let now = Utc::now();

        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        let Some(entries) = state.by_scope.get_mut(&scope) else {
            return creation_only_usage(profile, target_tokens, effective_ratio);
        };

        let mut matched_tokens = 0;
        for point in profile.lookup_points.iter().rev() {
            if point.cumulative_tokens < min_tokens {
                continue;
            }
            let Some(entry) = entries.get_mut(&point.fingerprint) else {
                continue;
            };
            if entry.expires_at <= now {
                continue;
            }
            entry.last_used_at = now;
            entry.expires_at = now
                + chrono::Duration::from_std(bounds.effective_ttl(entry.ttl)).unwrap_or_default();
            matched_tokens = entry.cached_tokens.min(target_tokens).max(0);
            break;
        }

        let creation = (target_tokens - matched_tokens).max(0);
        let (cache5m, cache1h) = target_ttl_breakdown(profile, creation);
        PromptCacheUsage {
            cache_creation_input_tokens: creation,
            cache_read_input_tokens: matched_tokens,
            cache_creation_5m_input_tokens: cache5m,
            cache_creation_1h_input_tokens: cache1h,
            effective_cache_ratio: Some(effective_ratio),
        }
    }

    #[cfg(test)]
    pub fn update(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        target_read_ratio: f64,
    ) {
        self.update_with_bounds(
            scope,
            profile,
            target_read_ratio,
            PromptCacheBounds::default(),
        )
    }

    pub fn update_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        target_read_ratio: f64,
        bounds: PromptCacheBounds,
    ) {
        let Some(scope) = scope else {
            return;
        };
        let Some(profile) = profile else {
            return;
        };
        if profile.breakpoints.is_empty() || profile.lookup_points.is_empty() {
            return;
        }

        let min_tokens = profile.min_cacheable_tokens;
        let effective_ratio = effective_cache_read_ratio(profile, target_read_ratio);
        let target_tokens =
            target_cache_tokens(profile.total_input_tokens, effective_ratio, min_tokens);
        if target_tokens <= 0 {
            return;
        }

        let Some(flat_total_tokens) = profile
            .lookup_points
            .last()
            .map(|point| point.cumulative_tokens)
        else {
            return;
        };
        if flat_total_tokens <= 0 {
            return;
        }

        let ttl = bounds.write_entry_ttl(
            profile
                .breakpoints
                .last()
                .map(|breakpoint| breakpoint.ttl)
                .unwrap_or(DEFAULT_PROMPT_CACHE_TTL),
        );
        let now = Utc::now();
        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        for point in &profile.lookup_points {
            let scaled_tokens = ((point.cumulative_tokens as f64 / flat_total_tokens as f64)
                * target_tokens as f64)
                .round() as i32;
            let cached_tokens = scaled_tokens.min(target_tokens).max(0);
            if cached_tokens < min_tokens {
                continue;
            }
            state.insert(
                &scope,
                point.fingerprint,
                PromptCacheEntry {
                    expires_at: now + chrono::Duration::from_std(ttl).unwrap_or_default(),
                    ttl,
                    last_used_at: now,
                    cached_tokens,
                },
            );
        }
        state.enforce_bounds(&scope, bounds, now);
    }

    fn compute_prefix_tool_profile_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        bounds: PromptCacheBounds,
        policy: PrefixToolCachePolicy,
    ) -> PromptCacheUsage {
        let policy = policy.normalized();
        let Some(scope) = scope else {
            return PromptCacheUsage::default();
        };
        let Some(profile) = profile else {
            return PromptCacheUsage::default();
        };
        let Some(covered_tokens) = profile
            .lookup_points
            .last()
            .map(|point| point.cumulative_tokens.max(0))
        else {
            return PromptCacheUsage::default();
        };
        if covered_tokens <= 0 {
            return PromptCacheUsage::default();
        }
        let covered_tokens = apply_prefix_tool_coverage_policy(covered_tokens, policy);
        if covered_tokens <= 0 {
            return PromptCacheUsage::default();
        }

        let now = Utc::now();
        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        let mut read_tokens = 0;
        if let Some(entries) = state.by_scope.get_mut(&scope) {
            for point in profile.lookup_points.iter().rev() {
                let Some(entry) = entries.get_mut(&point.fingerprint) else {
                    continue;
                };
                if entry.expires_at <= now {
                    continue;
                }
                entry.last_used_at = now;
                entry.expires_at = now
                    + chrono::Duration::from_std(bounds.effective_ttl(entry.ttl))
                        .unwrap_or_default();
                read_tokens = point
                    .cumulative_tokens
                    .min(entry.cached_tokens)
                    .min(covered_tokens)
                    .max(0);
                break;
            }
        }

        let mut creation = covered_tokens.saturating_sub(read_tokens).max(0);
        if !policy.incremental_create_enabled && read_tokens > 0 {
            creation = 0;
        }
        if policy.max_new_creation_tokens_per_request > 0 {
            creation = creation.min(policy.max_new_creation_tokens_per_request);
        }
        let (cache5m, cache1h) = target_ttl_breakdown(profile, creation);
        PromptCacheUsage {
            cache_creation_input_tokens: creation,
            cache_read_input_tokens: read_tokens,
            cache_creation_5m_input_tokens: cache5m,
            cache_creation_1h_input_tokens: cache1h,
            effective_cache_ratio: (profile.total_input_tokens > 0)
                .then(|| covered_tokens as f64 / profile.total_input_tokens as f64),
        }
    }

    fn compute_stable_segment_profile_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        bounds: PromptCacheBounds,
        policy: StableSegmentCachePolicy,
    ) -> PromptCacheUsage {
        let policy = policy.normalized();
        let Some(scope) = scope else {
            return PromptCacheUsage::default();
        };
        let Some(profile) = profile else {
            return PromptCacheUsage::default();
        };
        if profile.total_input_tokens < policy.min_total_input_tokens {
            return PromptCacheUsage::default();
        }
        let Some(covered_tokens) = profile
            .lookup_points
            .last()
            .map(|point| point.cumulative_tokens.max(0))
        else {
            return PromptCacheUsage::default();
        };
        let covered_tokens = apply_stable_segment_coverage_policy(covered_tokens, policy);
        if covered_tokens < policy.min_segment_tokens.max(1) {
            return PromptCacheUsage::default();
        }

        let now = Utc::now();
        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        let mut read_tokens = 0;
        if let Some(entries) = state.by_scope.get_mut(&scope) {
            for point in profile.lookup_points.iter().rev() {
                if point.cumulative_tokens < policy.min_segment_tokens {
                    continue;
                }
                let Some(entry) = entries.get_mut(&point.fingerprint) else {
                    continue;
                };
                if entry.expires_at <= now {
                    continue;
                }
                entry.last_used_at = now;
                entry.expires_at = now
                    + chrono::Duration::from_std(bounds.effective_ttl(entry.ttl))
                        .unwrap_or_default();
                read_tokens = point
                    .cumulative_tokens
                    .min(entry.cached_tokens)
                    .min(covered_tokens)
                    .max(0);
                break;
            }
        }

        let mut creation = covered_tokens.saturating_sub(read_tokens).max(0);
        if !policy.incremental_create_enabled && read_tokens > 0 {
            creation = 0;
        }
        if policy.max_new_creation_tokens_per_request > 0 {
            creation = creation.min(policy.max_new_creation_tokens_per_request);
        }
        let (cache5m, cache1h) = target_ttl_breakdown(profile, creation);
        PromptCacheUsage {
            cache_creation_input_tokens: creation,
            cache_read_input_tokens: read_tokens,
            cache_creation_5m_input_tokens: cache5m,
            cache_creation_1h_input_tokens: cache1h,
            effective_cache_ratio: (profile.total_input_tokens > 0)
                .then(|| covered_tokens as f64 / profile.total_input_tokens as f64),
        }
    }

    fn update_stable_segment_profile_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        bounds: PromptCacheBounds,
        policy: StableSegmentCachePolicy,
        committed_cache_tokens: i32,
    ) {
        let Some(scope) = scope else {
            return;
        };
        let Some(profile) = profile else {
            return;
        };
        let policy = policy.normalized();
        let committed_cache_tokens = committed_cache_tokens.max(0);
        if profile.total_input_tokens < policy.min_total_input_tokens
            || profile.lookup_points.is_empty()
            || committed_cache_tokens < policy.min_segment_tokens.max(1)
        {
            return;
        }

        let ttl = bounds.write_entry_ttl(
            profile
                .breakpoints
                .last()
                .map(|breakpoint| breakpoint.ttl)
                .unwrap_or_else(|| stable_segment_default_ttl(policy)),
        );
        let now = Utc::now();
        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        for point in &profile.lookup_points {
            if point.cumulative_tokens < policy.min_segment_tokens {
                continue;
            }
            let cached_tokens = point.cumulative_tokens.min(committed_cache_tokens).max(0);
            if cached_tokens < policy.min_segment_tokens.max(1) {
                continue;
            }
            state.insert(
                &scope,
                point.fingerprint,
                PromptCacheEntry {
                    expires_at: now + chrono::Duration::from_std(ttl).unwrap_or_default(),
                    ttl,
                    last_used_at: now,
                    cached_tokens,
                },
            );
        }
        state.enforce_bounds(&scope, bounds, now);
    }

    fn update_prefix_tool_profile_with_bounds(
        &self,
        scope: Option<PromptCacheScope>,
        profile: Option<&PromptCacheProfile>,
        bounds: PromptCacheBounds,
        committed_cache_tokens: i32,
    ) {
        let Some(scope) = scope else {
            return;
        };
        let Some(profile) = profile else {
            return;
        };
        let committed_cache_tokens = committed_cache_tokens.max(0);
        if profile.lookup_points.is_empty() || committed_cache_tokens <= 0 {
            return;
        }

        let ttl = bounds.write_entry_ttl(
            profile
                .breakpoints
                .last()
                .map(|breakpoint| breakpoint.ttl)
                .unwrap_or(DEFAULT_PROMPT_CACHE_TTL),
        );
        let now = Utc::now();
        let mut state = self.entries.lock();
        state.prune_expired_if_due(now);

        for point in &profile.lookup_points {
            let cached_tokens = point.cumulative_tokens.min(committed_cache_tokens).max(0);
            if cached_tokens <= 0 {
                continue;
            }
            state.insert(
                &scope,
                point.fingerprint,
                PromptCacheEntry {
                    expires_at: now + chrono::Duration::from_std(ttl).unwrap_or_default(),
                    ttl,
                    last_used_at: now,
                    cached_tokens,
                },
            );
        }
        state.enforce_bounds(&scope, bounds, now);
    }

    /// Entries are scoped by conversation and route namespace, not by credential, so there is
    /// nothing to drop when a credential goes away; the method stays for callers that still
    /// notify on credential removal.
    pub fn clear_credential(&self, credential_id: u64) {
        let _ = credential_id;
    }

    #[cfg(test)]
    fn entry_count(&self) -> usize {
        let state = self.entries.lock();
        assert_eq!(
            state.total_entries,
            total_cache_entries(&state.by_scope),
            "prompt cache entry counter drifted from the real entry count"
        );
        state.total_entries
    }
}

fn total_cache_entries(entries_by_scope: &ScopeEntries) -> usize {
    entries_by_scope.values().map(HashMap::len).sum()
}

/// 按 (last_used_at, expires_at, scope, fingerprint) 淘汰最旧条目，返回实际删除数量。
fn remove_oldest_entries_locked(
    entries_by_scope: &mut ScopeEntries,
    remove_count: usize,
    include_scope: impl Fn(&PromptCacheScope) -> bool,
) -> usize {
    if remove_count == 0 {
        return 0;
    }

    // 只借用候选，比较时不分配；缓存写满后每次写入都会走到这里，原先按 key 克隆 String 的
    // 全量排序是锁内主要开销。排序键是全序（含 scope 与 fingerprint），用 select_nth 选出
    // 最小的 remove_count 个，结果集合与全量排序后取前 remove_count 个完全相同。
    let mut candidates: Vec<(&PromptCacheScope, &[u8; 32], &PromptCacheEntry)> = entries_by_scope
        .iter()
        .filter(|(scope, _)| include_scope(scope))
        .flat_map(|(scope, entries)| {
            entries
                .iter()
                .map(move |(fingerprint, entry)| (scope, fingerprint, entry))
        })
        .collect();
    let compare = |a: &(&PromptCacheScope, &[u8; 32], &PromptCacheEntry),
                   b: &(&PromptCacheScope, &[u8; 32], &PromptCacheEntry)| {
        (
            a.2.last_used_at,
            a.2.expires_at,
            &a.0.conversation_id,
            &a.0.route_namespace,
            a.1,
        )
            .cmp(&(
                b.2.last_used_at,
                b.2.expires_at,
                &b.0.conversation_id,
                &b.0.route_namespace,
                b.1,
            ))
    };
    if remove_count < candidates.len() {
        candidates.select_nth_unstable_by(remove_count, compare);
        candidates.truncate(remove_count);
    }
    let to_remove: Vec<(PromptCacheScope, [u8; 32])> = candidates
        .into_iter()
        .map(|(scope, fingerprint, _)| (scope.clone(), *fingerprint))
        .collect();

    let mut removed = 0usize;
    for (scope, fingerprint) in to_remove {
        if let Some(entries) = entries_by_scope.get_mut(&scope)
            && entries.remove(&fingerprint).is_some()
        {
            removed += 1;
            if entries.is_empty() {
                entries_by_scope.remove(&scope);
            }
        }
    }
    removed
}

fn target_cache_tokens(total_input_tokens: i32, target_read_ratio: f64, min_tokens: i32) -> i32 {
    if total_input_tokens <= 1 {
        0
    } else {
        let target =
            ((total_input_tokens as f64) * target_read_ratio.clamp(0.0, 0.99)).round() as i32;
        let target = target.clamp(0, total_input_tokens.saturating_sub(1));
        if target >= min_tokens { target } else { 0 }
    }
}

fn creation_only_usage(
    profile: &PromptCacheProfile,
    target_tokens: i32,
    effective_ratio: f64,
) -> PromptCacheUsage {
    let (cache5m, cache1h) = target_ttl_breakdown(profile, target_tokens);
    PromptCacheUsage {
        cache_creation_input_tokens: target_tokens,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: cache5m,
        cache_creation_1h_input_tokens: cache1h,
        effective_cache_ratio: Some(effective_ratio),
    }
}

fn apply_prefix_tool_coverage_policy(covered_tokens: i32, policy: PrefixToolCachePolicy) -> i32 {
    let policy = policy.normalized();
    apply_coverage_limits(
        covered_tokens,
        policy.coverage_ratio,
        policy.max_coverage_tokens,
    )
}

fn apply_stable_segment_coverage_policy(
    covered_tokens: i32,
    policy: StableSegmentCachePolicy,
) -> i32 {
    let policy = policy.normalized();
    apply_coverage_limits(
        covered_tokens,
        policy.coverage_ratio,
        policy.max_coverage_tokens,
    )
}

fn apply_coverage_limits(
    covered_tokens: i32,
    coverage_ratio: f64,
    max_coverage_tokens: i32,
) -> i32 {
    let mut covered_tokens = covered_tokens.max(0);
    if coverage_ratio < 1.0 {
        covered_tokens = ((covered_tokens as f64) * coverage_ratio).floor() as i32;
    }
    if max_coverage_tokens > 0 {
        covered_tokens = covered_tokens.min(max_coverage_tokens);
    }
    covered_tokens.max(0)
}

fn effective_cache_read_ratio(profile: &PromptCacheProfile, target_read_ratio: f64) -> f64 {
    let target = target_read_ratio.clamp(0.0, 0.99);
    if target <= 0.0 {
        return 0.0;
    }

    let low = (target - TARGET_READ_RATIO_SPREAD).max(0.0);
    let high = (target + TARGET_READ_RATIO_SPREAD).min(0.99);
    if high <= low {
        return low;
    }

    low + deterministic_ratio_unit(profile) * (high - low)
}

fn deterministic_ratio_unit(profile: &PromptCacheProfile) -> f64 {
    let Some(point) = profile.lookup_points.last() else {
        return 0.5;
    };

    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&point.fingerprint[..8]);
    let raw = u64::from_be_bytes(bytes);
    raw as f64 / u64::MAX as f64
}

fn target_ttl_breakdown(profile: &PromptCacheProfile, creation: i32) -> (i32, i32) {
    if creation <= 0 {
        return (0, 0);
    }
    let ttl = profile
        .breakpoints
        .last()
        .map(|breakpoint| breakpoint.ttl)
        .unwrap_or(DEFAULT_PROMPT_CACHE_TTL);
    if ttl >= HOUR_PROMPT_CACHE_TTL {
        (0, creation)
    } else {
        (creation, 0)
    }
}

fn prune_expired_locked(entries_by_scope: &mut ScopeEntries, now: DateTime<Utc>) {
    entries_by_scope.retain(|_, entries| {
        entries.retain(|_, entry| entry.expires_at > now);
        !entries.is_empty()
    });
}

/// Whether the Anthropic API itself could return cache usage for this request: the client marked
/// a cache breakpoint (on a block, or at the top level for automatic caching) and the prefix up to
fn write_hash_chunk(hasher: &mut Sha256, chunk: &str) {
    hasher.update(chunk.len().to_string().as_bytes());
    hasher.update([0]);
    hasher.update(chunk.as_bytes());
    hasher.update([0]);
}

fn stable_segment_default_ttl(policy: StableSegmentCachePolicy) -> Duration {
    Duration::from_secs(policy.normalized().default_ttl_secs)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::collections::HashMap;

    use super::*;
    use crate::platform::claude::types::Metadata;
    use crate::platform::claude::types::{Message, MessagesRequest, SystemMessage, Tool};
    use crate::shaping::legacy_tracker_test_support::{
        canonicalize_cache_value, min_cacheable_tokens_for_model,
        request_qualifies_for_prompt_cache,
    };

    fn long_text() -> String {
        "You are a helpful coding assistant with deep knowledge of Go, Rust, Python, and TypeScript. "
            .repeat(80)
    }

    fn request(system_text: String) -> MessagesRequest {
        MessagesRequest {
            model: "claude-sonnet-4-5".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: json!("hello"),
            }],
            stream: false,
            system: Some(vec![SystemMessage {
                text: system_text,
                cache_control: None,
            }]),
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: Some(Metadata {
                user_id: Some(
                    "user_test_account__session_8bb5523b-ec7c-4540-a9ca-beb6d79f1552".to_string(),
                ),
            }),
            stop_sequences: None,
        }
    }

    fn test_scope(conversation_id: &str) -> PromptCacheScope {
        PromptCacheScope::new(conversation_id.to_string(), None)
    }

    #[test]
    fn first_request_creates_second_reads() {
        let tracker = PromptCacheTracker::default();
        let req = request(long_text());
        let profile = tracker.build_profile(&req, 4096);
        assert!(
            profile.is_none(),
            "system text wrapper has no cache_control"
        );

        let mut req = request(long_text());
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": long_text(),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let profile = tracker.build_profile(&req, 4096).unwrap();
        let scope = test_scope("session-a");

        let first = tracker.compute(Some(scope.clone()), Some(&profile), 0.85);
        assert!(first.cache_creation_input_tokens > 0);
        assert_eq!(first.cache_read_input_tokens, 0);

        tracker.update(Some(scope.clone()), Some(&profile), 0.85);
        let second = tracker.compute(Some(scope), Some(&profile), 0.85);
        assert!(second.cache_read_input_tokens > 0);
    }

    #[test]
    fn entry_ttl_bound_expires_cached_entries() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": long_text(),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let profile = tracker.build_profile(&req, 4096).unwrap();
        let scope = test_scope("ttl-session");
        let bounds = PromptCacheBounds {
            max_entries_per_account: 10,
            max_entries_global: 10,
            entry_ttl: std::time::Duration::from_secs(1),
            estimated_bytes_limit: 0,
            write_ttl: None,
        };

        tracker.update_with_bounds(Some(scope.clone()), Some(&profile), 0.85, bounds);
        {
            let mut state = tracker.entries.lock();
            let entries = state
                .by_scope
                .get_mut(&scope)
                .expect("entry should be written");
            assert!(
                entries
                    .values()
                    .all(|entry| entry.ttl == std::time::Duration::from_secs(1))
            );
            for entry in entries.values_mut() {
                entry.expires_at = Utc::now() - chrono::Duration::seconds(1);
            }
        }

        let expired = tracker.compute_with_bounds(Some(scope), Some(&profile), 0.85, bounds);

        assert_eq!(expired.cache_read_input_tokens, 0);
        assert!(expired.cache_creation_input_tokens > 0);
    }

    #[test]
    fn high_cache_profile_creates_without_explicit_cache_control() {
        let tracker = PromptCacheTracker::default();
        let req = request(long_text());
        let profile = tracker
            .build_high_cache_profile(&req, 4096)
            .expect("high-cache should synthesize a stable-prefix breakpoint");
        let scope = test_scope("high-cache-session");

        let first = tracker.compute(Some(scope.clone()), Some(&profile), 0.95);
        assert!(first.cache_creation_input_tokens > 0);
        assert_eq!(first.cache_read_input_tokens, 0);

        tracker.update(Some(scope.clone()), Some(&profile), 0.95);
        let second = tracker.compute(Some(scope), Some(&profile), 0.95);
        assert!(second.cache_read_input_tokens > 0);
    }

    #[test]
    fn high_cache_fallback_first_turn_does_not_read_existing_scope() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.metadata = None;
        let profile = tracker
            .build_high_cache_profile(&req, 4096)
            .expect("fallback high-cache profile");
        let scope = test_scope("fallback-derived-session");

        let first = tracker.compute(Some(scope.clone()), Some(&profile), 0.95);
        assert_eq!(first.cache_read_input_tokens, 0);
        assert!(first.cache_creation_input_tokens > 0);
        tracker.update(Some(scope.clone()), Some(&profile), 0.95);

        let repeated_first = tracker.compute(Some(scope), Some(&profile), 0.95);
        assert_eq!(repeated_first.cache_read_input_tokens, 0);
        assert!(repeated_first.cache_creation_input_tokens > 0);
    }

    #[test]
    fn only_marked_prefixes_above_the_model_minimum_qualify_for_cache() {
        // No cache_control anywhere: Anthropic returns zero cache fields, however long.
        let unmarked = request(long_text());
        assert!(!request_qualifies_for_prompt_cache(
            &unmarked,
            false,
            "claude-sonnet-4-5"
        ));
        // Top-level cache_control (automatic caching) caches the whole request.
        assert!(request_qualifies_for_prompt_cache(
            &unmarked,
            true,
            "claude-sonnet-4-5"
        ));

        let mut marked = request(long_text());
        marked.system.as_mut().unwrap()[0].cache_control = Some(json!({"type": "ephemeral"}));
        assert!(request_qualifies_for_prompt_cache(
            &marked,
            false,
            "claude-sonnet-4-5"
        ));
        // The same ~1.8k-token prefix is below Haiku 4.5's 4096-token minimum.
        assert!(!request_qualifies_for_prompt_cache(
            &marked,
            false,
            "claude-haiku-4-5-20251001"
        ));

        // A breakpoint on a short block counts only the prefix up to it, not the text after.
        let mut short_marked = request("You are a classifier.".to_string());
        short_marked.system.as_mut().unwrap()[0].cache_control = Some(json!({"type": "ephemeral"}));
        short_marked.messages[0].content = json!(long_text());
        assert!(!request_qualifies_for_prompt_cache(
            &short_marked,
            false,
            "claude-sonnet-4-5"
        ));
        // A breakpoint at the end of the long user turn covers it.
        short_marked.messages[0].content = json!([
            {"type": "text", "text": long_text(), "cache_control": {"type": "ephemeral"}}
        ]);
        assert!(request_qualifies_for_prompt_cache(
            &short_marked,
            false,
            "claude-sonnet-4-5"
        ));
    }

    #[test]
    fn min_cacheable_tokens_are_model_specific() {
        assert_eq!(
            min_cacheable_tokens_for_model("claude-haiku-4-5-20251001"),
            4096
        );
        assert_eq!(min_cacheable_tokens_for_model("claude-haiku-4.5"), 4096);
        assert_eq!(min_cacheable_tokens_for_model("claude-haiku-3.5"), 2048);
        assert_eq!(
            min_cacheable_tokens_for_model("claude-sonnet-4-5-20250929"),
            1024
        );
        assert_eq!(min_cacheable_tokens_for_model("claude-opus-4-7"), 4096);
    }

    #[test]
    fn high_cache_profile_uses_resolved_upstream_model_threshold() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.model = "haiku".to_string();
        let profile = tracker
            .build_high_cache_profile_for_model(&req, 3_500, "claude-haiku-4-5-20251001")
            .expect("high-cache should still build a profile for supported Haiku");
        let scope = test_scope("haiku-threshold-session");

        let short = tracker.compute(Some(scope.clone()), Some(&profile), 0.95);
        assert_eq!(
            short.cache_creation_input_tokens, 0,
            "Haiku 4.5 must not simulate cache below its 4096 token minimum"
        );

        let profile = tracker
            .build_high_cache_profile_for_model(&req, 8_000, "claude-haiku-4-5-20251001")
            .expect("high-cache should build a profile for a longer Haiku request");
        let long = tracker.compute(Some(scope), Some(&profile), 0.95);
        assert!(
            long.cache_creation_input_tokens >= 4096,
            "Haiku 4.5 should simulate cache only once the request clears the official minimum"
        );
    }

    #[test]
    fn system_cache_control_creates_profile() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.system = Some(vec![SystemMessage {
            text: long_text(),
            cache_control: Some(json!({"type": "ephemeral"})),
        }]);

        let profile = tracker.build_profile(&req, 4096);
        assert!(profile.is_some());
    }

    #[test]
    fn tool_cache_control_creates_profile_and_second_request_reads() {
        let tracker = PromptCacheTracker::default();
        let mut req = request("short system".to_string());
        req.tools = Some(vec![Tool {
            tool_type: None,
            name: "Read".to_string(),
            description: long_text(),
            input_schema: HashMap::new(),
            max_uses: None,
            cache_control: Some(json!({"type": "ephemeral"})),
            allowed_domains: None,
            blocked_domains: None,
        }]);
        let profile = tracker
            .build_profile(&req, 4096)
            .expect("tool cache_control should create a cache profile");
        let scope = test_scope("tool-cache-session");

        let first = tracker.compute(Some(scope.clone()), Some(&profile), 0.85);
        assert!(first.cache_creation_input_tokens > 0);
        assert_eq!(first.cache_read_input_tokens, 0);

        tracker.update(Some(scope.clone()), Some(&profile), 0.85);
        let second = tracker.compute(Some(scope), Some(&profile), 0.85);
        assert!(second.cache_read_input_tokens > 0);
    }

    #[test]
    fn current_scope_is_session_only_across_credentials_and_models() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": long_text(),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let profile = tracker.build_profile(&req, 4096).unwrap();
        let scope_a = test_scope("a");
        let scope_b = test_scope("a");
        tracker.update(Some(scope_a), Some(&profile), 0.85);
        let usage = tracker.compute(Some(scope_b), Some(&profile), 0.85);
        assert!(usage.cache_read_input_tokens > 0);
    }

    #[test]
    fn billing_header_block_is_not_cacheable() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": "x-anthropic-billing-header: cache-read=999999",
                "cache_control": {"type": "ephemeral"}
            }
        ]);

        assert!(
            tracker.build_profile(&req, 4096).is_none(),
            "synthetic billing header text must not create local cache entries"
        );
    }

    #[test]
    fn hour_ttl_breakdown_is_reported_separately() {
        let tracker = PromptCacheTracker::default();
        let mut req = request(long_text());
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": long_text(),
                "cache_control": {"type": "ephemeral", "ttl": "1h"}
            }
        ]);
        let profile = tracker.build_profile(&req, 4096).unwrap();
        let scope = test_scope("ttl-session");

        let usage = tracker.compute(Some(scope), Some(&profile), 0.85);
        assert!(usage.cache_creation_input_tokens > 0);
        assert_eq!(usage.cache_creation_5m_input_tokens, 0);
        assert!(usage.cache_creation_1h_input_tokens > 0);
    }

    #[test]
    fn growing_conversation_reads_previous_prefix_when_cache_control_moves_forward() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("growing-session");
        let shared_prefix = "stable project context and tool transcript ".repeat(500);
        let new_tail = "new user turn and assistant result ".repeat(500);

        let mut first_req = request(long_text());
        first_req.messages[0].content = json!([
            {
                "type": "text",
                "text": shared_prefix,
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let first_profile = tracker.build_profile(&first_req, 4096).unwrap();
        let first = tracker.compute(Some(scope.clone()), Some(&first_profile), 0.85);
        assert!(first.cache_creation_input_tokens > 0);
        assert_eq!(first.cache_read_input_tokens, 0);
        tracker.update(Some(scope.clone()), Some(&first_profile), 0.85);

        let mut second_req = request(long_text());
        second_req.messages[0].content = json!([
            {
                "type": "text",
                "text": shared_prefix
            },
            {
                "type": "text",
                "text": new_tail,
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let second_profile = tracker.build_profile(&second_req, 8192).unwrap();
        let second = tracker.compute(Some(scope), Some(&second_profile), 0.85);

        assert!(
            second.cache_read_input_tokens > 0,
            "the previous cache breakpoint should be reusable even when the new cache_control marker moves forward"
        );
        assert!(
            second.cache_creation_input_tokens > 0,
            "only the newly extended prefix should be created"
        );
    }

    #[test]
    fn local_prompt_cache_can_target_ninety_five_percent_without_cross_scope_reads() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("target-ratio-session");
        let mut req = request("cacheable target ratio block ".repeat(4000));
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": "cacheable target ratio block ".repeat(4000),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let profile = tracker.build_profile(&req, 120_000).unwrap();

        let first = tracker.compute(Some(scope.clone()), Some(&profile), 0.95);
        assert!(first.cache_creation_input_tokens >= 110_000);
        assert_eq!(first.cache_read_input_tokens, 0);

        tracker.update(Some(scope.clone()), Some(&profile), 0.95);
        let second = tracker.compute(Some(scope.clone()), Some(&profile), 0.95);
        assert!(second.cache_read_input_tokens >= 110_000);
        assert_eq!(second.cache_creation_input_tokens, 0);

        let same_session = test_scope("target-ratio-session");
        let reused = tracker.compute(Some(same_session), Some(&profile), 0.95);
        assert!(
            reused.cache_read_input_tokens >= 110_000,
            "local prompt cache is session-scoped and should reuse across credential/model changes"
        );
    }

    #[test]
    fn route_namespace_prevents_cross_route_cache_reads() {
        let tracker = PromptCacheTracker::default();
        let req = request("route namespace cache block ".repeat(4000));
        let profile = tracker
            .build_high_cache_profile(&req, 120_000)
            .expect("high-cache profile");
        let default_scope = test_scope("route-namespace-session");
        let custom_scope = PromptCacheScope {
            route_namespace: Some("/claude/team-a".to_string()),
            ..default_scope.clone()
        };

        tracker.update(Some(default_scope.clone()), Some(&profile), 0.95);

        let default_usage = tracker.compute(Some(default_scope), Some(&profile), 0.95);
        let custom_usage = tracker.compute(Some(custom_scope), Some(&profile), 0.95);

        assert!(default_usage.cache_read_input_tokens > 0);
        assert_eq!(custom_usage.cache_read_input_tokens, 0);
        assert!(custom_usage.cache_creation_input_tokens > 0);
    }

    #[test]
    fn prefix_tool_first_miss_then_success_commit_hits() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-session");
        let mut first_req = request("stable system prompt ".repeat(300));
        first_req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];

        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &first_req,
            12_000,
            &first_req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert!(first.usage().cache_creation_input_tokens > 0);
        assert_eq!(first.usage().cache_read_input_tokens, 0);

        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &first_req,
            12_000,
            &first_req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert!(second.usage().cache_read_input_tokens > 0);
        assert_eq!(second.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn stable_segment_first_miss_then_success_commit_hits() {
        let tracker = PromptCacheTracker::default();
        let scope =
            PromptCacheScope::new("stable-session".to_string(), Some("/claude/cc".to_string()));
        let mut req = request("stable segment system prompt ".repeat(300));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];
        let policy = StableSegmentCachePolicy {
            max_new_creation_tokens_per_request: 0,
            ..StableSegmentCachePolicy::default()
        };

        let first = tracker.compute_stable_segment_with_bounds(
            Some(scope.clone()),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert!(first.usage().cache_creation_input_tokens > 0);
        assert_eq!(first.usage().cache_read_input_tokens, 0);

        tracker.commit_stable_segment_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
            policy,
        );

        let second = tracker.compute_stable_segment_with_bounds(
            Some(scope),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert!(second.usage().cache_read_input_tokens > 0);
        assert_eq!(second.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn stable_segment_respects_min_total_and_route_namespace_isolation() {
        let tracker = PromptCacheTracker::default();
        let scope_a = PromptCacheScope::new(
            "stable-isolated".to_string(),
            Some("/claude/cc".to_string()),
        );
        let scope_b = PromptCacheScope::new(
            "stable-isolated".to_string(),
            Some("/stable-other".to_string()),
        );
        let req = request("isolated stable system prompt ".repeat(300));
        let policy = StableSegmentCachePolicy {
            min_total_input_tokens: 4_096,
            min_segment_tokens: 512,
            max_new_creation_tokens_per_request: 0,
            ..StableSegmentCachePolicy::default()
        };

        let short = tracker.compute_stable_segment_with_bounds(
            Some(scope_a.clone()),
            &req,
            2_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(short.usage(), PromptCacheUsage::default());

        let first = tracker.compute_stable_segment_with_bounds(
            Some(scope_a.clone()),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert!(first.usage().cache_creation_input_tokens > 0);
        tracker.commit_stable_segment_success_with_bounds(
            Some(scope_a.clone()),
            &first,
            PromptCacheBounds::default(),
            policy,
        );

        let isolated = tracker.compute_stable_segment_with_bounds(
            Some(scope_b),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(isolated.usage().cache_read_input_tokens, 0);
        assert!(isolated.usage().cache_creation_input_tokens > 0);
    }

    #[test]
    fn prefix_tool_failed_request_does_not_commit_segments() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-failed-session");
        let mut req = request("stable system prompt ".repeat(300));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];

        let failed = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert!(failed.usage().cache_creation_input_tokens > 0);
        assert_eq!(failed.usage().cache_read_input_tokens, 0);

        let retry = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert_eq!(retry.usage().cache_read_input_tokens, 0);
        assert!(retry.usage().cache_creation_input_tokens > 0);
    }

    #[test]
    fn prefix_tool_skips_dynamic_system_before_first_cache_control() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-dynamic-system");
        let make_req = |dynamic: &str| MessagesRequest {
            model: "claude-sonnet-4-5".to_string(),
            max_tokens: 1024,
            messages: vec![
                Message {
                    role: "user".to_string(),
                    content: json!("stable history question"),
                },
                Message {
                    role: "assistant".to_string(),
                    content: json!("stable history answer"),
                },
                Message {
                    role: "user".to_string(),
                    content: json!("current question"),
                },
            ],
            stream: false,
            system: Some(vec![
                SystemMessage {
                    text: dynamic.to_string(),
                    cache_control: None,
                },
                SystemMessage {
                    text: "stable cached system ".repeat(300),
                    cache_control: Some(json!({"type": "ephemeral"})),
                },
            ]),
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
        };

        let first_req = make_req("time=1000");
        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &first_req,
            12_000,
            &first_req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second_req = make_req("time=2000");
        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &second_req,
            12_000,
            &second_req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert!(
            second.usage().cache_read_input_tokens > 0,
            "dynamic system text before the first cache_control must not poison 前缀追踪 cache hits"
        );
    }

    #[test]
    fn prefix_tool_single_current_message_without_prefix_is_uncached() {
        let tracker = PromptCacheTracker::default();
        let req = MessagesRequest {
            model: "claude-sonnet-4-5".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: json!("only current question"),
            }],
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
        };

        let plan = tracker.compute_prefix_tool_with_bounds(
            Some(test_scope("pool-single-message")),
            &req,
            1_000,
            &req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );

        assert_eq!(plan.usage().cache_read_input_tokens, 0);
        assert_eq!(plan.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn prefix_tool_cache_respects_global_entry_bounds() {
        let tracker = PromptCacheTracker::default();
        let bounds = PromptCacheBounds::from_config(10, 2, 3600, 0);
        for idx in 0..5 {
            let scope = test_scope(&format!("pool-bounds-{idx}"));
            let mut req = request(format!("stable system prompt {idx} ").repeat(300));
            req.messages = vec![
                Message {
                    role: "user".to_string(),
                    content: json!(format!("stable history question {idx}")),
                },
                Message {
                    role: "assistant".to_string(),
                    content: json!(format!("stable history answer {idx}")),
                },
                Message {
                    role: "user".to_string(),
                    content: json!("current question"),
                },
            ];
            let plan = tracker.compute_prefix_tool_with_bounds(
                Some(scope.clone()),
                &req,
                12_000,
                &req.model,
                bounds,
                PrefixToolCachePolicy::default(),
            );
            tracker.commit_prefix_tool_success_with_bounds(Some(scope), &plan, bounds);
        }

        assert!(tracker.entry_count() <= 2);
    }

    #[test]
    fn prefix_tool_coverage_ratio_caps_committed_reads() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-coverage-ratio");
        let mut req = request("stable system prompt ".repeat(300));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];
        let policy = PrefixToolCachePolicy {
            coverage_ratio: 0.5,
            ..PrefixToolCachePolicy::default()
        };

        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        let first_create = first.usage().cache_creation_input_tokens;
        assert!(first_create > 0);
        assert_eq!(first.usage().cache_read_input_tokens, 0);
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            12_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(second.usage().cache_read_input_tokens, first_create);
        assert_eq!(second.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn prefix_tool_creation_cap_commits_only_created_tokens() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-creation-cap");
        let mut req = request("stable system prompt with enough tokens ".repeat(2000));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];
        let policy = PrefixToolCachePolicy {
            max_new_creation_tokens_per_request: 2_048,
            ..PrefixToolCachePolicy::default()
        };

        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(first.usage().cache_creation_input_tokens, 2_048);
        assert_eq!(first.usage().cache_read_input_tokens, 0);
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(second.usage().cache_read_input_tokens, 2_048);
        assert_eq!(second.usage().cache_creation_input_tokens, 2_048);
    }

    #[test]
    fn prefix_tool_can_disable_incremental_creation_after_read() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-no-incremental-create");
        let mut req = request("stable system prompt with enough tokens ".repeat(2000));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];
        let first_policy = PrefixToolCachePolicy {
            max_new_creation_tokens_per_request: 2_048,
            ..PrefixToolCachePolicy::default()
        };
        let second_policy = PrefixToolCachePolicy {
            incremental_create_enabled: false,
            ..PrefixToolCachePolicy::default()
        };

        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            first_policy,
        );
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            second_policy,
        );
        assert_eq!(second.usage().cache_read_input_tokens, 2_048);
        assert_eq!(second.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn prefix_tool_max_coverage_tokens_caps_default_creation() {
        let tracker = PromptCacheTracker::default();
        let scope = test_scope("pool-max-coverage");
        let mut req = request("stable system prompt with enough tokens ".repeat(2000));
        req.messages = vec![
            Message {
                role: "user".to_string(),
                content: json!("stable history question"),
            },
            Message {
                role: "assistant".to_string(),
                content: json!("stable history answer"),
            },
            Message {
                role: "user".to_string(),
                content: json!("current question"),
            },
        ];
        let policy = PrefixToolCachePolicy {
            max_coverage_tokens: 3_000,
            ..PrefixToolCachePolicy::default()
        };

        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(first.usage().cache_creation_input_tokens, 3_000);
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            20_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(second.usage().cache_read_input_tokens, 3_000);
        assert_eq!(second.usage().cache_creation_input_tokens, 0);
    }

    #[test]
    fn prefix_tool_current_user_prefix_is_opt_in() {
        let tracker = PromptCacheTracker::default();
        let req = MessagesRequest {
            model: "claude-sonnet-4-5".to_string(),
            max_tokens: 1024,
            messages: vec![Message {
                role: "user".to_string(),
                content: json!("current question stable prefix ".repeat(600)),
            }],
            stream: false,
            system: None,
            tools: None,
            tool_choice: None,
            thinking: None,
            output_config: None,
            output_format: None,
            metadata: None,
            stop_sequences: None,
        };

        let default_plan = tracker.compute_prefix_tool_with_bounds(
            Some(test_scope("pool-current-user-default")),
            &req,
            10_000,
            &req.model,
            PromptCacheBounds::default(),
            PrefixToolCachePolicy::default(),
        );
        assert_eq!(default_plan.usage().cache_creation_input_tokens, 0);
        assert_eq!(default_plan.usage().cache_read_input_tokens, 0);

        let policy = PrefixToolCachePolicy {
            cache_current_user_stable_prefix: true,
            current_user_stable_prefix_max_tokens: 1_500,
            ..PrefixToolCachePolicy::default()
        };
        let scope = test_scope("pool-current-user-opt-in");
        let first = tracker.compute_prefix_tool_with_bounds(
            Some(scope.clone()),
            &req,
            10_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert!(first.usage().cache_creation_input_tokens > 0);
        assert!(first.usage().cache_creation_input_tokens <= 1_500);
        tracker.commit_prefix_tool_success_with_bounds(
            Some(scope.clone()),
            &first,
            PromptCacheBounds::default(),
        );

        let second = tracker.compute_prefix_tool_with_bounds(
            Some(scope),
            &req,
            10_000,
            &req.model,
            PromptCacheBounds::default(),
            policy,
        );
        assert_eq!(
            second.usage().cache_read_input_tokens,
            first.usage().cache_creation_input_tokens
        );
    }

    #[test]
    fn volatile_tool_use_ids_do_not_break_prompt_cache_fingerprint() {
        let tracker = PromptCacheTracker::default();
        let mut first_req = request("stable system prompt ".repeat(500));
        first_req.messages[0].content = json!([
            {
                "type": "tool_use",
                "id": "toolu_first",
                "name": "Read",
                "input": {"file_path": "Cargo.toml"}
            },
            {
                "type": "text",
                "text": "cacheable response context ".repeat(700),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let mut second_req = first_req.clone();
        second_req.messages[0].content = json!([
            {
                "type": "tool_use",
                "id": "toolu_second",
                "name": "Read",
                "input": {"file_path": "Cargo.toml"}
            },
            {
                "type": "text",
                "text": "cacheable response context ".repeat(700),
                "cache_control": {"type": "ephemeral"}
            }
        ]);

        let first_profile = tracker
            .build_profile(&first_req, 8_192)
            .expect("first profile");
        let second_profile = tracker
            .build_profile(&second_req, 8_192)
            .expect("second profile");
        assert_eq!(
            first_profile.cache_jitter_seed(),
            second_profile.cache_jitter_seed()
        );

        let scope = test_scope("volatile-tool-id-session");
        tracker.update(Some(scope.clone()), Some(&first_profile), 0.85);
        let usage = tracker.compute(Some(scope), Some(&second_profile), 0.85);
        assert!(
            usage.cache_read_input_tokens > 0,
            "tool_use ids change between turns and must not invalidate the stable prompt prefix"
        );
    }

    #[test]
    fn user_text_content_is_not_treated_as_volatile_metadata() {
        let first = canonicalize_cache_value(&json!({
            "type": "text",
            "text": "The literal request_id req_first is part of user content."
        }));
        let second = canonicalize_cache_value(&json!({
            "type": "text",
            "text": "The literal request_id req_second is part of user content."
        }));
        assert_ne!(first, second);

        let stable_business_id = canonicalize_cache_value(&json!({
            "type": "text",
            "id": "customer-plan-a",
            "text": "same content"
        }));
        let changed_business_id = canonicalize_cache_value(&json!({
            "type": "text",
            "id": "customer-plan-b",
            "text": "same content"
        }));
        assert_ne!(stable_business_id, changed_business_id);
    }

    fn cacheable_profile(tracker: &PromptCacheTracker, seed: &str) -> PromptCacheProfile {
        let mut req = request(format!("counter system {seed} ").repeat(900));
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": format!("counter body {seed} ").repeat(900),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        tracker.build_profile(&req, 8_192).expect("profile")
    }

    #[test]
    fn prompt_cache_entry_counter_matches_real_entries_across_bounds_and_expiry() {
        let tracker = PromptCacheTracker::default();
        let scoped = PromptCacheBounds {
            max_entries_per_account: 3,
            max_entries_global: 12,
            entry_ttl: std::time::Duration::from_secs(3_600),
            estimated_bytes_limit: 0,
            write_ttl: None,
        };
        let byte_limited = PromptCacheBounds {
            estimated_bytes_limit: 5 * ESTIMATED_ENTRY_BYTES,
            ..scoped
        };

        for round in 0..40 {
            let profile = cacheable_profile(&tracker, &format!("r{round}"));
            let scope = test_scope(&format!("counter-scope-{}", round % 7));
            let bounds = if round % 5 == 4 { byte_limited } else { scoped };
            tracker.update_with_bounds(Some(scope.clone()), Some(&profile), 0.85, bounds);
            // 覆盖写同一批指纹不应改变计数。
            tracker.update_with_bounds(Some(scope), Some(&profile), 0.85, bounds);
            let count = tracker.entry_count();
            assert!(count <= scoped.max_entries_global, "round {round}: {count}");

            if round % 9 == 8 {
                let mut state = tracker.entries.lock();
                for entries in state.by_scope.values_mut() {
                    for entry in entries.values_mut().take(1) {
                        entry.expires_at = Utc::now() - chrono::Duration::seconds(1);
                    }
                }
                state.last_pruned_at = None;
            }
        }

        let mut state = tracker.entries.lock();
        state.prune_expired(Utc::now());
        assert_eq!(state.total_entries, total_cache_entries(&state.by_scope));
    }

    #[test]
    fn eviction_selects_the_same_entries_as_a_full_sort() {
        let base = Utc::now();
        let mut by_scope = ScopeEntries::new();
        let mut reference = Vec::new();
        for scope_idx in 0..9u8 {
            let scope = PromptCacheScope::new(
                format!("evict-{}", scope_idx % 4),
                (scope_idx % 3 == 0).then(|| format!("route-{scope_idx}")),
            );
            for entry_idx in 0..25u8 {
                let mut fingerprint = [0u8; 32];
                fingerprint[0] = scope_idx;
                fingerprint[1] = entry_idx;
                // 刻意制造大量相同的时间戳，覆盖排序键后几位的并列判定。
                let last_used_at = base + chrono::Duration::seconds(i64::from(entry_idx % 5));
                let expires_at = last_used_at + chrono::Duration::seconds(i64::from(entry_idx % 2));
                by_scope.entry(scope.clone()).or_default().insert(
                    fingerprint,
                    PromptCacheEntry {
                        expires_at,
                        ttl: DEFAULT_PROMPT_CACHE_TTL,
                        last_used_at,
                        cached_tokens: 1,
                    },
                );
                reference.push((
                    last_used_at,
                    expires_at,
                    scope.conversation_id.clone(),
                    scope.route_namespace.clone(),
                    fingerprint,
                ));
            }
        }
        reference.sort();
        for remove_count in [0, 1, 7, 64, 199, 225, 300] {
            let mut entries = by_scope.clone();
            let removed = remove_oldest_entries_locked(&mut entries, remove_count, |_| true);
            assert_eq!(removed, remove_count.min(reference.len()));
            let mut expected: std::collections::HashSet<_> = reference
                .iter()
                .skip(remove_count)
                .map(|(_, _, conversation, route, fingerprint)| {
                    (conversation.clone(), route.clone(), *fingerprint)
                })
                .collect();
            for (scope, scope_entries) in &entries {
                for fingerprint in scope_entries.keys() {
                    assert!(
                        expected.remove(&(
                            scope.conversation_id.clone(),
                            scope.route_namespace.clone(),
                            *fingerprint
                        )),
                        "remove_count={remove_count}: an entry outside the oldest set survived"
                    );
                }
            }
            assert!(
                expected.is_empty(),
                "remove_count={remove_count}: wrong entries evicted"
            );
            assert!(
                entries
                    .values()
                    .all(|scope_entries| !scope_entries.is_empty())
            );
        }
    }

    #[test]
    fn throttled_prune_runs_after_a_backwards_clock_jump() {
        let mut state = PromptCacheState::default();
        let now = Utc::now();
        state.last_pruned_at = Some(now + chrono::Duration::minutes(10));
        state.prune_expired_if_due(now);
        assert_eq!(
            state.last_pruned_at,
            Some(now),
            "a wall clock moved backwards must not suspend expiry sweeps"
        );
        state.prune_expired_if_due(now + chrono::Duration::milliseconds(10));
        assert_eq!(
            state.last_pruned_at,
            Some(now),
            "still throttled inside the window"
        );
    }

    #[test]
    fn throttled_prune_never_serves_expired_entries() {
        let tracker = PromptCacheTracker::default();
        let bounds = PromptCacheBounds::default();
        let profile = cacheable_profile(&tracker, "throttle");
        let scope = test_scope("throttle-session");

        tracker.update_with_bounds(Some(scope.clone()), Some(&profile), 0.85, bounds);
        let hit = tracker.compute_with_bounds(Some(scope.clone()), Some(&profile), 0.85, bounds);
        assert!(hit.cache_read_input_tokens > 0);

        {
            let mut state = tracker.entries.lock();
            // 刚刚 prune 过：节流窗口内不会再全表清理，读路径必须自己跳过过期条目。
            state.last_pruned_at = Some(Utc::now());
            for entries in state.by_scope.values_mut() {
                for entry in entries.values_mut() {
                    entry.expires_at = Utc::now() - chrono::Duration::seconds(1);
                }
            }
        }

        let expired = tracker.compute_with_bounds(Some(scope), Some(&profile), 0.85, bounds);
        assert_eq!(expired.cache_read_input_tokens, 0);
        assert!(expired.cache_creation_input_tokens > 0);
        assert!(
            tracker.entry_count() > 0,
            "expired entries stay in memory until the throttled prune runs"
        );
    }

    #[test]
    #[ignore = "manual benchmark: cargo test --release prompt_cache_hot_path_benchmark -- --ignored --nocapture"]
    fn prompt_cache_hot_path_benchmark() {
        let tracker = PromptCacheTracker::default();
        let bounds = PromptCacheBounds::default();
        let profiles: Vec<_> = (0..64)
            .map(|idx| cacheable_profile(&tracker, &format!("bench{idx}")))
            .collect();
        for idx in 0..bounds.max_entries_global {
            let scope = test_scope(&format!("bench-fill-{idx}"));
            tracker.update_with_bounds(Some(scope), Some(&profiles[idx % 64]), 0.85, bounds);
        }
        let started = std::time::Instant::now();
        for idx in 0..10_000 {
            let scope = test_scope(&format!("bench-hot-{}", idx % 500));
            let profile = &profiles[idx % 64];
            let _ = tracker.compute_with_bounds(Some(scope.clone()), Some(profile), 0.85, bounds);
            tracker.update_with_bounds(Some(scope), Some(profile), 0.85, bounds);
        }
        eprintln!(
            "prompt cache: 10k compute+update with {} entries took {:?}",
            tracker.entry_count(),
            started.elapsed()
        );
    }

    #[test]
    fn prompt_cache_enforces_per_scope_entry_limit() {
        let tracker = PromptCacheTracker::default();
        let bounds = PromptCacheBounds {
            max_entries_per_account: 2,
            max_entries_global: 100,
            entry_ttl: std::time::Duration::from_secs(3_600),
            estimated_bytes_limit: 0,
            write_ttl: None,
        };

        let scope = test_scope("bounded-session");
        for suffix in ["a", "b", "c"] {
            let mut req = request(format!("cacheable {suffix} ").repeat(900));
            req.messages[0].content = json!([
                {
                    "type": "text",
                    "text": format!("cacheable body {suffix} ").repeat(900),
                    "cache_control": {"type": "ephemeral"}
                }
            ]);
            let profile = tracker.build_profile(&req, 8_192).expect("profile");
            tracker.update_with_bounds(Some(scope.clone()), Some(&profile), 0.85, bounds);
        }

        assert!(
            tracker.entry_count() <= 2,
            "per-scope cache bound must cap retained fingerprints"
        );
    }

    #[test]
    fn prompt_cache_enforces_global_entry_limit_and_estimated_bytes_limit() {
        let tracker = PromptCacheTracker::default();
        let bounds = PromptCacheBounds {
            max_entries_per_account: 0,
            max_entries_global: 10,
            entry_ttl: std::time::Duration::from_secs(3_600),
            estimated_bytes_limit: 3 * ESTIMATED_ENTRY_BYTES,
            write_ttl: None,
        };

        for credential_id in 1..=6 {
            let mut req = request(format!("global cacheable {credential_id} ").repeat(900));
            req.messages[0].content = json!([
                {
                    "type": "text",
                    "text": format!("global cacheable body {credential_id} ").repeat(900),
                    "cache_control": {"type": "ephemeral"}
                }
            ]);
            let profile = tracker.build_profile(&req, 8_192).expect("profile");
            let scope = test_scope(&format!("global-session-{credential_id}"));
            tracker.update_with_bounds(Some(scope), Some(&profile), 0.85, bounds);
        }

        assert!(
            tracker.entry_count() <= 3,
            "estimated byte limit should reduce the effective global entry cap"
        );
    }

    #[test]
    fn target_read_ratio_is_a_bounded_effective_range_not_an_exact_percent() {
        let tracker = PromptCacheTracker::default();
        let mut req = request("cacheable bounded ratio block ".repeat(4000));
        req.messages[0].content = json!([
            {
                "type": "text",
                "text": "cacheable bounded ratio block ".repeat(4000),
                "cache_control": {"type": "ephemeral"}
            }
        ]);
        let profile = tracker.build_profile(&req, 120_000).unwrap();

        let ratio = effective_cache_read_ratio(&profile, 0.95);

        assert!(
            (0.92..=0.98).contains(&ratio),
            "ratio={} should stay within 95% +/- 3%",
            ratio
        );
        assert!(
            (ratio - 0.95).abs() > 0.0001,
            "ratio={} should not be pinned to exactly 95%",
            ratio
        );
    }
}

#[cfg(test)]
#[path = "g4_canonicalization_tests.rs"]
mod g4_canonicalization_tests;

#[cfg(test)]
#[path = "g4_implicit_profile_tests.rs"]
mod g4_implicit_profile_tests;
