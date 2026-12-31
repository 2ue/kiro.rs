use std::collections::{HashMap, HashSet};
use std::time::{Duration as StdDuration, Instant};

use crate::model::config::{SchedulingJitterConfig, SubscriptionModelLists};

use super::account_state::{CredentialEntry, ProxyResourceRuntime};
use super::capacity::{
    credential_is_dispatch_candidate, effective_max_concurrent_requests,
    entry_has_concurrency_capacity,
};
use super::cooldown::entry_cooldown_remaining;
use super::rpm::entry_rate_limit_remaining;

pub(super) fn min_dispatch_wait(
    entries: &[CredentialEntry],
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    model: Option<&str>,
    excluded_ids: &HashSet<u64>,
    now: Instant,
    global_rpm: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> Option<StdDuration> {
    entries
        .iter()
        .filter(|entry| {
            credential_is_dispatch_candidate(proxy_resources, entry, model, excluded_ids, tiers)
        })
        .filter_map(|entry| {
            match (
                entry_cooldown_remaining(entry, model, now),
                entry_rate_limit_remaining(entry, global_rpm, now, jitter),
            ) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            }
        })
        .min()
}

pub(super) fn concurrency_blocked_count(
    entries: &[CredentialEntry],
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    model: Option<&str>,
    excluded_ids: &HashSet<u64>,
    now: Instant,
    max_concurrent_requests: u32,
    global_rpm: u32,
    global_has_capacity: bool,
    request_weight_units: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> usize {
    entries
        .iter()
        .filter(|entry| {
            credential_is_dispatch_candidate(proxy_resources, entry, model, excluded_ids, tiers)
                && entry_cooldown_remaining(entry, model, now).is_none()
                && entry_rate_limit_remaining(entry, global_rpm, now, jitter).is_none()
                && (!global_has_capacity
                    || !entry_has_concurrency_capacity(
                        entry,
                        max_concurrent_requests,
                        request_weight_units,
                        jitter,
                    ))
        })
        .count()
}

pub(super) fn rate_limit_blocked_count(
    entries: &[CredentialEntry],
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    model: Option<&str>,
    excluded_ids: &HashSet<u64>,
    now: Instant,
    global_rpm: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> usize {
    entries
        .iter()
        .filter(|entry| {
            credential_is_dispatch_candidate(proxy_resources, entry, model, excluded_ids, tiers)
                && entry_cooldown_remaining(entry, model, now).is_none()
                && entry_rate_limit_remaining(entry, global_rpm, now, jitter).is_some()
        })
        .count()
}

pub(super) fn effective_concurrency_range_for_candidates(
    entries: &[CredentialEntry],
    proxy_resources: &HashMap<u64, ProxyResourceRuntime>,
    model: Option<&str>,
    excluded_ids: &HashSet<u64>,
    global_max_concurrent_requests: u32,
    tiers: &SubscriptionModelLists,
    jitter: Option<SchedulingJitterConfig>,
) -> Option<(u32, u32)> {
    entries
        .iter()
        .filter(|entry| {
            credential_is_dispatch_candidate(proxy_resources, entry, model, excluded_ids, tiers)
        })
        .map(|entry| {
            effective_max_concurrent_requests(entry, global_max_concurrent_requests, jitter)
        })
        .fold(None, |range, value| {
            Some(match range {
                Some((min, max)) => (min.min(value), max.max(value)),
                None => (value, value),
            })
        })
}

pub(super) fn format_effective_concurrency_range(range: Option<(u32, u32)>) -> String {
    match range {
        Some((min, max)) if min == max => min.to_string(),
        Some((min, max)) => format!("{min}..{max}"),
        None => "none".to_string(),
    }
}
