use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::kiro::model::credentials::KiroCredentials;
use crate::model::config::{SchedulingJitterConfig, SubscriptionModelLists};

use super::account_state::{CredentialEntry, ProxyResourceAvailability, ProxyResourceRuntime};
use super::cooldown::entry_cooldown_remaining;
use super::rpm::{CONCURRENCY_JITTER_SALT, entry_rate_limit_remaining, jittered_value};

// This helper is the shared hot-path predicate; keeping the independent scheduler inputs
// explicit makes each capacity dimension visible at call sites.
#[allow(clippy::too_many_arguments)]
pub(super) fn credential_is_dispatchable(
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    entry: &CredentialEntry,
    model: Option<&str>,
    now: Instant,
    max_concurrent_requests: u32,
    global_rpm: u32,
    request_weight_units: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> bool {
    credential_is_usable_for_model(entry, model, tiers)
        && credential_proxy_is_dispatchable(&entry.credentials, proxy_resources)
        && eligible_credential_has_capacity(
            entry,
            model,
            now,
            max_concurrent_requests,
            global_rpm,
            request_weight_units,
            jitter,
        )
}

pub(super) fn eligible_credential_has_capacity(
    entry: &CredentialEntry,
    model: Option<&str>,
    now: Instant,
    max_concurrent_requests: u32,
    global_rpm: u32,
    request_weight_units: u32,
    jitter: Option<SchedulingJitterConfig>,
) -> bool {
    entry_cooldown_remaining(entry, model, now).is_none()
        && entry_rate_limit_remaining(entry, global_rpm, now, jitter).is_none()
        && entry_has_concurrency_capacity(
            entry,
            max_concurrent_requests,
            request_weight_units,
            jitter,
        )
}

pub(super) fn credential_is_usable_for_model(
    entry: &CredentialEntry,
    model: Option<&str>,
    tiers: &SubscriptionModelLists,
) -> bool {
    !entry.disabled
        && !entry.removal_in_progress
        && !entry.account_quota_blocked()
        && entry
            .credentials
            .supports_model_with_tier_lists(&[model], tiers)
}

pub(super) fn credential_is_temporarily_available(
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    entry: &CredentialEntry,
    model: Option<&str>,
    now: Instant,
    global_rpm: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> bool {
    credential_is_usable_for_model(entry, model, tiers)
        && credential_proxy_is_dispatchable(&entry.credentials, proxy_resources)
        && entry_cooldown_remaining(entry, model, now).is_none()
        && entry_rate_limit_remaining(entry, global_rpm, now, jitter).is_none()
}

/// Whether the credential's own model catalog explicitly lists `model`. Only the account's list
/// counts: subscription-tier lists filter accounts but don't make them preferred, otherwise every
/// account of a listed tier would take the traffic ahead of unlisted ones. An empty catalog only
/// passes the usable check as "unknown".
pub(super) fn credential_catalog_lists_model(entry: &CredentialEntry, model: Option<&str>) -> bool {
    model.is_some_and(|model| !model.trim().is_empty())
        && entry.credentials.model_filter_mode
            == crate::model::model_support::ModelFilterMode::Allowlist
        && !entry.credentials.supported_models.is_empty()
        && entry.credentials.supports_model(&[model])
}

pub(super) fn credential_is_dispatch_candidate(
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    entry: &CredentialEntry,
    model: Option<&str>,
    excluded_ids: &HashSet<u64>,
    tiers: &SubscriptionModelLists,
) -> bool {
    !excluded_ids.contains(&entry.id)
        && credential_is_usable_for_model(entry, model, tiers)
        && credential_proxy_is_dispatchable(&entry.credentials, proxy_resources)
}

pub(super) fn credential_proxy_availability(
    credentials: &KiroCredentials,
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
) -> Option<ProxyResourceAvailability> {
    if credentials.proxy_url.is_some() {
        return None;
    }
    let resource_id = credentials.proxy_resource_id?;
    let Some(resource) = proxy_resources.get(&resource_id) else {
        return Some(ProxyResourceAvailability::Missing(resource_id));
    };
    if !resource.enabled {
        return Some(ProxyResourceAvailability::Disabled(resource.clone()));
    }
    Some(ProxyResourceAvailability::Available(resource.clone()))
}

pub(super) fn credential_proxy_is_dispatchable(
    credentials: &KiroCredentials,
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
) -> bool {
    match credential_proxy_availability(credentials, proxy_resources) {
        Some(ProxyResourceAvailability::Missing(_))
        | Some(ProxyResourceAvailability::Disabled(_)) => false,
        Some(ProxyResourceAvailability::Available(_)) | None => true,
    }
}

pub(super) fn proxy_unavailable_error(
    credential_id: Option<u64>,
    availability: ProxyResourceAvailability,
) -> anyhow::Error {
    match availability {
        ProxyResourceAvailability::Missing(resource_id) => anyhow::anyhow!(
            "凭据 #{} 绑定的代理资源 #{} 不存在，已阻止回退到全局代理/直连",
            credential_id.unwrap_or_default(),
            resource_id
        ),
        ProxyResourceAvailability::Disabled(resource) => anyhow::anyhow!(
            "凭据 #{} 绑定的代理资源「{}」已禁用，已阻止回退到全局代理/直连",
            credential_id.unwrap_or_default(),
            resource.name
        ),
        ProxyResourceAvailability::Available(_) => {
            anyhow::anyhow!("代理资源可用状态异常")
        }
    }
}

pub(super) fn effective_max_concurrent_requests(
    entry: &CredentialEntry,
    global_max_concurrent_requests: u32,
    jitter: Option<SchedulingJitterConfig>,
) -> u32 {
    let base = entry
        .credentials
        .max_concurrent_requests
        .unwrap_or(global_max_concurrent_requests);
    jittered_value(base, entry.id, CONCURRENCY_JITTER_SALT, jitter)
}

/// How long a Redis "this credential is full" answer keeps the credential out of local
/// selection when the local view disagrees. Short: it only has to outlast the gap until the
/// pending releases reach Redis or the next state sync, and any local release of the credential
/// clears it early.
pub(super) const REDIS_FULL_HINT_TTL: std::time::Duration = std::time::Duration::from_millis(500);

pub(super) fn entry_redis_full_hint_active(entry: &CredentialEntry, now: Instant) -> bool {
    entry.redis_full_until.is_some_and(|until| until > now)
}

pub(super) fn entry_has_concurrency_capacity(
    entry: &CredentialEntry,
    global_max_concurrent_requests: u32,
    request_weight_units: u32,
    jitter: Option<SchedulingJitterConfig>,
) -> bool {
    if entry_redis_full_hint_active(entry, Instant::now()) {
        return false;
    }
    let max_concurrent_requests =
        effective_max_concurrent_requests(entry, global_max_concurrent_requests, jitter);
    let request_weight_units =
        effective_weight_for_limit(request_weight_units, max_concurrent_requests);
    max_concurrent_requests == 0
        || entry
            .in_flight_requests
            .saturating_add(request_weight_units)
            <= max_concurrent_requests
}

pub(super) fn global_has_concurrency_capacity(
    global_in_flight: u32,
    global_max: u32,
    request_weight_units: u32,
) -> bool {
    let request_weight_units = effective_weight_for_limit(request_weight_units, global_max);
    global_max == 0 || global_in_flight.saturating_add(request_weight_units) <= global_max
}

pub(super) fn normalize_capacity_weight_units(value: u32) -> u32 {
    value.clamp(1, 64)
}

pub(super) fn effective_weight_for_limit(request_weight_units: u32, limit: u32) -> u32 {
    let weight = normalize_capacity_weight_units(request_weight_units);
    if limit > 0 { weight.min(limit) } else { weight }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiro::model::credentials::KiroCredentials;
    use crate::model::config::SchedulingJitterConfig;

    fn test_entry(id: u64) -> CredentialEntry {
        CredentialEntry {
            id,
            credentials: KiroCredentials::default(),
            failure_count: 0,
            refresh_failure_count: 0,
            runtime_revision: 0,
            runtime_generation: 0,
            runtime_persistence_degraded: false,
            runtime_persistence_quarantined: false,
            removal_in_progress: false,
            disabled: false,
            disabled_reason: None,
            account_quota_blocked: false,
            account_quota_block_reason: None,
            success_count: 0,
            total_selection_count: 0,
            last_used_at: None,
            cooldown_until: None,
            cooldown_reason: None,
            model_cooldowns: HashMap::new(),
            rate_limit_available_at: None,
            in_flight_requests: 0,
            in_flight_leases: Vec::new(),
            warmup_remaining: 0,
            health: Default::default(),
            model_health: HashMap::new(),
            selection_events: Default::default(),
            last_auto_heal_at: None,
            auto_heal_consecutive_rounds: 0,
            upstream_fault_streak: 0,
            upstream_fault_seq: 0,
            redis_full_until: None,
            last_upstream_fault_concentrated: false,
            degrade_scores: HashMap::new(),
        }
    }

    fn jitter(factor: f64) -> Option<SchedulingJitterConfig> {
        Some(SchedulingJitterConfig {
            enabled: true,
            factor,
        })
    }

    #[test]
    fn effective_max_concurrent_requests_without_band_is_unchanged() {
        let entry = test_entry(11);
        assert_eq!(effective_max_concurrent_requests(&entry, 5, None), 5);
        assert_eq!(effective_max_concurrent_requests(&entry, 0, None), 0);
        let mut with_override = test_entry(11);
        with_override.credentials.max_concurrent_requests = Some(9);
        assert_eq!(
            effective_max_concurrent_requests(&with_override, 5, None),
            9
        );
    }

    #[test]
    fn effective_max_concurrent_requests_band_is_deterministic_per_credential() {
        let entry = test_entry(11);
        let expected = jittered_value(5, 11, CONCURRENCY_JITTER_SALT, jitter(0.1));
        assert_ne!(expected, 0);
        assert_eq!(
            effective_max_concurrent_requests(&entry, 5, jitter(0.1)),
            expected
        );
        // 同一凭据重复读取得到同一值（调度口径与 Redis lease 口径一致的前提）。
        assert_eq!(
            effective_max_concurrent_requests(&entry, 5, jitter(0.1)),
            effective_max_concurrent_requests(&entry, 5, jitter(0.1))
        );
        // 0（不限制）语义保持。
        assert_eq!(effective_max_concurrent_requests(&entry, 0, jitter(0.1)), 0);
    }
}
