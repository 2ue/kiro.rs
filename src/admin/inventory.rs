//! Account inventory: accounts kept outside the scheduler.
//!
//! The inventory has its own table and its own renewal worker. It reuses the credential parsing
//! and normalisation of the pool import, and the token refresh and quota query helpers, but it
//! never touches the scheduler state. Pushing an account calls the regular pool import; after a
//! successful push the inventory row keeps no secrets, only the id of the pool account, so a
//! refresh token is never held (and refreshed) in two places.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::error::AdminServiceError;
use super::inventory_push_queue::{ProxyLane, run_proxy_queues};
use super::service::{
    AdminService, balance_response_from_usage_public, credential_health_status_public,
    subscription_filter_key_public, subscription_key_public,
};
use super::types::{
    AddCredentialRequest, BalanceResponse, BatchCredentialImportDefaults, CredentialAccountInfo,
    CredentialStatusItem, TestCredentialRequest,
};
use crate::kiro::model::credentials::KiroCredentials;
use crate::kiro::token_manager::{AuxiliaryConcurrencySaturated, RefreshFailureStage};
use crate::kiro::token_manager::{
    KeepThenDeleteError, MultiTokenManager, RefreshFailure, RefreshFailureKind, is_token_expired,
};
use crate::storage::credential_inventory::{
    GroupFilter, HeldMoveKeys, InventoryListFilter, InventoryRow, InventorySort, InventoryStore,
    InventoryTitleSummary, LockedRefresh, MAX_GROUP_NAME_CHARS, MovedInventoryRow, NewInventoryRow,
    OriginFilter, RenewOutcome, STATUS_INVALID, STATUS_PUSHED, STATUS_PUSHING, STATUS_STORED,
    UNGROUPED_FILTER,
};

const MAX_IMPORT: usize = 500;
const MAX_PAGE_SIZE: usize = 1000;
/// Most ids "select all filtered" returns; batch actions run on them a chunk at a time.
const MAX_SELECT_ALL: usize = 5000;
/// A `pushing` row older than this was left by a crash and is reconciled at startup.
const STALE_PUSH_SECS: i64 = 300;
const PUSH_PROXY_CONCURRENCY: usize = 8;
static PUSH_PROXY_LANES: LazyLock<
    parking_lot::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
> = LazyLock::new(Default::default);

fn push_proxy_lane(key: &str) -> ProxyLane {
    let mut lanes = PUSH_PROXY_LANES.lock();
    lanes.retain(|_, lane| lane.strong_count() > 0);
    if let Some(lane) = lanes.get(key).and_then(Weak::upgrade) {
        return lane;
    }
    let lane = Arc::default();
    lanes.insert(key.to_owned(), Arc::downgrade(&lane));
    lane
}

fn push_proxy_key(proxy: Option<&crate::http_client::ProxyConfig>) -> String {
    let Some(proxy) = proxy else {
        return "direct".to_string();
    };
    // Resource and inline definitions of the same endpoint must share one lane.
    let identity = url::Url::parse(&proxy.url)
        .map(|mut value| {
            let _ = value.set_username("");
            let _ = value.set_password(None);
            value.to_string()
        })
        .unwrap_or_else(|_| proxy.url.trim().to_string());
    sha256_hex(&identity)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Secret hashes as the pool computes them, so duplicates are detected across both tables.
fn secret_hashes(credential: &KiroCredentials) -> (String, Option<String>, Option<String>) {
    let is_api_key = credential.is_api_key_credential();
    let auth_kind = if is_api_key {
        "api_key".to_string()
    } else {
        credential
            .auth_method
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("oauth")
            .to_ascii_lowercase()
    };
    let api_key_hash = is_api_key
        .then_some(credential.kiro_api_key.as_deref())
        .flatten()
        .filter(|value| !value.is_empty())
        .map(sha256_hex);
    let refresh_token_hash = (!is_api_key)
        .then_some(credential.refresh_token.as_deref())
        .flatten()
        .filter(|value| !value.is_empty())
        .map(sha256_hex);
    (auth_kind, api_key_hash, refresh_token_hash)
}

fn is_invalid_grant(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<RefreshFailure>()
        .is_some_and(|failure| failure.kind == RefreshFailureKind::InvalidGrant)
}

/// The refresh never left this process: the token refresh limiter or the auxiliary concurrency
/// shared with the pool turned it away. Nothing is wrong with the account.
fn refresh_deferred_locally(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<AuxiliaryConcurrencySaturated>()
        .is_some()
        || error
            .downcast_ref::<RefreshFailure>()
            .is_some_and(|failure| {
                failure.stage == RefreshFailureStage::Coordination && !failure.send_committed
            })
}

/// Shown when a manual refresh was turned away by the shared limiter.
const REFRESH_DEFERRED_MESSAGE: &str = "Token 刷新限流中（与账号池共用），请稍后再试";

fn credential_from_row(row: &InventoryRow) -> Result<KiroCredentials, AdminServiceError> {
    let data = row.data.clone().ok_or_else(|| {
        AdminServiceError::Conflict(format!("库存账号 #{} 没有可用的凭据数据", row.id))
    })?;
    serde_json::from_value(data).map_err(|e| {
        AdminServiceError::InternalError(format!("库存账号 #{} 数据损坏: {e}", row.id))
    })
}

fn credential_json(credential: &KiroCredentials) -> Result<serde_json::Value, AdminServiceError> {
    let mut value = serde_json::to_value(credential)
        .map_err(|e| AdminServiceError::InternalError(format!("序列化凭据失败: {e}")))?;
    if let Some(object) = value.as_object_mut() {
        object.remove("id");
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// API types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryProgress {
    pub total: usize,
    pub completed: usize,
    pub success: usize,
    pub skipped: usize,
    pub failed: usize,
    pub current_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_count: Option<usize>,
    pub phase: &'static str,
}

fn import_progress(
    items: &[InventoryImportItem],
    total: usize,
    current_index: Option<usize>,
) -> InventoryProgress {
    let success = items.iter().filter(|item| item.ok).count();
    let skipped = items.iter().filter(|item| item.skipped).count();
    InventoryProgress {
        total,
        completed: items.len(),
        success,
        skipped,
        failed: items.len() - success - skipped,
        current_index,
        active_count: None,
        phase: "importing",
    }
}

fn push_progress(
    items: &[InventoryActionItem],
    total: usize,
    current_index: Option<usize>,
) -> InventoryProgress {
    let success = items.iter().filter(|item| item.ok).count();
    let skipped = items.iter().filter(|item| item.deferred).count();
    InventoryProgress {
        total,
        completed: items.len(),
        success,
        skipped,
        failed: items.len() - success - skipped,
        current_index,
        active_count: None,
        phase: "pushing",
    }
}

fn move_progress(
    items: &[MoveToInventoryItem],
    total: usize,
    current_index: Option<usize>,
    phase: &'static str,
) -> InventoryProgress {
    let success = items.iter().filter(|item| item.ok).count();
    let skipped = items.iter().filter(|item| item.skipped).count();
    InventoryProgress {
        total,
        completed: items.len(),
        success,
        skipped,
        failed: items.len() - success - skipped,
        current_index,
        active_count: None,
        phase,
    }
}

/// Region and proxy for an inventory import. Scheduling parameters are chosen at push time.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryImportDefaults {
    #[serde(default)]
    pub auth_region: Option<String>,
    #[serde(default)]
    pub api_region: Option<String>,
    #[serde(default)]
    pub proxy_resource_id: Option<u64>,
    /// Several proxy resources are assigned round-robin in import order.
    #[serde(default)]
    pub proxy_resource_ids: Vec<u64>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    #[serde(default)]
    pub proxy_password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryImportRequest {
    pub credentials: Vec<AddCredentialRequest>,
    #[serde(default)]
    pub defaults: InventoryImportDefaults,
    /// Refresh once and query quota and subscription right after import. On by default.
    #[serde(default = "default_true")]
    pub check: bool,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryImportItem {
    pub index: usize,
    pub ok: bool,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryImportResponse {
    pub total: usize,
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    pub items: Vec<InventoryImportItem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryListQuery {
    #[serde(default)]
    pub page: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    /// Group name; `__none__` lists the accounts without a group.
    #[serde(default)]
    pub group: Option<String>,
    /// `__pool__` (moved from the pool), `__imported__`, or a disabled reason of moved rows.
    #[serde(default)]
    pub origin: Option<String>,
    /// Subscription tier as the account page filters it (`free`, `pro`, `pro_plus`, ...,
    /// `unknown`).
    #[serde(default)]
    pub subscription: Option<String>,
    /// `remaining`, `exhausted` or `unchecked`.
    #[serde(default)]
    pub quota: Option<String>,
    /// `with`, `without`, or a proxy resource id.
    #[serde(default)]
    pub proxy: Option<String>,
    /// Auth kind (`social`, `idc`, `api_key`, `external_idp`, ...).
    #[serde(default)]
    pub auth: Option<String>,
    /// `remaining`, `checked`, `created` or `expires`; newest first otherwise.
    #[serde(default)]
    pub sort: Option<String>,
    /// `asc` or `desc` (default).
    #[serde(default)]
    pub order: Option<String>,
}

/// `GET /inventory/ids`: every account the list filter selects (in list order), for
/// select-all. Only rows that still hold an account.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryIdsQuery {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    /// Subscription tier as the account page filters it (`free`, `pro`, `pro_plus`, ...,
    /// `unknown`).
    #[serde(default)]
    pub subscription: Option<String>,
    /// `remaining`, `exhausted` or `unchecked`.
    #[serde(default)]
    pub quota: Option<String>,
    /// `with`, `without`, or a proxy resource id.
    #[serde(default)]
    pub proxy: Option<String>,
    /// Auth kind (`social`, `idc`, `api_key`, `external_idp`, ...).
    #[serde(default)]
    pub auth: Option<String>,
    /// `remaining`, `checked`, `created` or `expires`; newest first otherwise.
    #[serde(default)]
    pub sort: Option<String>,
    /// `asc` or `desc` (default).
    #[serde(default)]
    pub order: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryIdsResponse {
    pub ids: Vec<u64>,
    pub total: u64,
    /// More rows match than were returned.
    pub truncated: bool,
}

/// The list filter fields shared by the list, the export and select-all.
#[derive(Debug, Clone, Copy, Default)]
struct FilterParams<'a> {
    status: Option<&'a str>,
    q: Option<&'a str>,
    group: Option<&'a str>,
    origin: Option<&'a str>,
    subscription: Option<&'a str>,
    quota: Option<&'a str>,
    proxy: Option<&'a str>,
    auth: Option<&'a str>,
    sort: Option<&'a str>,
    order: Option<&'a str>,
}

macro_rules! filter_params {
    ($query:expr) => {
        FilterParams {
            status: $query.status.as_deref(),
            q: $query.q.as_deref(),
            group: $query.group.as_deref(),
            origin: $query.origin.as_deref(),
            subscription: $query.subscription.as_deref(),
            quota: $query.quota.as_deref(),
            proxy: $query.proxy.as_deref(),
            auth: $query.auth.as_deref(),
            ..FilterParams::default()
        }
    };
}

/// Quota totals of the listed accounts that still hold one (stored or invalid), from each
/// account's last check.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventorySummary {
    pub accounts: u64,
    pub unchecked: u64,
    pub exhausted: u64,
    pub remaining: f64,
    pub usage_limit: f64,
    pub by_subscription: Vec<InventorySubscriptionSummary>,
    /// Auth kinds present in the inventory, for the filter options.
    pub auth_kinds: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InventorySubscriptionSummary {
    /// The account page's subscription tier: `free`, `pro`, `pro_plus`, ..., `unknown`.
    pub key: String,
    pub accounts: u64,
    pub remaining: f64,
}

/// State of the pool account an inventory row was pushed to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryPoolLink {
    pub credential_id: u64,
    /// `false` once the pool account was deleted.
    pub exists: bool,
    pub disabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_title: Option<String>,
}

/// An inventory account as shown in the console. Secrets are never included.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryItem {
    pub id: u64,
    pub status: String,
    pub auth_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub has_proxy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_resource_name: Option<String>,
    /// Whether the bound proxy can still be used: the resource exists and is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_usable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_info: Option<BalanceResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh_error: Option<String>,
    pub refresh_failure_count: i32,
    /// After a failed renewal, the next one waits until then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_renew_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<InventoryPoolLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginSnapshot>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// The pool account's state when it was moved into the inventory. Kept on the row so the console
/// still shows what the account was, and so a push can bring its scheduling settings back.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct OriginSnapshot {
    pub credential_id: u64,
    pub email: Option<String>,
    pub auth_method: Option<String>,
    /// Disabled reason code (`QuotaExceeded`, `Manual`, ...).
    pub disabled_reason: Option<String>,
    /// The account page's health: `account_error`, `quota_exhausted`, `unknown` or `normal`.
    pub health_status: Option<String>,
    pub subscription_title: Option<String>,
    pub current_usage: Option<f64>,
    pub usage_limit: Option<f64>,
    pub priority: u32,
    pub fast: u32,
    /// The account's own RPM / concurrency settings (`None` when it used the defaults).
    pub rpm: Option<u32>,
    pub max_concurrent_requests: Option<u32>,
    pub supported_models: Vec<String>,
    pub model_filter_mode: crate::model::model_support::ModelFilterMode,
    pub tags: Vec<String>,
    pub endpoint: Option<String>,
    pub had_proxy: bool,
    pub proxy_resource_id: Option<u64>,
    pub proxy_resource_name: Option<String>,
    pub failure_count: u32,
    pub refresh_failure_count: u32,
    pub success_count: u64,
    pub last_error_kind: Option<String>,
    pub last_error_reason: Option<String>,
    pub last_used_at: Option<String>,
    /// When the account was added to the pool.
    pub created_at: Option<String>,
    pub moved_at: Option<DateTime<Utc>>,
}

/// Longest last error kept in the snapshot, in characters.
const ORIGIN_ERROR_MAX_CHARS: usize = 300;

impl OriginSnapshot {
    fn from_pool_item(item: &CredentialStatusItem, moved_at: DateTime<Utc>) -> Self {
        let info = item.account_info.as_ref();
        Self {
            credential_id: item.id,
            email: item.email.clone(),
            auth_method: item.auth_method.clone(),
            disabled_reason: item
                .disabled_reason
                .clone()
                .filter(|reason| !reason.is_empty()),
            health_status: Some(credential_health_status_public(item).to_string()),
            subscription_title: item
                .subscription_title
                .clone()
                .or_else(|| info.and_then(|info| info.subscription_title.clone())),
            current_usage: info.map(|info| info.current_usage),
            usage_limit: info.map(|info| info.usage_limit),
            priority: item.priority,
            fast: item.fast,
            rpm: item.rpm_override,
            max_concurrent_requests: item.max_concurrent_requests_override,
            supported_models: item.supported_models.clone(),
            model_filter_mode: item.model_filter_mode,
            tags: item.tags.clone(),
            endpoint: Some(item.endpoint.clone()).filter(|endpoint| !endpoint.is_empty()),
            had_proxy: item.has_proxy,
            proxy_resource_id: item.proxy_resource_id,
            proxy_resource_name: item.proxy_resource_name.clone(),
            failure_count: item.failure_count,
            refresh_failure_count: item.refresh_failure_count,
            success_count: item.success_count,
            last_error_kind: item.last_error_kind.clone(),
            last_error_reason: item
                .last_error_reason
                .as_deref()
                .map(|reason| reason.chars().take(ORIGIN_ERROR_MAX_CHARS).collect()),
            last_used_at: item.last_used_at.clone(),
            created_at: item.created_at.clone(),
            moved_at: Some(moved_at),
        }
    }

    /// The snapshot of a row, or what the row's columns still tell for rows without one.
    fn of_row(row: &InventoryRow) -> Option<Self> {
        let credential_id = row.origin_credential_id?;
        let mut snapshot = row
            .origin_snapshot
            .clone()
            .and_then(|value| serde_json::from_value::<Self>(value).ok())
            .unwrap_or_default();
        snapshot.credential_id = credential_id;
        if snapshot.disabled_reason.is_none() {
            snapshot.disabled_reason = row.origin_reason.clone();
        }
        Some(snapshot)
    }

    /// Puts the account's scheduling settings and tags back on a push request exactly as they
    /// were in the pool, over the push defaults: priority 0 stays 0 and an RPM or concurrency
    /// that followed the global setting keeps following it. Rows without a recorded snapshot
    /// keep the push defaults.
    fn restore_settings(&self, request: &mut AddCredentialRequest) {
        if self.moved_at.is_none() {
            return;
        }
        request.priority = self.priority;
        request.fast = self.fast;
        request.rpm = self.rpm;
        request.max_concurrent_requests = self.max_concurrent_requests;
        request.supported_models = self.supported_models.clone();
        request.model_filter_mode = self.model_filter_mode;
        request.tags = self.tags.clone();
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryCountsResponse {
    pub total: u64,
    pub stored: u64,
    pub invalid: u64,
    pub pushing: u64,
    pub pushed: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryListResponse {
    pub page: usize,
    pub limit: usize,
    pub total: u64,
    pub total_pages: usize,
    pub counts: InventoryCountsResponse,
    pub items: Vec<InventoryItem>,
    pub renewal: InventoryRenewalSettings,
    pub summary: InventorySummary,
}

/// How stored accounts are renewed: the pool's background refresh switch and scan interval,
/// plus the inventory's own interval and per-pass cap. Refreshes share the pool's limiter.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryRenewalSettings {
    pub enabled: bool,
    pub scan_interval_secs: u64,
    pub min_interval_secs: u64,
    pub max_per_pass: u32,
    pub token_refresh_max_rpm: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryIdsRequest {
    pub ids: Vec<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryUpdateRequest {
    #[serde(default)]
    pub auth_region: Option<String>,
    #[serde(default)]
    pub api_region: Option<String>,
    /// Missing keeps the binding, `null` unbinds the proxy resource.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub proxy_resource_id: Option<Option<u64>>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    #[serde(default)]
    pub proxy_password: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// Missing keeps the group, `null` or an empty name clears it.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub group: Option<Option<String>>,
}

/// Push to the pool: the same parameters as the pool import, without the credential JSON.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryPushRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub defaults: BatchCredentialImportDefaults,
    #[serde(default)]
    pub auto_discover_supported_models: bool,
    /// Accounts moved in from the pool get their own priority, RPM, concurrency and model list
    /// back; the push defaults only fill what they did not have.
    #[serde(default = "default_true")]
    pub restore_origin_settings: bool,
    #[serde(default)]
    pub parallel_by_proxy: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryActionItem {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Not done for now, and not a failure: the refresh limit shared with the pool is busy, or
    /// the renewal is refreshing this account. Try again shortly.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryActionResponse {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub deferred: usize,
    pub items: Vec<InventoryActionItem>,
}

/// Proxy for a batch of inventory accounts: `none` removes it, `single` binds one resource,
/// `round_robin` binds the resources in turn, `direct_url` sets a proxy URL.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryProxyRequest {
    pub ids: Vec<u64>,
    pub mode: String,
    #[serde(default)]
    pub proxy_resource_id: Option<u64>,
    #[serde(default)]
    pub proxy_resource_ids: Vec<u64>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    #[serde(default)]
    pub proxy_password: Option<String>,
}

/// One model test of an inventory account.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryTestResponse {
    pub id: u64,
    /// `success`; `invalid` (refresh token rejected, the account is now invalid); `failed`;
    /// `deferred` (refresh limit busy or the renewal holds the account; try again shortly).
    pub outcome: &'static str,
    /// Where it stopped when it did not succeed: `refresh` or `model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<&'static str>,
    pub model: String,
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    /// The token was refreshed (and stored) for this test.
    pub refreshed: bool,
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A group with its status counts; `name` is `None` for the accounts without a group.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryGroupItem {
    pub name: Option<String>,
    pub total: u64,
    pub stored: u64,
    pub invalid: u64,
    pub pushing: u64,
    pub pushed: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryGroupsResponse {
    pub groups: Vec<InventoryGroupItem>,
}

/// Sets the group of the given rows; a missing or empty group clears it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventorySetGroupRequest {
    pub ids: Vec<u64>,
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryRenameGroupRequest {
    pub name: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryDeleteGroupRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryGroupChangeResponse {
    pub updated: u64,
}

/// `GET /inventory/export`: selected rows (`ids`, comma-separated) or the list filter.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryExportQuery {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub ids: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    /// Subscription tier as the account page filters it (`free`, `pro`, `pro_plus`, ...,
    /// `unknown`).
    #[serde(default)]
    pub subscription: Option<String>,
    /// `remaining`, `exhausted` or `unchecked`.
    #[serde(default)]
    pub quota: Option<String>,
    /// `with`, `without`, or a proxy resource id.
    #[serde(default)]
    pub proxy: Option<String>,
    /// Auth kind (`social`, `idc`, `api_key`, `external_idp`, ...).
    #[serde(default)]
    pub auth: Option<String>,
}

/// Moves pool accounts into the inventory (also the body of the preview).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveToInventoryRequest {
    /// Explicit ids include enabled accounts; empty ids retain the all-disabled action.
    #[serde(default)]
    pub ids: Vec<u64>,
    /// Disabled reason codes to move (`__none__` for accounts without one); every reason when
    /// missing.
    #[serde(default)]
    pub reasons: Option<Vec<String>>,
    /// Also leave out the accounts the account page lists as 账号异常 (this also catches an
    /// authentication failure on an account disabled for another reason).
    #[serde(default = "default_true")]
    pub exclude_abnormal: bool,
    /// Keep the account's proxy; by default it is removed and chosen again when pushed.
    #[serde(default)]
    pub keep_proxy: bool,
    #[serde(default)]
    pub group: Option<String>,
    /// Refresh and query quota right after the move, instead of keeping the pool's snapshot.
    #[serde(default)]
    pub check: bool,
}

/// Disabled accounts with one disabled reason.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePreviewReason {
    /// Disabled reason code; `None` when none was recorded.
    pub reason: Option<String>,
    pub count: usize,
    /// How many of them are account errors.
    pub abnormal: usize,
    /// How many are moved with the current options.
    pub moving: usize,
    /// Selected, but skipped: the inventory or an account earlier in the move already holds
    /// the same account. They stay in the pool.
    pub duplicates: usize,
    /// Selected by default: quota exhaustion, manual disabling and no reason. The others
    /// (rejected tokens, suspensions, failure streaks) are left to the operator.
    pub suggested: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveToInventoryPreview {
    /// All accounts in scope, including enabled accounts explicitly selected.
    pub total: usize,
    pub disabled: usize,
    pub moving: usize,
    /// Selected but skipped as the same account as one the inventory holds or moves first.
    pub duplicates: usize,
    /// Left out: a reason not selected, or an account error.
    pub excluded: usize,
    /// Enabled accounts in scope.
    pub not_disabled: usize,
    pub reasons: Vec<MovePreviewReason>,
    /// Existing group names, for the group picker.
    pub groups: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveToInventoryItem {
    pub credential_id: u64,
    pub ok: bool,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveToInventoryResponse {
    /// Accounts attempted (the excluded ones are not).
    pub total: usize,
    pub moved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub excluded: usize,
    pub items: Vec<MoveToInventoryItem>,
}

impl InventoryActionResponse {
    fn from_items(items: Vec<InventoryActionItem>) -> Self {
        let succeeded = items.iter().filter(|item| item.ok).count();
        let deferred = items.iter().filter(|item| item.deferred).count();
        Self {
            total: items.len(),
            succeeded,
            failed: items.len() - succeeded - deferred,
            deferred,
            items,
        }
    }
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

impl AdminService {
    fn inventory_store(&self) -> InventoryStore {
        InventoryStore::new(self.inventory_pool())
    }

    fn inventory_item(&self, row: InventoryRow, pool: &PoolLookup) -> InventoryItem {
        let credential = row
            .data
            .clone()
            .and_then(|data| serde_json::from_value::<KiroCredentials>(data).ok());
        let manager = self.inventory_token_manager();
        let proxy_resource_id = credential.as_ref().and_then(|c| c.proxy_resource_id);
        let proxy_url = credential
            .as_ref()
            .and_then(|c| c.proxy_url.clone())
            .filter(|url| !url.trim().is_empty())
            .map(|url| mask_proxy_url(&url));
        let account_info = row
            .account_info
            .clone()
            .and_then(|value| serde_json::from_value::<BalanceResponse>(value).ok());
        InventoryItem {
            id: row.id,
            status: row.status.clone(),
            auth_method: row.auth_kind.clone(),
            email: row.email.clone(),
            provider: credential.as_ref().and_then(|c| c.provider.clone()),
            auth_region: credential
                .as_ref()
                .and_then(|c| c.auth_region.clone().or(c.region.clone())),
            api_region: credential.as_ref().and_then(|c| c.api_region.clone()),
            machine_id: credential.as_ref().and_then(|c| c.machine_id.clone()),
            has_proxy: proxy_resource_id.is_some() || proxy_url.is_some(),
            proxy_resource_id,
            proxy_resource_name: proxy_resource_id
                .and_then(|id| pool.proxy_names.get(&id).cloned()),
            proxy_usable: proxy_resource_id.map(|id| manager.proxy_resource_enabled(id)),
            proxy_url,
            expires_at: credential.as_ref().and_then(|c| c.expires_at.clone()),
            account_info,
            last_check_at: row.last_check_at,
            last_check_error: row.last_check_error.clone(),
            last_refresh_at: row.last_refresh_at,
            last_refresh_error: row.last_refresh_error.clone(),
            refresh_failure_count: row.refresh_failure_count,
            next_renew_at: row.next_renew_at,
            source: row.source.clone(),
            note: row.note.clone(),
            pool: row.pushed_credential_id.map(|id| pool.link(id)),
            pushed_at: row.pushed_at,
            group: row.group_name.clone(),
            origin: OriginSnapshot::of_row(&row),
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }

    fn pool_lookup(&self) -> PoolLookup {
        let snapshot = self.inventory_token_manager().base_snapshot();
        let mut accounts = std::collections::HashMap::new();
        let mut hashes = HashSet::new();
        let mut proxy_names = std::collections::HashMap::new();
        for entry in snapshot.entries {
            if let Some(hash) = entry.refresh_token_hash.clone() {
                hashes.insert(hash);
            }
            if let Some(hash) = entry.api_key_hash.clone() {
                hashes.insert(hash);
            }
            if let (Some(id), Some(name)) =
                (entry.proxy_resource_id, entry.proxy_resource_name.clone())
            {
                proxy_names.insert(id, name);
            }
            accounts.insert(
                entry.id,
                (
                    entry.disabled,
                    entry.disabled_reason.clone(),
                    entry.subscription_title.clone(),
                ),
            );
        }
        if let Ok(resources) = super::service::block_on_admin_store_public(
            self.inventory_postgres().load_proxy_resources(),
        ) {
            for resource in resources {
                proxy_names.entry(resource.id).or_insert(resource.name);
            }
        }
        PoolLookup {
            accounts,
            hashes,
            proxy_names,
        }
    }

    pub fn list_inventory(
        &self,
        query: InventoryListQuery,
    ) -> Result<InventoryListResponse, AdminServiceError> {
        let limit = query.limit.unwrap_or(20).clamp(1, MAX_PAGE_SIZE);
        let page = query.page.unwrap_or(1).max(1);
        let store = self.inventory_store();
        let mut filter = self.inventory_filter(FilterParams {
            sort: query.sort.as_deref(),
            order: query.order.as_deref(),
            ..filter_params!(query)
        })?;
        filter.limit = limit as i64;
        filter.offset = ((page - 1) * limit) as i64;
        let read =
            |e: anyhow::Error| AdminServiceError::InternalError(format!("读取库存失败: {e}"));
        let (rows, total) =
            super::service::block_on_admin_store_public(store.list(&filter)).map_err(read)?;
        // The status tabs count within the other filters.
        let counts = super::service::block_on_admin_store_public(store.filtered_counts(&filter))
            .map_err(read)?;
        let titles = super::service::block_on_admin_store_public(store.filtered_summary(&filter))
            .map_err(read)?;
        let auth_kinds =
            super::service::block_on_admin_store_public(store.auth_kinds()).map_err(read)?;
        let pool = self.pool_lookup();
        Ok(InventoryListResponse {
            page,
            limit,
            total,
            total_pages: (total as usize).div_ceil(limit).max(1),
            counts: InventoryCountsResponse {
                total: counts.total,
                stored: counts.stored,
                invalid: counts.invalid,
                pushing: counts.pushing,
                pushed: counts.pushed,
            },
            items: rows
                .into_iter()
                .map(|row| self.inventory_item(row, &pool))
                .collect(),
            renewal: self.inventory_renewal_settings(),
            summary: summarize(&titles, auth_kinds),
        })
    }

    /// Ids of every account the filter selects, for select-all.
    pub fn inventory_ids(
        &self,
        query: InventoryIdsQuery,
    ) -> Result<InventoryIdsResponse, AdminServiceError> {
        let filter = self.inventory_filter(FilterParams {
            sort: query.sort.as_deref(),
            order: query.order.as_deref(),
            ..filter_params!(query)
        })?;
        let (ids, total) = super::service::block_on_admin_store_public(
            self.inventory_store().filtered_ids(&filter, MAX_SELECT_ALL),
        )
        .map_err(|e| AdminServiceError::InternalError(format!("读取库存失败: {e}")))?;
        Ok(InventoryIdsResponse {
            truncated: total > ids.len() as u64,
            ids,
            total,
        })
    }

    /// The store filter for list-style query parameters. Unknown values filter nothing.
    fn inventory_filter(
        &self,
        params: FilterParams<'_>,
    ) -> Result<InventoryListFilter, AdminServiceError> {
        let trimmed = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty() && *value != "__all__")
                .map(str::to_string)
        };
        let status = trimmed(params.status).filter(|status| {
            [STATUS_STORED, STATUS_INVALID, STATUS_PUSHING, STATUS_PUSHED]
                .contains(&status.as_str())
        });
        let subscription_titles = match params.subscription.and_then(subscription_filter_key_public)
        {
            Some(key) => {
                let titles = super::service::block_on_admin_store_public(
                    self.inventory_store().subscription_titles(),
                )
                .map_err(|e| AdminServiceError::InternalError(format!("读取库存失败: {e}")))?;
                Some(titles_of_tier(titles, &key))
            }
            None => None,
        };
        let quota = trimmed(params.quota)
            .filter(|quota| ["remaining", "exhausted", "unchecked"].contains(&quota.as_str()));
        let (proxy, proxy_resource_id) = match trimmed(params.proxy) {
            Some(proxy) if proxy == "with" || proxy == "without" => (Some(proxy), None),
            Some(proxy) => (None, proxy.trim_start_matches('#').parse::<u64>().ok()),
            None => (None, None),
        };
        Ok(InventoryListFilter {
            status,
            query: params.q.map(str::to_string),
            group: GroupFilter::parse(params.group),
            origin: OriginFilter::parse(params.origin),
            subscription_titles,
            quota,
            proxy,
            proxy_resource_id,
            auth_kind: trimmed(params.auth).map(|auth| auth.to_ascii_lowercase()),
            sort: InventorySort::parse(params.sort),
            ascending: params.order.map(str::trim) == Some("asc"),
            limit: 0,
            offset: 0,
        })
    }

    fn inventory_renewal_settings(&self) -> InventoryRenewalSettings {
        let config = self.inventory_runtime_config();
        InventoryRenewalSettings {
            enabled: config.token_refresh_background_enabled,
            scan_interval_secs: config.token_refresh_background_interval_secs,
            min_interval_secs: config.inventory_renew_min_interval_secs,
            max_per_pass: config.inventory_renew_max_per_pass,
            token_refresh_max_rpm: config.token_refresh_max_rpm,
        }
    }

    pub async fn import_inventory(
        &self,
        req: InventoryImportRequest,
    ) -> Result<InventoryImportResponse, AdminServiceError> {
        self.import_inventory_with_progress(req, |_| {}).await
    }

    pub async fn import_inventory_with_progress(
        &self,
        req: InventoryImportRequest,
        report: impl Fn(InventoryProgress) + Send + Sync,
    ) -> Result<InventoryImportResponse, AdminServiceError> {
        if req.credentials.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有可导入的账号".to_string(),
            ));
        }
        if req.credentials.len() > MAX_IMPORT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多导入 {MAX_IMPORT} 个账号"
            )));
        }
        let group = normalize_group_name(req.group.as_deref())?;
        let rotation: Vec<u64> = {
            let mut seen = HashSet::new();
            req.defaults
                .proxy_resource_ids
                .iter()
                .copied()
                .filter(|id| seen.insert(*id))
                .collect()
        };
        let mut wanted_proxies = rotation.clone();
        wanted_proxies.extend(req.defaults.proxy_resource_id);
        let missing = self
            .inventory_token_manager()
            .missing_proxy_resource_ids(&wanted_proxies);
        if !missing.is_empty() {
            return Err(AdminServiceError::InvalidCredential(format!(
                "代理资源不存在或已删除: {missing:?}"
            )));
        }

        let store = self.inventory_store();
        let pool = self.pool_lookup();
        let total = req.credentials.len();
        let mut items = Vec::with_capacity(total);
        let mut seen_in_batch = HashSet::new();
        for (index, mut request) in req.credentials.into_iter().enumerate() {
            let import_index = index + 1;
            report(import_progress(&items, total, Some(import_index)));
            apply_inventory_defaults(
                &mut request,
                &req.defaults,
                rotation.get(index % rotation.len().max(1)).copied(),
            );
            // Scheduling parameters belong to the pool; they are chosen when the account is pushed.
            request.priority = 0;
            request.fast = 0;
            request.max_concurrent_requests = None;
            request.rpm = None;
            request.supported_models = Vec::new();
            let email = request.email.clone();
            let mut credential = match self.inventory_credential_from_request(request) {
                Ok(credential) => credential,
                Err(err) => {
                    items.push(InventoryImportItem {
                        index: import_index,
                        ok: false,
                        skipped: false,
                        inventory_id: None,
                        email,
                        message: Some(err.to_string()),
                    });
                    continue;
                }
            };
            let (auth_kind, api_key_hash, refresh_token_hash) = secret_hashes(&credential);
            let secret = refresh_token_hash.clone().or(api_key_hash.clone());
            if let Some(reason) = duplicate_reason(&pool, secret.as_deref(), &mut seen_in_batch) {
                items.push(InventoryImportItem {
                    index: import_index,
                    ok: false,
                    skipped: true,
                    inventory_id: None,
                    email,
                    message: Some(reason),
                });
                continue;
            }
            match super::service::block_on_admin_store_public(
                store.find_duplicates(refresh_token_hash.as_deref(), api_key_hash.as_deref()),
            ) {
                Ok(found) if !found.is_empty() => {
                    let (id, status) = &found[0];
                    let reason = if status == STATUS_PUSHED {
                        format!("已在库存 #{id} 记录，并已推送到账号池")
                    } else {
                        format!("库存中已有该账号 #{id}")
                    };
                    items.push(InventoryImportItem {
                        index: import_index,
                        ok: false,
                        skipped: true,
                        inventory_id: Some(*id),
                        email,
                        message: Some(reason),
                    });
                    continue;
                }
                Ok(_) => {}
                Err(err) => {
                    items.push(InventoryImportItem {
                        index: import_index,
                        ok: false,
                        skipped: false,
                        inventory_id: None,
                        email,
                        message: Some(format!("查重失败: {err}")),
                    });
                    continue;
                }
            }
            // Fix the device fingerprint now, so the account keeps the same one once pushed.
            crate::kiro::machine_id::ensure_identity_fields(
                &mut credential,
                &self.inventory_runtime_config(),
            );
            let data = credential_json(&credential)?;
            let inserted =
                super::service::block_on_admin_store_public(store.insert(NewInventoryRow {
                    auth_kind: &auth_kind,
                    refresh_token_hash: refresh_token_hash.as_deref(),
                    api_key_hash: api_key_hash.as_deref(),
                    identity_key: None,
                    email: credential.email.as_deref(),
                    data: &data,
                    source: req.source.as_deref(),
                    note: None,
                    group_name: group.as_deref(),
                }));
            let row = match inserted {
                Ok(row) => row,
                Err(err) => {
                    let message = if err.to_string().contains("duplicate key") {
                        "库存中已有该账号".to_string()
                    } else {
                        format!("写入库存失败: {err}")
                    };
                    items.push(InventoryImportItem {
                        index: import_index,
                        ok: false,
                        skipped: true,
                        inventory_id: None,
                        email,
                        message: Some(message),
                    });
                    continue;
                }
            };
            let mut message = None;
            if req.check
                && let Err(err) = self.check_inventory_row(&store, row.clone()).await
            {
                message = Some(format!("已入库，查询失败: {err}"));
            }
            items.push(InventoryImportItem {
                index: import_index,
                ok: true,
                skipped: false,
                inventory_id: Some(row.id),
                email: credential.email.clone().or(email),
                message,
            });
        }
        report(import_progress(&items, total, None));
        self.audit(
            "inventory_import",
            "credential_inventory",
            None,
            true,
            None,
            json!({
                "total": total,
                "imported": items.iter().filter(|i| i.ok).count(),
                "group": group,
            }),
        );
        let imported = items.iter().filter(|item| item.ok).count();
        let skipped = items.iter().filter(|item| item.skipped).count();
        Ok(InventoryImportResponse {
            total,
            imported,
            skipped,
            failed: total - imported - skipped,
            items,
        })
    }

    /// Refreshes the token (storing a rotated refresh token) and queries quota and subscription.
    /// Refreshes one account's token under the renewal's row lock, in a task of its own: once
    /// the upstream has rotated the refresh token, the new one is stored even if the request
    /// that asked for it goes away.
    async fn refresh_inventory_account(&self, id: u64) -> Result<KiroCredentials, RowFailure> {
        let store = self.inventory_store();
        let manager = self.inventory_token_manager();
        let outcome = tokio::spawn(async move {
            store
                .refresh_locked(id, move |row| async move { renew_row(&manager, row).await })
                .await
        })
        .await;
        match outcome {
            Ok(Ok(LockedRefresh::Refreshed(data))) => serde_json::from_value(data)
                .map_err(|e| RowFailure::Failed(format!("库存账号数据损坏: {e}"))),
            Ok(Ok(LockedRefresh::Failed { error, invalid })) => Err(if invalid {
                RowFailure::Invalid(error)
            } else {
                RowFailure::Failed(error)
            }),
            Ok(Ok(LockedRefresh::Deferred)) => Err(RowFailure::Limited),
            Ok(Ok(LockedRefresh::Busy)) => Err(RowFailure::Busy),
            Ok(Ok(LockedRefresh::Missing)) => {
                Err(RowFailure::Failed("库存账号不存在或已推送".to_string()))
            }
            Ok(Err(err)) => Err(RowFailure::Failed(format!("保存续期结果失败: {err}"))),
            Err(err) => Err(RowFailure::Failed(format!("续期任务异常: {err}"))),
        }
    }

    /// Queries an account's quota and subscription. The stored access token is used while it
    /// lasts; it is refreshed (and stored) when it has expired, or once when the query is
    /// refused with an auth error.
    async fn check_inventory_row(
        &self,
        store: &InventoryStore,
        row: InventoryRow,
    ) -> Result<(), RowFailure> {
        let result = self.check_inventory_account(store, &row).await;
        if let Err(failure @ (RowFailure::Invalid(_) | RowFailure::Failed(_))) = &result {
            let _ = super::service::block_on_admin_store_public(store.save_check(
                row.id,
                None,
                Some(&failure.message()),
                None,
            ));
        }
        result
    }

    async fn check_inventory_account(
        &self,
        store: &InventoryStore,
        row: &InventoryRow,
    ) -> Result<(), RowFailure> {
        let mut credential =
            credential_from_row(row).map_err(|e| RowFailure::Failed(e.to_string()))?;
        let manager = self.inventory_token_manager();
        let refreshable = !credential.is_api_key_credential();
        let mut refreshed = false;
        if refreshable && is_token_expired(&credential) {
            credential = self.refresh_inventory_account(row.id).await?;
            refreshed = true;
        }
        let mut usage = manager
            .usage_limits_for_detached_credential(&credential)
            .await;
        if let Err(err) = &usage
            && refreshable
            && !refreshed
            && looks_like_auth_error(&err.to_string())
        {
            credential = self.refresh_inventory_account(row.id).await?;
            usage = manager
                .usage_limits_for_detached_credential(&credential)
                .await;
        }
        let usage = usage.map_err(|err| RowFailure::Failed(format!("查询额度失败: {err}")))?;
        let email = usage.email().map(str::to_string);
        let balance = balance_response_from_usage_public(row.id, usage);
        let value =
            serde_json::to_value(&balance).map_err(|e| RowFailure::Failed(e.to_string()))?;
        super::service::block_on_admin_store_public(store.save_check(
            row.id,
            Some(&value),
            None,
            email.as_deref(),
        ))
        .map_err(|e| RowFailure::Failed(format!("保存查询结果失败: {e}")))
    }

    /// Checks the accounts one after another. Once the refresh limit shared with the pool says
    /// no, the rest are returned as deferred instead of being tried.
    pub async fn check_inventory(
        &self,
        req: InventoryIdsRequest,
    ) -> Result<InventoryActionResponse, AdminServiceError> {
        let store = self.inventory_store();
        let mut items = Vec::with_capacity(req.ids.len());
        let mut limited = false;
        for id in dedup(req.ids) {
            if limited {
                items.push(RowFailure::Limited.item(id));
                continue;
            }
            let row = match super::service::block_on_admin_store_public(store.get(id)) {
                Ok(Some(row)) if row.status == STATUS_STORED || row.status == STATUS_INVALID => row,
                Ok(Some(row)) => {
                    items.push(InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: row.pushed_credential_id,
                        message: Some("已推送到账号池的账号请在账号页查询".to_string()),
                        deferred: false,
                    });
                    continue;
                }
                Ok(None) => {
                    items.push(InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: None,
                        message: Some("库存账号不存在".to_string()),
                        deferred: false,
                    });
                    continue;
                }
                Err(err) => {
                    items.push(InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: None,
                        message: Some(err.to_string()),
                        deferred: false,
                    });
                    continue;
                }
            };
            match self.check_inventory_row(&store, row).await {
                Ok(()) => items.push(InventoryActionItem {
                    id,
                    ok: true,
                    credential_id: None,
                    message: None,
                    deferred: false,
                }),
                Err(failure) => {
                    limited = matches!(failure, RowFailure::Limited);
                    items.push(failure.item(id));
                }
            }
        }
        Ok(InventoryActionResponse::from_items(items))
    }

    /// Calls the model once with an inventory account, as the pool's account test does. The
    /// token is refreshed and stored first when it has expired, or once when the call is
    /// refused with an auth error. Failures past the request checks come back as an outcome,
    /// not an HTTP error.
    pub async fn test_inventory(
        &self,
        id: u64,
        req: TestCredentialRequest,
    ) -> Result<InventoryTestResponse, AdminServiceError> {
        let (model, model_id, _prompt, request_body) =
            self.inventory_model_test_request(&req.model, req.prompt.as_deref())?;
        let store = self.inventory_store();
        let row = super::service::block_on_admin_store_public(store.get(id))
            .map_err(|e| AdminServiceError::InternalError(e.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        if row.status != STATUS_STORED && row.status != STATUS_INVALID {
            return Err(AdminServiceError::Conflict(
                "已推送到账号池的账号请在账号页测试".to_string(),
            ));
        }
        let started = std::time::Instant::now();
        let mut response = InventoryTestResponse {
            id,
            outcome: "success",
            stage: None,
            model,
            model_id,
            response: None,
            refreshed: false,
            duration_ms: 0,
            message: None,
        };
        let finish = |mut response: InventoryTestResponse| {
            response.duration_ms = started.elapsed().as_millis() as u64;
            Ok(response)
        };
        let mut credential = credential_from_row(&row)?;
        let refreshable = !credential.is_api_key_credential();
        if refreshable && is_token_expired(&credential) {
            match self.refresh_inventory_account(id).await {
                Ok(fresh) => {
                    credential = fresh;
                    response.refreshed = true;
                }
                Err(failure) => return finish(failure.test_response(response, "refresh")),
            }
        }
        let label = format!("#{id}");
        let mut result = self
            .call_inventory_model_test(&credential, &request_body, &label)
            .await;
        if let Err(err) = &result
            && refreshable
            && !response.refreshed
            && looks_like_auth_error(&err.to_string())
        {
            match self.refresh_inventory_account(id).await {
                Ok(fresh) => {
                    credential = fresh;
                    response.refreshed = true;
                    result = self
                        .call_inventory_model_test(&credential, &request_body, &label)
                        .await;
                }
                Err(failure) => return finish(failure.test_response(response, "refresh")),
            }
        }
        match result {
            Ok(text) => response.response = Some(text),
            Err(err) => {
                response.outcome = "failed";
                response.stage = Some("model");
                response.message = Some(err.to_string());
            }
        }
        finish(response)
    }

    async fn call_inventory_model_test(
        &self,
        credential: &KiroCredentials,
        request_body: &str,
        label: &str,
    ) -> Result<String, AdminServiceError> {
        let ctx = self
            .inventory_token_manager()
            .detached_call_context(credential.clone())
            .map_err(|e| AdminServiceError::UpstreamError(e.to_string()))?;
        self.inventory_call_model_test(ctx, request_body, label.to_string())
            .await
    }

    pub fn update_inventory(
        &self,
        id: u64,
        req: InventoryUpdateRequest,
    ) -> Result<InventoryItem, AdminServiceError> {
        let store = self.inventory_store();
        super::service::block_on_admin_store_public(store.get(id))
            .map_err(|e| AdminServiceError::InternalError(e.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        let group = req
            .group
            .as_ref()
            .map(|group| normalize_group_name(group.as_deref()))
            .transpose()?;
        let mut edit = DataEdit::default();
        if let Some(region) = req.auth_region {
            edit.set_or_remove("authRegion", region.trim());
        }
        if let Some(region) = req.api_region {
            edit.set_or_remove("apiRegion", region.trim());
        }
        if let Some(resource) = req.proxy_resource_id {
            edit.remove(&["proxyResourceId"]);
            if let Some(resource_id) = resource {
                self.require_proxy_resources(&[resource_id])?;
                edit.remove(&DIRECT_PROXY_KEYS);
                edit.set("proxyResourceId", json!(resource_id));
            }
        }
        if let Some(url) = req.proxy_url {
            edit.remove(&DIRECT_PROXY_KEYS);
            let url = url.trim();
            if !url.is_empty() {
                edit.remove(&["proxyResourceId"]);
                edit.set("proxyUrl", json!(url));
                edit.set_present("proxyUsername", req.proxy_username.as_deref());
                edit.set_present("proxyPassword", req.proxy_password.as_deref());
            }
        }
        let note = req
            .note
            .as_deref()
            .map(|note| Some(note.trim()).filter(|note| !note.is_empty()));
        let updated = super::service::block_on_admin_store_public(store.patch_data(
            id,
            &edit.remove,
            &serde_json::Value::Object(edit.patch),
            note,
        ))
        .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        if !updated {
            return Err(AdminServiceError::Conflict(
                "已推送或正在推送的账号不能修改".to_string(),
            ));
        }
        if let Some(group) = group {
            super::service::block_on_admin_store_public(store.set_group(&[id], group.as_deref()))
                .map_err(|e| AdminServiceError::InternalError(e.to_string()))?;
        }
        let row = super::service::block_on_admin_store_public(store.get(id))
            .map_err(|e| AdminServiceError::InternalError(e.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        Ok(self.inventory_item(row, &self.pool_lookup()))
    }

    fn require_proxy_resources(&self, ids: &[u64]) -> Result<(), AdminServiceError> {
        let missing = self
            .inventory_token_manager()
            .missing_proxy_resource_ids(ids);
        if missing.is_empty() {
            return Ok(());
        }
        let missing = missing
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join("、");
        Err(AdminServiceError::InvalidCredential(format!(
            "代理资源 {missing} 不存在"
        )))
    }

    /// Sets or removes the proxy of many accounts at once; each row is patched in place.
    pub fn set_inventory_proxy(
        &self,
        req: InventoryProxyRequest,
    ) -> Result<InventoryActionResponse, AdminServiceError> {
        let plan = ProxyPlan::parse(&req).map_err(AdminServiceError::InvalidCredential)?;
        if let ProxyPlan::Resources(ids) = &plan {
            self.require_proxy_resources(ids)?;
        }
        let store = self.inventory_store();
        let items = dedup(req.ids)
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                let patch = plan.patch(index);
                let result = super::service::block_on_admin_store_public(store.patch_data(
                    id,
                    &PROXY_KEYS,
                    &patch,
                    None,
                ));
                InventoryActionItem {
                    id,
                    ok: matches!(result, Ok(true)),
                    credential_id: None,
                    message: match result {
                        Ok(true) => None,
                        Ok(false) => Some("账号不在库存中，或已推送".to_string()),
                        Err(err) => Some(err.to_string()),
                    },
                    deferred: false,
                }
            })
            .collect();
        Ok(InventoryActionResponse::from_items(items))
    }

    pub fn delete_inventory(
        &self,
        req: InventoryIdsRequest,
    ) -> Result<InventoryActionResponse, AdminServiceError> {
        let store = self.inventory_store();
        let items = dedup(req.ids)
            .into_iter()
            .map(
                |id| match super::service::block_on_admin_store_public(store.soft_delete(id)) {
                    Ok(true) => InventoryActionItem {
                        id,
                        ok: true,
                        credential_id: None,
                        message: None,
                        deferred: false,
                    },
                    Ok(false) => InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: None,
                        message: Some("不存在或正在推送".to_string()),
                        deferred: false,
                    },
                    Err(err) => InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: None,
                        message: Some(err.to_string()),
                        deferred: false,
                    },
                },
            )
            .collect::<Vec<_>>();
        self.audit(
            "inventory_delete",
            "credential_inventory",
            None,
            true,
            None,
            json!({ "ids": items.iter().filter(|i| i.ok).map(|i| i.id).collect::<Vec<_>>() }),
        );
        Ok(InventoryActionResponse::from_items(items))
    }

    /// Moves accounts into the pool through the regular import. A bound proxy that can still be
    /// used is kept; the push defaults only fill in what the account does not have.
    pub async fn push_inventory(
        &self,
        req: InventoryPushRequest,
    ) -> Result<InventoryActionResponse, AdminServiceError> {
        self.push_inventory_with_progress(req, |_| {}).await
    }

    pub async fn push_inventory_with_progress(
        &self,
        req: InventoryPushRequest,
        report: impl Fn(InventoryProgress) + Send + Sync,
    ) -> Result<InventoryActionResponse, AdminServiceError> {
        if req.ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有选择账号".to_string(),
            ));
        }
        if req.ids.len() > MAX_IMPORT {
            return Err(AdminServiceError::InvalidCredential(format!(
                "单次最多推送 {MAX_IMPORT} 个账号"
            )));
        }
        let store = self.inventory_store();
        let manager = self.inventory_token_manager();
        let rotation: Vec<u64> = {
            let mut seen = HashSet::new();
            req.defaults
                .proxy_resource_ids
                .iter()
                .copied()
                .filter(|id| seen.insert(*id))
                .collect()
        };
        let ids = dedup(req.ids.clone());
        let total = ids.len();
        let mut initial_progress = push_progress(&[], total, None);
        initial_progress.active_count = Some(0);
        report(initial_progress);
        let progress_state = parking_lot::Mutex::new((
            Vec::<InventoryActionItem>::with_capacity(total),
            std::collections::BTreeSet::new(),
        ));
        let progress = |item: Option<InventoryActionItem>, index: usize, starting: bool| {
            let mut state = progress_state.lock();
            if starting {
                state.1.insert(index + 1);
            } else {
                state.1.remove(&(index + 1));
                if let Some(item) = item {
                    state.0.push(item);
                }
            }
            let mut event = push_progress(&state.0, total, state.1.first().copied());
            event.active_count = Some(state.1.len());
            report(event);
        };
        let mut jobs = Vec::with_capacity(total);
        for (index, id) in ids.into_iter().enumerate() {
            let prepared = async {
                let row = store
                    .get(id)
                    .await
                    .map_err(|error| AdminServiceError::InternalError(error.to_string()))?
                    .ok_or_else(|| {
                        AdminServiceError::InvalidCredential("库存账号不存在".to_string())
                    })?;
                let request = self.inventory_push_request(&row, &req, &rotation, index)?;
                let credentials = self.inventory_credential_from_request(request.clone())?;
                let proxy = manager
                    .inventory_push_proxy(credentials)
                    .map_err(|error| AdminServiceError::InvalidCredential(error.to_string()))?;
                Ok::<_, AdminServiceError>(push_proxy_key(proxy.as_ref()))
            }
            .await;
            let key = prepared
                .as_ref()
                .cloned()
                .unwrap_or_else(|_| "invalid".to_string());
            let lane = push_proxy_lane(&key);
            jobs.push((key, (index, id, prepared, lane)));
        }
        let concurrency = if req.parallel_by_proxy {
            PUSH_PROXY_CONCURRENCY
        } else {
            1
        };
        let mut ordered = run_proxy_queues(jobs, concurrency, |(index, id, prepared, lane)| {
            let store = &store;
            let progress = &progress;
            let req = &req;
            let rotation = &rotation;
            async move {
                let _lane = lane.lock().await;
                progress(None, index, true);
                let item = match prepared {
                    Ok(key) => {
                        self.push_inventory_account(store, id, index, req, rotation, key)
                            .await
                    }
                    Err(error) => InventoryActionItem {
                        id,
                        ok: false,
                        credential_id: None,
                        message: Some(error.to_string()),
                        deferred: false,
                    },
                };
                progress(Some(item.clone()), index, false);
                (index, item)
            }
        })
        .await;
        ordered.sort_by_key(|(index, _)| *index);
        let items: Vec<_> = ordered.into_iter().map(|(_, item)| item).collect();
        let mut final_progress = push_progress(&items, total, None);
        final_progress.active_count = Some(0);
        report(final_progress);
        self.audit(
            "inventory_push",
            "credential_inventory",
            None,
            true,
            None,
            json!({ "pushed": items.iter().filter(|i| i.ok).map(|i| json!({ "inventoryId": i.id, "credentialId": i.credential_id })).collect::<Vec<_>>() }),
        );
        Ok(InventoryActionResponse::from_items(items))
    }

    fn inventory_push_request(
        &self,
        row: &InventoryRow,
        req: &InventoryPushRequest,
        rotation: &[u64],
        index: usize,
    ) -> Result<AddCredentialRequest, AdminServiceError> {
        let mut credential = credential_from_row(row)?;
        if let Some(resource_id) = credential.proxy_resource_id
            && !self
                .inventory_token_manager()
                .proxy_resource_enabled(resource_id)
        {
            credential.proxy_resource_id = None;
        }
        let mut request: AddCredentialRequest =
            serde_json::from_value(credential_json(&credential)?).map_err(|error| {
                AdminServiceError::InternalError(format!("转换库存账号失败: {error}"))
            })?;
        request.disabled = None;
        let mut request = super::service::apply_batch_import_defaults_public(
            request,
            &req.defaults,
            rotation.get(index % rotation.len().max(1)).copied(),
        );
        if req.restore_origin_settings
            && let Some(origin) = OriginSnapshot::of_row(row)
        {
            origin.restore_settings(&mut request);
        }
        Ok(request)
    }

    async fn push_inventory_account(
        &self,
        store: &InventoryStore,
        id: u64,
        index: usize,
        req: &InventoryPushRequest,
        rotation: &[u64],
        proxy_key: String,
    ) -> InventoryActionItem {
        let failed = |message: String| InventoryActionItem {
            id,
            ok: false,
            credential_id: None,
            message: Some(message),
            deferred: false,
        };
        let row = match store.begin_push(id).await {
            Ok(Some(row)) => row,
            Ok(None) => return failed("账号不在库存中，或已推送、正在推送".to_string()),
            Err(error) => return failed(error.to_string()),
        };
        let outcome = async {
            let request = self.inventory_push_request(&row, req, rotation, index)?;
            let prepared = self.inventory_credential_from_request(request.clone())?;
            let proxy = self
                .inventory_token_manager()
                .inventory_push_proxy(prepared)
                .map_err(|error| AdminServiceError::InvalidCredential(error.to_string()))?;
            if push_proxy_key(proxy.as_ref()) != proxy_key {
                return Err(AdminServiceError::Conflict(
                    "代理配置已变化，请重新推送".to_string(),
                ));
            }
            self.add_credential_for_inventory(request, req.auto_discover_supported_models)
                .await
        }
        .await;
        match outcome {
            Ok(credential_id) => {
                let persisted = store.finish_push(id, credential_id).await;
                InventoryActionItem {
                    id,
                    ok: persisted.is_ok(),
                    credential_id: Some(credential_id),
                    message: persisted
                        .err()
                        .map(|error| format!("账号已入池，库存状态更新失败，等待恢复: {error}")),
                    deferred: false,
                }
            }
            Err(error) => {
                let message = error.to_string();
                let _ = store.abort_push(id, &format!("推送失败: {message}")).await;
                failed(message)
            }
        }
    }

    /// Finishes pushes cut short by a crash: a row left in `pushing` is marked pushed when the pool
    /// already holds the account, and returned to the inventory otherwise.
    pub async fn reconcile_inventory_pushes(&self) -> anyhow::Result<usize> {
        let store = self.inventory_store();
        let rows = store.stale_pushing(STALE_PUSH_SECS).await?;
        let snapshot = self.inventory_token_manager().base_snapshot();
        let mut reconciled = 0;
        for row in rows {
            let pool_id = snapshot
                .entries
                .iter()
                .find(|entry| {
                    row.refresh_token_hash.is_some()
                        && entry.refresh_token_hash == row.refresh_token_hash
                        || row.api_key_hash.is_some() && entry.api_key_hash == row.api_key_hash
                })
                .map(|entry| entry.id);
            match pool_id {
                Some(credential_id) => store.finish_push(row.id, credential_id).await?,
                None => store.abort_push(row.id, "上次推送中断，已退回库存").await?,
            }
            reconciled += 1;
        }
        Ok(reconciled)
    }
}

// ---------------------------------------------------------------------------
// Groups, export, and moving disabled pool accounts in
// ---------------------------------------------------------------------------

impl AdminService {
    pub fn inventory_groups(&self) -> Result<InventoryGroupsResponse, AdminServiceError> {
        let groups =
            super::service::block_on_admin_store_public(self.inventory_store().group_counts())
                .map_err(|e| AdminServiceError::InternalError(format!("读取库存分组失败: {e}")))?;
        Ok(InventoryGroupsResponse {
            groups: groups
                .into_iter()
                .map(|group| InventoryGroupItem {
                    name: group.name,
                    total: group.counts.total,
                    stored: group.counts.stored,
                    invalid: group.counts.invalid,
                    pushing: group.counts.pushing,
                    pushed: group.counts.pushed,
                })
                .collect(),
        })
    }

    fn inventory_group_names(&self) -> Vec<String> {
        super::service::block_on_admin_store_public(self.inventory_store().group_counts())
            .map(|groups| groups.into_iter().filter_map(|group| group.name).collect())
            .unwrap_or_default()
    }

    pub fn set_inventory_group(
        &self,
        req: InventorySetGroupRequest,
    ) -> Result<InventoryGroupChangeResponse, AdminServiceError> {
        let ids = dedup(req.ids);
        if ids.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "至少选择一个库存账号".to_string(),
            ));
        }
        let group = normalize_group_name(req.group.as_deref())?;
        let updated = super::service::block_on_admin_store_public(
            self.inventory_store().set_group(&ids, group.as_deref()),
        )
        .map_err(|e| AdminServiceError::InternalError(format!("设置分组失败: {e}")))?;
        self.audit(
            "inventory_set_group",
            "credential_inventory",
            None,
            true,
            None,
            json!({ "ids": ids, "group": group, "updated": updated }),
        );
        Ok(InventoryGroupChangeResponse { updated })
    }

    pub fn rename_inventory_group(
        &self,
        req: InventoryRenameGroupRequest,
    ) -> Result<InventoryGroupChangeResponse, AdminServiceError> {
        let name = required_group_name(&req.name)?;
        let new_name = required_group_name(&req.new_name)?;
        let updated = super::service::block_on_admin_store_public(
            self.inventory_store().rename_group(&name, Some(&new_name)),
        )
        .map_err(|e| AdminServiceError::InternalError(format!("重命名分组失败: {e}")))?;
        self.audit(
            "inventory_rename_group",
            "credential_inventory",
            None,
            true,
            None,
            json!({ "name": name, "newName": new_name, "updated": updated }),
        );
        Ok(InventoryGroupChangeResponse { updated })
    }

    /// Dissolves a group: its accounts stay, without a group.
    pub fn delete_inventory_group(
        &self,
        req: InventoryDeleteGroupRequest,
    ) -> Result<InventoryGroupChangeResponse, AdminServiceError> {
        let name = required_group_name(&req.name)?;
        let updated = super::service::block_on_admin_store_public(
            self.inventory_store().rename_group(&name, None),
        )
        .map_err(|e| AdminServiceError::InternalError(format!("解散分组失败: {e}")))?;
        self.audit(
            "inventory_delete_group",
            "credential_inventory",
            None,
            true,
            None,
            json!({ "name": name, "updated": updated }),
        );
        Ok(InventoryGroupChangeResponse { updated })
    }

    /// Exports the stored and invalid accounts in the pool export's credential format, so the
    /// file can be imported into the pool or an inventory again. Pushed rows hold no secrets and
    /// are counted as skipped. Returns (body, file name, exported, skipped).
    pub fn export_inventory(
        &self,
        query: InventoryExportQuery,
    ) -> Result<(String, String, usize, usize), AdminServiceError> {
        let ids = parse_id_list(query.ids.as_deref())?;
        let filter = self.inventory_filter(filter_params!(query))?;
        let rows = super::service::block_on_admin_store_public(
            self.inventory_store()
                .export_rows((!ids.is_empty()).then_some(ids.as_slice()), &filter),
        )
        .map_err(|e| AdminServiceError::InternalError(format!("读取库存失败: {e}")))?;
        let mut credentials = Vec::with_capacity(rows.len());
        let mut skipped = 0usize;
        for row in rows {
            match row.data {
                Some(data) if row.status == STATUS_STORED || row.status == STATUS_INVALID => {
                    credentials.push(data)
                }
                _ => skipped += 1,
            }
        }
        if credentials.is_empty() {
            return Err(AdminServiceError::InvalidCredential(
                "没有可导出的库存账号（已入池的账号不含密钥，不能导出）".to_string(),
            ));
        }
        let format = query
            .format
            .as_deref()
            .unwrap_or("json")
            .trim()
            .to_ascii_lowercase();
        let serialize_error =
            |e: serde_json::Error| AdminServiceError::InternalError(format!("序列化凭据失败: {e}"));
        let (body, filename) = match format.as_str() {
            "" | "json" => (
                serde_json::to_string_pretty(&credentials).map_err(serialize_error)?,
                "kiro-inventory.json",
            ),
            "jsonl" => (
                credentials
                    .iter()
                    .map(serde_json::to_string)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(serialize_error)?
                    .join("\n"),
                "kiro-inventory.jsonl",
            ),
            other => {
                return Err(AdminServiceError::InvalidCredential(format!(
                    "不支持的导出格式: {other}，可选 json、jsonl"
                )));
            }
        };
        let count = credentials.len();
        self.audit(
            "inventory_export",
            "credential_inventory",
            None,
            true,
            None,
            json!({
                "format": format,
                "count": count,
                "skipped": skipped,
                "selected": !ids.is_empty(),
                "status": filter.status,
                "group": query.group,
            }),
        );
        Ok((body, filename.to_string(), count, skipped))
    }

    /// Selected pool accounts in any state; with no explicit ids, only disabled accounts.
    fn move_candidates(&self, ids: &[u64]) -> (Vec<CredentialStatusItem>, usize) {
        let wanted: Option<HashSet<u64>> = (!ids.is_empty()).then(|| ids.iter().copied().collect());
        let mut candidates = Vec::new();
        let mut not_disabled = 0;
        for item in self.inventory_credential_items() {
            if move_in_scope(item.id, item.disabled, wanted.as_ref()) {
                not_disabled += usize::from(!item.disabled);
                candidates.push(item);
            }
        }
        (candidates, not_disabled)
    }

    pub fn preview_move_to_inventory(
        &self,
        req: MoveToInventoryRequest,
    ) -> Result<MoveToInventoryPreview, AdminServiceError> {
        let (disabled, not_disabled) = self.move_candidates(&req.ids);
        let store = self.inventory_store();
        let mut held = super::service::block_on_admin_store_public(store.held_move_keys())
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let credentials: std::collections::HashMap<u64, KiroCredentials> = self
            .inventory_token_manager()
            .export_credentials()
            .into_iter()
            .filter_map(|credential| Some((credential.id?, credential)))
            .collect();
        let duplicates = move_duplicates(
            disabled
                .iter()
                .filter(|item| is_moved(item, &req))
                .filter_map(|item| credentials.get(&item.id)),
            &mut held,
        );
        let mut reasons: std::collections::HashMap<Option<String>, MovePreviewReason> =
            std::collections::HashMap::new();
        let mut moving = 0;
        for item in &disabled {
            let abnormal = is_abnormal(item);
            let duplicate = duplicates.contains(&item.id);
            let moved = is_moved(item, &req) && !duplicate;
            let reason = item
                .disabled_reason
                .clone()
                .filter(|reason| !reason.is_empty());
            let entry = reasons
                .entry(reason.clone())
                .or_insert_with(|| MovePreviewReason {
                    suggested: reason_suggested(reason.as_deref()),
                    reason,
                    count: 0,
                    abnormal: 0,
                    moving: 0,
                    duplicates: 0,
                });
            entry.count += 1;
            entry.abnormal += usize::from(abnormal);
            entry.moving += usize::from(moved);
            entry.duplicates += usize::from(duplicate);
            moving += usize::from(moved);
        }
        let mut reasons: Vec<MovePreviewReason> = reasons.into_values().collect();
        reasons.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.reason.cmp(&b.reason)));
        Ok(MoveToInventoryPreview {
            total: disabled.len(),
            disabled: disabled.len() - not_disabled,
            moving,
            duplicates: duplicates.len(),
            excluded: disabled.len() - moving - duplicates.len(),
            not_disabled,
            reasons,
            groups: self.inventory_group_names(),
        })
    }

    /// Moves pool accounts into the inventory, one at a time: the latest copy is written
    /// to the inventory first (in `pushing`), then the pool account is deleted, then the row
    /// becomes `stored` (`invalid` for a rejected refresh token). A failed delete undoes the
    /// inventory write; a crash in between is settled by `reconcile_inventory_pushes`.
    pub async fn move_to_inventory(
        &self,
        req: MoveToInventoryRequest,
    ) -> Result<MoveToInventoryResponse, AdminServiceError> {
        self.move_to_inventory_with_progress(req, |_| {}).await
    }

    pub async fn move_to_inventory_with_progress(
        &self,
        req: MoveToInventoryRequest,
        report: impl Fn(InventoryProgress) + Send + Sync,
    ) -> Result<MoveToInventoryResponse, AdminServiceError> {
        let group = normalize_group_name(req.group.as_deref())?;
        let (disabled, _) = self.move_candidates(&req.ids);
        if !disabled.iter().any(|item| is_moved(item, &req)) {
            return Err(AdminServiceError::InvalidCredential(
                "没有符合当前选择条件的账号可移入库存".to_string(),
            ));
        }
        let store = self.inventory_store();
        let mut items = Vec::with_capacity(disabled.len());
        let mut excluded = 0;
        let moved_at = Utc::now();
        let total = disabled.iter().filter(|item| is_moved(item, &req)).count();
        for item in &disabled {
            if !is_moved(item, &req) {
                excluded += 1;
                continue;
            }
            report(move_progress(
                &items,
                total,
                Some(items.len() + 1),
                "moving",
            ));
            items.push(self.move_one_to_inventory(
                &store,
                item,
                req.keep_proxy,
                group.as_deref(),
                moved_at,
            ));
        }
        report(move_progress(&items, total, None, "moving"));
        if req.check {
            for index in 0..items.len() {
                if !items[index].ok {
                    continue;
                }
                report(move_progress(&items, total, Some(index + 1), "checking"));
                let item = &mut items[index];
                let Some(inventory_id) = item.inventory_id else {
                    continue;
                };
                let row = super::service::block_on_admin_store_public(store.get(inventory_id))
                    .ok()
                    .flatten()
                    .filter(|row| row.status == STATUS_STORED);
                if let Some(row) = row
                    && let Err(err) = self.check_inventory_row(&store, row).await
                {
                    item.message = Some(format!("已移入，查询失败: {err}"));
                }
            }
        }
        let moved = items.iter().filter(|item| item.ok).count();
        let skipped = items.iter().filter(|item| item.skipped).count();
        self.audit(
            "inventory_move_from_pool",
            "credential_inventory",
            None,
            moved == items.len(),
            (moved < items.len()).then(|| format!("{} 个账号未移入", items.len() - moved)),
            json!({
                "attempted": items.len(),
                "moved": moved,
                "skipped": skipped,
                                "excluded": excluded,
                "reasons": req.reasons,
                "excludeAbnormal": req.exclude_abnormal,
                "keepProxy": req.keep_proxy,
                "group": group,
                "selected": !req.ids.is_empty(),
            }),
        );
        Ok(MoveToInventoryResponse {
            total: items.len(),
            moved,
            skipped,
            failed: items.len() - moved - skipped,
            excluded,
            items,
        })
    }

    fn move_one_to_inventory(
        &self,
        store: &InventoryStore,
        item: &CredentialStatusItem,
        keep_proxy: bool,
        group: Option<&str>,
        moved_at: DateTime<Utc>,
    ) -> MoveToInventoryItem {
        let id = item.id;
        let origin = serde_json::to_value(OriginSnapshot::from_pool_item(item, moved_at)).ok();
        let reason = item
            .disabled_reason
            .clone()
            .filter(|reason| !reason.is_empty());
        let snapshot = item
            .account_info
            .as_ref()
            .and_then(|info| account_info_snapshot(id, info));
        let mut email = item.email.clone();
        let result = self.remove_credential_into_inventory(
            id,
            |kept: &KeptMove| kept.inventory_id,
            |latest| {
                let mut credential = latest.clone();
                prepare_moved_credential(&mut credential, keep_proxy);
                email = credential.email.clone().or(email.take());
                let (auth_kind, api_key_hash, refresh_token_hash) = secret_hashes(&credential);
                let data =
                    credential_json(&credential).map_err(|e| anyhow::anyhow!(e.to_string()))?;
                let moved = MovedInventoryRow {
                    auth_kind: &auth_kind,
                    refresh_token_hash: refresh_token_hash.as_deref(),
                    api_key_hash: api_key_hash.as_deref(),
                    identity_key: None,
                    email: credential.email.as_deref(),
                    data: &data,
                    source: Some(MOVED_FROM_POOL_SOURCE),
                    group_name: group,
                    account_info: snapshot.as_ref().map(|(info, _)| info),
                    account_info_at: snapshot.as_ref().and_then(|(_, at)| *at),
                    origin_credential_id: id,
                    origin_reason: reason.as_deref(),
                    origin_snapshot: origin.as_ref(),
                };
                let matches =
                    super::service::block_on_admin_store_public(store.find_move_matches(
                        refresh_token_hash.as_deref(),
                        api_key_hash.as_deref(),
                        id,
                    ))?;
                // A copy the inventory still owns means the account is in both places; keep the
                // pool account rather than guess which copy is current.
                if let Some(existing) = matches.iter().find(|m| m.status != STATUS_PUSHED) {
                    return Err(anyhow::Error::new(MoveSkipped(format!(
                        "库存中已有该账号 #{}",
                        existing.id
                    ))));
                }
                // The row this account was pushed from comes back instead of a duplicate.
                let pushed_from = matches
                    .iter()
                    .find(|m| m.pushed_credential_id == Some(id))
                    .or_else(|| matches.last());
                match pushed_from {
                    Some(previous) => {
                        let row = super::service::block_on_admin_store_public(
                            store.begin_move_revive(previous.id, &moved),
                        )?
                        .ok_or_else(|| {
                            anyhow::Error::new(MoveSkipped(format!(
                                "库存 #{} 的状态刚刚变化，请重试",
                                previous.id
                            )))
                        })?;
                        Ok(KeptMove {
                            inventory_id: row.id,
                            revived_from_pool_id: Some(previous.pushed_credential_id.unwrap_or(id)),
                        })
                    }
                    None => {
                        let row = super::service::block_on_admin_store_public(
                            store.begin_move_insert(&moved),
                        )?;
                        Ok(KeptMove {
                            inventory_id: row.id,
                            revived_from_pool_id: None,
                        })
                    }
                }
            },
        );
        match result {
            Ok(kept) => {
                let invalid = reason.as_deref() == Some("InvalidRefreshToken");
                let finished = super::service::block_on_admin_store_public(
                    store.finish_move(kept.inventory_id, invalid),
                )
                .or_else(|_| {
                    super::service::block_on_admin_store_public(
                        store.finish_move(kept.inventory_id, invalid),
                    )
                });
                MoveToInventoryItem {
                    credential_id: id,
                    ok: true,
                    skipped: false,
                    inventory_id: Some(kept.inventory_id),
                    email,
                    message: finished
                        .err()
                        .map(|err| format!("已移入，库存状态更新失败（重启后自动修复）: {err}")),
                }
            }
            Err(KeepThenDeleteError::NotKept(error)) => {
                let skipped_reason = error.downcast_ref::<MoveSkipped>().map(|s| s.0.clone());
                let conflict = skipped_reason.is_none()
                    && matches!(
                        self.inventory_delete_error(anyhow::anyhow!(error.to_string()), id),
                        AdminServiceError::Conflict(_)
                    );
                MoveToInventoryItem {
                    credential_id: id,
                    ok: false,
                    skipped: skipped_reason.is_some() || conflict,
                    inventory_id: None,
                    email,
                    message: Some(skipped_reason.unwrap_or_else(|| error.to_string())),
                }
            }
            Err(KeepThenDeleteError::DeleteFailed { kept, error }) => {
                let rollback = super::service::block_on_admin_store_public(
                    store.rollback_move(kept.inventory_id, kept.revived_from_pool_id),
                );
                let message = match rollback {
                    Ok(()) => format!("删除账号池账号失败，已撤销入库: {error}"),
                    Err(rollback_error) => format!(
                        "删除账号池账号失败: {error}；撤销入库也失败（重启后自动修复）: {rollback_error}"
                    ),
                };
                MoveToInventoryItem {
                    credential_id: id,
                    ok: false,
                    skipped: false,
                    inventory_id: None,
                    email,
                    message: Some(message),
                }
            }
        }
    }
}

/// `source` of rows moved in from the pool.
const MOVED_FROM_POOL_SOURCE: &str = "账号池";

/// What a move wrote before the pool account was deleted, to finish or undo it.
struct KeptMove {
    inventory_id: u64,
    /// The `pushed` row that was revived, with the pool account it pointed at.
    revived_from_pool_id: Option<u64>,
}

/// The account is left in the pool on purpose (not a failure).
#[derive(Debug)]
struct MoveSkipped(String);

impl std::fmt::Display for MoveSkipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MoveSkipped {}

/// The account page's 账号异常: a rejected token, invalid config, suspension or lock, or an
/// authentication failure that has not recovered. Quota exhaustion and manual disabling are not.
fn is_abnormal(item: &CredentialStatusItem) -> bool {
    credential_health_status_public(item) == "account_error"
}

/// Reason code used for a disabled account without a recorded reason.
const NO_REASON: &str = "__none__";

/// Reasons selected by default; for every other reason the operator decides.
fn reason_suggested(reason: Option<&str>) -> bool {
    matches!(reason, None | Some("QuotaExceeded") | Some("Manual"))
}

/// The accounts a move skips as duplicates, walking them in move order: the inventory still
/// holds the same secret or the row it was pushed from, or an account earlier in the
/// same move uses the same secret. Mirrors the check in
/// `move_one_to_inventory`, so a preview counts what the move will do.
fn move_duplicates<'a>(
    accounts: impl IntoIterator<Item = &'a KiroCredentials>,
    held: &mut HeldMoveKeys,
) -> HashSet<u64> {
    let mut duplicates = HashSet::new();
    for credential in accounts {
        let Some(id) = credential.id else {
            continue;
        };
        let (_, api_key_hash, refresh_token_hash) = secret_hashes(credential);
        let held_already = held.pushed_credential_ids.contains(&id)
            || refresh_token_hash
                .as_ref()
                .is_some_and(|hash| held.refresh_token_hashes.contains(hash))
            || api_key_hash
                .as_ref()
                .is_some_and(|hash| held.api_key_hashes.contains(hash));
        if held_already {
            duplicates.insert(id);
            continue;
        }
        held.refresh_token_hashes.extend(refresh_token_hash);
        held.api_key_hashes.extend(api_key_hash);
    }
    duplicates
}

fn move_in_scope(id: u64, disabled: bool, wanted: Option<&HashSet<u64>>) -> bool {
    match wanted {
        Some(ids) => ids.contains(&id),
        None => disabled,
    }
}

/// Whether an account is moved with these options.
fn is_moved(item: &CredentialStatusItem, req: &MoveToInventoryRequest) -> bool {
    let reason = item
        .disabled_reason
        .as_deref()
        .filter(|reason| !reason.is_empty())
        .unwrap_or(NO_REASON);
    let selected = req
        .reasons
        .as_ref()
        .is_none_or(|reasons| reasons.iter().any(|wanted| wanted == reason));
    selected && !(req.exclude_abnormal && is_abnormal(item))
}

/// The pool's copy of an account as the inventory keeps it: scheduling parameters are chosen
/// again when it is pushed, and the proxy is dropped unless asked to keep it.
fn prepare_moved_credential(credential: &mut KiroCredentials, keep_proxy: bool) {
    credential.id = None;
    credential.disabled = false;
    credential.priority = 0;
    credential.fast = 0;
    credential.max_concurrent_requests = None;
    credential.rpm = None;
    credential.supported_models = Vec::new();
    if !keep_proxy {
        credential.proxy_url = None;
        credential.proxy_username = None;
        credential.proxy_password = None;
        credential.proxy_resource_id = None;
    }
}

/// The pool's last quota snapshot as the inventory stores it (a `BalanceResponse`), with the
/// time it was taken.
fn account_info_snapshot(
    credential_id: u64,
    info: &CredentialAccountInfo,
) -> Option<(serde_json::Value, Option<DateTime<Utc>>)> {
    let mut value = serde_json::to_value(info).ok()?;
    let object = value.as_object_mut()?;
    object.remove("meteredSinceCheck");
    object.remove("estimatedRemaining");
    object.insert("id".to_string(), json!(credential_id));
    // Kept only when it reads back the way the inventory card reads it.
    serde_json::from_value::<BalanceResponse>(value.clone()).ok()?;
    let checked_at = DateTime::parse_from_rfc3339(&info.checked_at)
        .ok()
        .map(|at| at.with_timezone(&Utc));
    Some((value, checked_at))
}

/// Group names are trimmed with inner whitespace collapsed; empty means no group.
fn normalize_group_name(value: Option<&str>) -> Result<Option<String>, AdminServiceError> {
    let Some(name) = value
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    if name == UNGROUPED_FILTER {
        return Err(AdminServiceError::InvalidCredential(format!(
            "分组名不能是 {UNGROUPED_FILTER}"
        )));
    }
    if name.chars().count() > MAX_GROUP_NAME_CHARS {
        return Err(AdminServiceError::InvalidCredential(format!(
            "分组名最长 {MAX_GROUP_NAME_CHARS} 个字符"
        )));
    }
    Ok(Some(name))
}

fn required_group_name(value: &str) -> Result<String, AdminServiceError> {
    normalize_group_name(Some(value))?
        .ok_or_else(|| AdminServiceError::InvalidCredential("分组名不能为空".to_string()))
}

fn parse_id_list(raw: Option<&str>) -> Result<Vec<u64>, AdminServiceError> {
    let ids = raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.trim_start_matches('#').parse::<u64>().map_err(|_| {
                AdminServiceError::InvalidCredential(format!("无效的库存账号 ID: {part}"))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(dedup(ids))
}

/// Renews inventory tokens with the pool's rules: the same enable switch, scan interval and
/// refresh lead from the runtime config, and the same refresh path and proxy handling.
pub fn spawn_inventory_renewal_worker(
    manager: Arc<MultiTokenManager>,
    store: InventoryStore,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let first = manager
            .runtime_config()
            .token_refresh_background_interval_secs
            .max(1);
        tokio::time::sleep(StdDuration::from_secs(first)).await;
        loop {
            let config = manager.runtime_config();
            if config.token_refresh_background_enabled {
                let now = Utc::now();
                let due_before = now
                    + chrono::Duration::seconds(config.token_refresh_background_lead_secs as i64);
                // A stored account only needs its refresh token kept alive, not a fresh access
                // token every hour; this keeps the inventory from taking over the refresh limit
                // the pool shares with it.
                let renewed_before = now
                    - chrono::Duration::seconds(config.inventory_renew_min_interval_secs as i64);
                let manager_for_pass = manager.clone();
                let result = store
                    .renew_due(
                        due_before,
                        renewed_before,
                        config.inventory_renew_max_per_pass.max(1) as usize,
                        |row| {
                            let manager = manager_for_pass.clone();
                            async move { renew_row(&manager, row).await }
                        },
                    )
                    .await;
                match result {
                    Ok(pass) if pass.renewed > 0 || pass.failed > 0 || pass.deferred => {
                        tracing::info!(
                            renewed = pass.renewed,
                            failed = pass.failed,
                            deferred = pass.deferred,
                            "库存账号 Token 续期扫描完成"
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(error = %err, "库存账号 Token 续期扫描失败，下一轮重试")
                    }
                }
            }
            let interval = manager
                .runtime_config()
                .token_refresh_background_interval_secs
                .max(1);
            tokio::time::sleep(StdDuration::from_secs(interval)).await;
        }
    })
}

/// The subscription titles that fall in a tier, as the account page tiers them.
fn titles_of_tier(titles: Vec<String>, key: &str) -> Vec<String> {
    titles
        .into_iter()
        .filter(|title| {
            subscription_key_public(Some(title.as_str()).filter(|title| !title.is_empty())) == key
        })
        .collect()
}

/// Folds the per-title totals into the summary, by subscription tier.
fn summarize(titles: &[InventoryTitleSummary], auth_kinds: Vec<String>) -> InventorySummary {
    let mut summary = InventorySummary {
        auth_kinds,
        ..InventorySummary::default()
    };
    for title in titles {
        summary.accounts += title.accounts;
        summary.unchecked += title.unchecked;
        summary.exhausted += title.exhausted;
        summary.remaining += title.remaining;
        summary.usage_limit += title.usage_limit;
        let key = subscription_key_public(Some(title.title.as_str()).filter(|t| !t.is_empty()));
        match summary
            .by_subscription
            .iter_mut()
            .find(|tier| tier.key == key)
        {
            Some(tier) => {
                tier.accounts += title.accounts;
                tier.remaining += title.remaining;
            }
            None => summary.by_subscription.push(InventorySubscriptionSummary {
                key,
                accounts: title.accounts,
                remaining: title.remaining,
            }),
        }
    }
    summary
        .by_subscription
        .sort_by(|a, b| b.accounts.cmp(&a.accounts).then_with(|| a.key.cmp(&b.key)));
    summary
}

/// Why an inventory account could not be refreshed, checked or tested right now.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowFailure {
    /// The refresh limit shared with the pool is busy: try again shortly.
    Limited,
    /// The renewal is refreshing this account right now.
    Busy,
    /// The refresh token was rejected; the account is now `invalid`.
    Invalid(String),
    Failed(String),
}

impl std::fmt::Display for RowFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl RowFailure {
    fn message(&self) -> String {
        match self {
            Self::Limited => REFRESH_DEFERRED_MESSAGE.to_string(),
            Self::Busy => "该账号正在续期，稍后再试".to_string(),
            Self::Invalid(message) | Self::Failed(message) => message.clone(),
        }
    }

    fn deferred(&self) -> bool {
        matches!(self, Self::Limited | Self::Busy)
    }

    fn item(&self, id: u64) -> InventoryActionItem {
        InventoryActionItem {
            id,
            ok: false,
            credential_id: None,
            message: Some(self.message()),
            deferred: self.deferred(),
        }
    }

    fn test_response(
        &self,
        mut response: InventoryTestResponse,
        stage: &'static str,
    ) -> InventoryTestResponse {
        response.outcome = match self {
            Self::Limited | Self::Busy => "deferred",
            Self::Invalid(_) => "invalid",
            Self::Failed(_) => "failed",
        };
        response.stage = Some(stage);
        response.message = Some(self.message());
        response
    }
}

/// An upstream refusal that a fresh access token may fix: worth one refresh and retry.
fn looks_like_auth_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "401",
        "403",
        "unauthorized",
        "expired",
        "invalid token",
        "accessdenied",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// The keys of a direct proxy in the stored credential.
const DIRECT_PROXY_KEYS: [&str; 3] = ["proxyUrl", "proxyUsername", "proxyPassword"];
/// Every proxy key in the stored credential.
const PROXY_KEYS: [&str; 4] = [
    "proxyUrl",
    "proxyUsername",
    "proxyPassword",
    "proxyResourceId",
];

/// Keys to drop from and values to merge into a stored credential, applied in one statement.
#[derive(Debug, Default)]
struct DataEdit {
    remove: Vec<&'static str>,
    patch: serde_json::Map<String, serde_json::Value>,
}

impl DataEdit {
    fn remove(&mut self, keys: &[&'static str]) {
        for key in keys {
            self.patch.remove(*key);
            if !self.remove.contains(key) {
                self.remove.push(key);
            }
        }
    }

    fn set(&mut self, key: &'static str, value: serde_json::Value) {
        self.patch.insert(key.to_string(), value);
    }

    /// Sets a non-empty value; leaves the key removed otherwise.
    fn set_present(&mut self, key: &'static str, value: Option<&str>) {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            self.set(key, json!(value));
        }
    }

    fn set_or_remove(&mut self, key: &'static str, value: &str) {
        self.remove(&[key]);
        if !value.is_empty() {
            self.set(key, json!(value));
        }
    }
}

/// A validated batch proxy request.
#[derive(Debug, Clone, PartialEq)]
enum ProxyPlan {
    None,
    Resources(Vec<u64>),
    Direct {
        url: String,
        username: Option<String>,
        password: Option<String>,
    },
}

impl ProxyPlan {
    fn parse(req: &InventoryProxyRequest) -> Result<Self, String> {
        let trimmed = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        match req.mode.as_str() {
            "none" => Ok(Self::None),
            "single" => req
                .proxy_resource_id
                .map(|id| Self::Resources(vec![id]))
                .ok_or_else(|| "请选择代理资源".to_string()),
            "round_robin" => {
                let ids = dedup(req.proxy_resource_ids.clone());
                if ids.is_empty() {
                    Err("请选择至少一个代理资源".to_string())
                } else {
                    Ok(Self::Resources(ids))
                }
            }
            "direct_url" => {
                let url = trimmed(&req.proxy_url).ok_or_else(|| "请填写代理地址".to_string())?;
                Ok(Self::Direct {
                    url,
                    username: trimmed(&req.proxy_username),
                    password: trimmed(&req.proxy_password),
                })
            }
            other => Err(format!("未知的代理模式: {other}")),
        }
    }

    /// The proxy keys for the account at `index` in the request (all four are removed first).
    fn patch(&self, index: usize) -> serde_json::Value {
        match self {
            Self::None => json!({}),
            Self::Resources(ids) => json!({ "proxyResourceId": ids[index % ids.len()] }),
            Self::Direct {
                url,
                username,
                password,
            } => {
                let mut patch = serde_json::Map::new();
                patch.insert("proxyUrl".to_string(), json!(url));
                if let Some(username) = username {
                    patch.insert("proxyUsername".to_string(), json!(username));
                }
                if let Some(password) = password {
                    patch.insert("proxyPassword".to_string(), json!(password));
                }
                serde_json::Value::Object(patch)
            }
        }
    }
}

async fn renew_row(manager: &MultiTokenManager, row: InventoryRow) -> RenewOutcome {
    let credential = match row
        .data
        .clone()
        .map(serde_json::from_value::<KiroCredentials>)
    {
        Some(Ok(credential)) => credential,
        _ => {
            return RenewOutcome::Failed {
                error: "库存账号数据损坏".to_string(),
                invalid: true,
            };
        }
    };
    match manager.refresh_detached_credential(credential).await {
        Err(err) if refresh_deferred_locally(&err) => RenewOutcome::Deferred,
        Ok(refreshed) => match credential_json(&refreshed) {
            Ok(data) => {
                let (_, _, hash) = secret_hashes(&refreshed);
                RenewOutcome::Refreshed {
                    data,
                    refresh_token_hash: hash,
                }
            }
            Err(err) => RenewOutcome::Failed {
                error: err.to_string(),
                invalid: false,
            },
        },
        Err(err) => {
            let invalid = is_invalid_grant(&err);
            RenewOutcome::Failed {
                error: refresh_error_message(&err, invalid),
                invalid,
            }
        }
    }
}

fn refresh_error_message(err: &anyhow::Error, invalid: bool) -> String {
    if invalid {
        "refreshToken 已失效（invalid_grant），已停止续期".to_string()
    } else {
        format!("续期失败: {err}")
    }
}

struct PoolLookup {
    accounts: std::collections::HashMap<u64, (bool, Option<String>, Option<String>)>,
    hashes: HashSet<String>,
    proxy_names: std::collections::HashMap<u64, String>,
}

impl PoolLookup {
    fn link(&self, credential_id: u64) -> InventoryPoolLink {
        match self.accounts.get(&credential_id) {
            Some((disabled, reason, subscription)) => InventoryPoolLink {
                credential_id,
                exists: true,
                disabled: *disabled,
                disabled_reason: reason.clone(),
                subscription_title: subscription.clone(),
            },
            None => InventoryPoolLink {
                credential_id,
                exists: false,
                disabled: true,
                disabled_reason: None,
                subscription_title: None,
            },
        }
    }
}

fn duplicate_reason(
    pool: &PoolLookup,
    secret_hash: Option<&str>,
    seen_in_batch: &mut HashSet<String>,
) -> Option<String> {
    if secret_hash.is_some_and(|hash| pool.hashes.contains(hash)) {
        return Some("该账号已在账号池使用，不能再放入库存".to_string());
    }
    if let Some(key) = secret_hash
        && !seen_in_batch.insert(key.to_string())
    {
        return Some("与本次导入中前面的账号重复".to_string());
    }
    None
}

fn apply_inventory_defaults(
    request: &mut AddCredentialRequest,
    defaults: &InventoryImportDefaults,
    round_robin: Option<u64>,
) {
    let blank = |value: &Option<String>| value.as_deref().is_none_or(|v| v.trim().is_empty());
    if blank(&request.auth_region) && blank(&request.region) {
        request.auth_region = defaults
            .auth_region
            .clone()
            .filter(|v| !v.trim().is_empty());
    }
    if blank(&request.api_region) {
        request.api_region = defaults.api_region.clone().filter(|v| !v.trim().is_empty());
    }
    let has_own_proxy = request.proxy_resource_id.is_some() || !blank(&request.proxy_url);
    if !has_own_proxy {
        if let Some(resource_id) = round_robin.or(defaults.proxy_resource_id) {
            request.proxy_resource_id = Some(resource_id);
        } else if !blank(&defaults.proxy_url) {
            request.proxy_url = defaults.proxy_url.clone();
            request.proxy_username = defaults.proxy_username.clone();
            request.proxy_password = defaults.proxy_password.clone();
        }
    }
}

fn mask_proxy_url(url: &str) -> String {
    match url
        .split_once("://")
        .and_then(|(scheme, rest)| rest.rsplit_once('@').map(|(_, host)| (scheme, host)))
    {
        Some((scheme, host)) => format!("{scheme}://***@{host}"),
        None => url.to_string(),
    }
}

/// Tells a field set to `null` apart from a missing one (`#[serde(default)]` covers missing).
fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn dedup(ids: Vec<u64>) -> Vec<u64> {
    let mut seen = HashSet::new();
    ids.into_iter().filter(|id| seen.insert(*id)).collect()
}

pub(super) mod http {
    use axum::{
        Json,
        body::Body,
        extract::{Path, Query, State},
        http::{StatusCode, header},
        response::{IntoResponse, Response},
    };

    use super::{
        InventoryDeleteGroupRequest, InventoryExportQuery, InventoryIdsQuery, InventoryIdsRequest,
        InventoryImportRequest, InventoryListQuery, InventoryProxyRequest, InventoryPushRequest,
        InventoryRenameGroupRequest, InventorySetGroupRequest, InventoryUpdateRequest,
        MoveToInventoryRequest,
    };
    use crate::admin::error::AdminServiceError;
    use crate::admin::middleware::AdminState;
    use crate::admin::types::TestCredentialRequest;

    #[derive(Default, serde::Deserialize)]
    pub struct ProgressQuery {
        #[serde(default)]
        progress: bool,
    }

    fn progress_response<F, Fut, T>(run: F) -> Response
    where
        F: FnOnce(tokio::sync::mpsc::UnboundedSender<serde_json::Value>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, AdminServiceError>> + Send + 'static,
        T: serde::Serialize + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let outcome = run(sender.clone()).await;
            let event = match outcome {
                Ok(result) => serde_json::json!({ "type": "result", "result": result }),
                Err(error) => serde_json::json!({ "type": "error", "message": error.to_string() }),
            };
            let _ = sender.send(event);
        });
        let stream = futures::stream::unfold(receiver, |mut receiver| async move {
            let line =
                match tokio::time::timeout(std::time::Duration::from_secs(10), receiver.recv())
                    .await
                {
                    Ok(Some(event)) => format!("{}\n", event),
                    Ok(None) => return None,
                    Err(_) => "\n".to_string(),
                };
            Some((Ok::<_, std::convert::Infallible>(line), receiver))
        });
        Response::builder()
            .header(header::CONTENT_TYPE, "application/x-ndjson")
            .header(header::CACHE_CONTROL, "no-cache, no-transform")
            .header("x-accel-buffering", "no")
            .body(Body::from_stream(stream))
            .expect("valid inventory progress response")
    }

    fn report_progress(
        sender: &tokio::sync::mpsc::UnboundedSender<serde_json::Value>,
        progress: super::InventoryProgress,
    ) {
        let _ = sender.send(serde_json::json!({ "type": "progress", "progress": progress }));
    }

    fn respond<T: serde::Serialize>(result: Result<T, AdminServiceError>) -> Response {
        match result {
            Ok(value) => Json(value).into_response(),
            Err(err) => (err.status_code(), Json(err.into_response())).into_response(),
        }
    }

    /// GET /api/admin/inventory
    pub async fn list(
        State(state): State<AdminState>,
        Query(query): Query<InventoryListQuery>,
    ) -> Response {
        respond(state.service.list_inventory(query))
    }

    /// GET /api/admin/inventory/ids
    pub async fn ids(
        State(state): State<AdminState>,
        Query(query): Query<InventoryIdsQuery>,
    ) -> Response {
        respond(state.service.inventory_ids(query))
    }

    /// POST /api/admin/inventory/import
    pub async fn import(
        State(state): State<AdminState>,
        Query(query): Query<ProgressQuery>,
        Json(payload): Json<InventoryImportRequest>,
    ) -> Response {
        if query.progress {
            return progress_response(move |sender| async move {
                state
                    .service
                    .import_inventory_with_progress(payload, move |progress| {
                        report_progress(&sender, progress)
                    })
                    .await
            });
        }
        respond(state.service.import_inventory(payload).await)
    }

    /// POST /api/admin/inventory/check
    pub async fn check(
        State(state): State<AdminState>,
        Json(payload): Json<InventoryIdsRequest>,
    ) -> Response {
        respond(state.service.check_inventory(payload).await)
    }

    /// POST /api/admin/inventory/{id}/test
    pub async fn test(
        State(state): State<AdminState>,
        Path(id): Path<u64>,
        Json(payload): Json<TestCredentialRequest>,
    ) -> Response {
        respond(state.service.test_inventory(id, payload).await)
    }

    /// POST /api/admin/inventory/proxy
    pub async fn proxy(
        State(state): State<AdminState>,
        Json(payload): Json<InventoryProxyRequest>,
    ) -> Response {
        respond(state.service.set_inventory_proxy(payload))
    }

    /// POST /api/admin/inventory/push
    pub async fn push(
        State(state): State<AdminState>,
        Query(query): Query<ProgressQuery>,
        Json(payload): Json<InventoryPushRequest>,
    ) -> Response {
        if query.progress {
            return progress_response(move |sender| async move {
                state
                    .service
                    .push_inventory_with_progress(payload, move |progress| {
                        report_progress(&sender, progress)
                    })
                    .await
            });
        }
        respond(state.service.push_inventory(payload).await)
    }

    /// POST /api/admin/inventory/delete
    pub async fn delete(
        State(state): State<AdminState>,
        Json(payload): Json<InventoryIdsRequest>,
    ) -> Response {
        respond(state.service.delete_inventory(payload))
    }

    /// PUT /api/admin/inventory/{id}
    pub async fn update(
        State(state): State<AdminState>,
        Path(id): Path<u64>,
        Json(payload): Json<InventoryUpdateRequest>,
    ) -> Response {
        respond(state.service.update_inventory(id, payload))
    }

    /// GET /api/admin/inventory/groups
    pub async fn groups(State(state): State<AdminState>) -> Response {
        respond(state.service.inventory_groups())
    }

    /// POST /api/admin/inventory/group
    pub async fn set_group(
        State(state): State<AdminState>,
        Json(payload): Json<InventorySetGroupRequest>,
    ) -> Response {
        respond(state.service.set_inventory_group(payload))
    }

    /// POST /api/admin/inventory/groups/rename
    pub async fn rename_group(
        State(state): State<AdminState>,
        Json(payload): Json<InventoryRenameGroupRequest>,
    ) -> Response {
        respond(state.service.rename_inventory_group(payload))
    }

    /// POST /api/admin/inventory/groups/delete
    pub async fn delete_group(
        State(state): State<AdminState>,
        Json(payload): Json<InventoryDeleteGroupRequest>,
    ) -> Response {
        respond(state.service.delete_inventory_group(payload))
    }

    /// GET /api/admin/inventory/export
    pub async fn export(
        State(state): State<AdminState>,
        Query(query): Query<InventoryExportQuery>,
    ) -> Response {
        match state.service.export_inventory(query) {
            Ok((body, filename, count, skipped)) => {
                let content_type = if filename.ends_with(".jsonl") {
                    "application/x-ndjson; charset=utf-8"
                } else {
                    "application/json; charset=utf-8"
                };
                // Same headers as the pool export: the body carries secrets.
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CACHE_CONTROL, "no-store, private")
                    .header(header::PRAGMA, "no-cache")
                    .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                    .header(header::CONTENT_TYPE, content_type)
                    .header(
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{filename}\""),
                    )
                    .header("x-inventory-count", count)
                    .header("x-inventory-skipped", skipped)
                    .body(Body::from(body))
                    .expect("valid inventory export response")
            }
            Err(err) => (err.status_code(), Json(err.into_response())).into_response(),
        }
    }

    /// POST /api/admin/credentials/move-to-inventory/preview
    pub async fn move_preview(
        State(state): State<AdminState>,
        Json(payload): Json<MoveToInventoryRequest>,
    ) -> Response {
        respond(state.service.preview_move_to_inventory(payload))
    }

    /// POST /api/admin/credentials/move-to-inventory
    pub async fn move_from_pool(
        State(state): State<AdminState>,
        Query(query): Query<ProgressQuery>,
        Json(payload): Json<MoveToInventoryRequest>,
    ) -> Response {
        if query.progress {
            return progress_response(move |sender| async move {
                state
                    .service
                    .move_to_inventory_with_progress(payload, move |progress| {
                        report_progress(&sender, progress)
                    })
                    .await
            });
        }
        respond(state.service.move_to_inventory(payload).await)
    }
    #[cfg(test)]
    mod progress_tests {
        use super::*;
        use futures::StreamExt;

        #[tokio::test]
        async fn push_ndjson_reports_progress_before_the_operation_finishes() {
            let (finish, gate) = tokio::sync::oneshot::channel();
            let response = progress_response(move |sender| async move {
                report_progress(&sender, super::super::push_progress(&[], 1, Some(1)));
                gate.await.expect("release pending push");
                let items = vec![super::super::InventoryActionItem {
                    id: 1,
                    ok: true,
                    credential_id: Some(7),
                    message: None,
                    deferred: false,
                }];
                report_progress(&sender, super::super::push_progress(&items, 1, Some(1)));
                report_progress(&sender, super::super::push_progress(&items, 1, None));
                Ok::<_, AdminServiceError>(super::super::InventoryActionResponse::from_items(items))
            });
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/x-ndjson"
            );
            assert_eq!(response.headers()["x-accel-buffering"], "no");
            let mut stream = response.into_body().into_data_stream();
            let first = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let event: serde_json::Value = serde_json::from_slice(&first).unwrap();
            assert_eq!(event["type"], "progress");
            assert_eq!(event["progress"]["phase"], "pushing");
            assert_eq!(event["progress"]["completed"], 0);
            finish.send(()).unwrap();
            let mut events = Vec::new();
            while let Some(chunk) = stream.next().await {
                events.push(serde_json::from_slice::<serde_json::Value>(&chunk.unwrap()).unwrap());
            }
            assert_eq!(events.len(), 3);
            assert_eq!(events[0]["progress"]["completed"], 1);
            assert_eq!(
                events[1]["progress"]["currentIndex"],
                serde_json::Value::Null
            );
            assert_eq!(events[2]["type"], "result");
            assert_eq!(events[2]["result"]["succeeded"], 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_push_defaults_to_serial_and_accepts_proxy_parallel_option() {
        let serial: InventoryPushRequest = serde_json::from_value(json!({"ids": [1, 2]})).unwrap();
        assert!(!serial.parallel_by_proxy);
        let parallel: InventoryPushRequest =
            serde_json::from_value(json!({"ids": [1, 2], "parallelByProxy": true})).unwrap();
        assert!(parallel.parallel_by_proxy);
    }

    #[test]
    fn equivalent_proxy_addresses_and_credentials_share_the_same_lane() {
        use crate::http_client::ProxyConfig;
        let inline = ProxyConfig::new("http://user:password@proxy.example:8080");
        let resource = ProxyConfig::new("http://proxy.example:8080/").with_auth("other", "secret");
        assert_eq!(
            push_proxy_key(Some(&inline)),
            push_proxy_key(Some(&resource))
        );
        let one = push_proxy_lane(&push_proxy_key(Some(&inline)));
        let two = push_proxy_lane(&push_proxy_key(Some(&resource)));
        assert!(Arc::ptr_eq(&one, &two));
        assert!(!Arc::ptr_eq(&one, &push_proxy_lane("direct")));
        assert_eq!(push_proxy_key(None), "direct");
    }

    fn credential(email: Option<&str>, refresh: Option<&str>) -> KiroCredentials {
        KiroCredentials {
            auth_method: Some("social".to_string()),
            email: email.map(str::to_string),
            refresh_token: refresh.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn move_scope_includes_enabled_selections_without_widening_the_all_disabled_action() {
        let selected = HashSet::from([1, 2]);
        assert!(move_in_scope(1, false, Some(&selected)));
        assert!(move_in_scope(2, true, Some(&selected)));
        assert!(!move_in_scope(3, true, Some(&selected)));
        assert!(!move_in_scope(1, false, None));
        assert!(move_in_scope(2, true, None));
    }

    #[test]
    fn push_progress_tracks_each_account_and_keeps_deferred_separate() {
        let item = |ok, deferred| InventoryActionItem {
            id: 1,
            ok,
            credential_id: None,
            message: None,
            deferred,
        };
        let start = push_progress(&[], 3, Some(1));
        assert_eq!(
            (start.completed, start.current_index, start.phase),
            (0, Some(1), "pushing")
        );
        let progress = push_progress(
            &[item(true, false), item(false, true), item(false, false)],
            3,
            Some(3),
        );
        assert_eq!(
            (
                progress.total,
                progress.completed,
                progress.success,
                progress.skipped,
                progress.failed
            ),
            (3, 3, 1, 1, 1)
        );
        assert_eq!(push_progress(&[], 0, None).phase, "pushing");
    }

    #[test]
    fn import_progress_keeps_success_skips_and_failures_separate() {
        let item = |ok, skipped| InventoryImportItem {
            index: 1,
            ok,
            skipped,
            inventory_id: None,
            email: None,
            message: None,
        };
        let progress = import_progress(
            &[item(true, false), item(false, true), item(false, false)],
            5,
            Some(4),
        );
        assert_eq!(
            (
                progress.total,
                progress.completed,
                progress.success,
                progress.skipped,
                progress.failed,
                progress.current_index
            ),
            (5, 3, 1, 1, 1, Some(4))
        );
    }

    #[test]
    fn move_preview_keeps_distinct_secrets_with_the_same_email_and_profile() {
        let account = |id: u64, provider: Option<&str>, refresh: &str| KiroCredentials {
            id: Some(id),
            provider: provider.map(str::to_string),
            profile_arn: Some("shared-profile".to_string()),
            ..credential(Some("same@example.com"), Some(refresh))
        };
        let held_account = account(1, Some("Google"), "rt-held");
        let mut held = HeldMoveKeys::default();
        held.refresh_token_hashes
            .extend(secret_hashes(&held_account).2);
        held.pushed_credential_ids.insert(7);
        let accounts = [
            account(2, Some("Github"), "rt-2"),
            account(3, Some("Google"), "rt-3"),
            account(4, None, "rt-4"),
            account(5, None, "rt-4"),
            account(7, None, "rt-7"),
            account(8, None, "rt-held"),
        ];
        assert_eq!(
            move_duplicates(accounts.iter(), &mut held),
            HashSet::from([5, 7, 8])
        );
    }

    #[test]
    fn move_preview_rejects_reused_api_keys_but_keeps_distinct_keys() {
        let account = |id: u64, key: &str| KiroCredentials {
            id: Some(id),
            auth_method: Some("api_key".to_string()),
            email: Some("same@example.com".to_string()),
            kiro_api_key: Some(key.to_string()),
            ..Default::default()
        };
        let accounts = [
            account(1, "key-a"),
            account(2, "key-b"),
            account(3, "key-a"),
        ];
        assert_eq!(
            move_duplicates(accounts.iter(), &mut HeldMoveKeys::default()),
            HashSet::from([3])
        );
    }

    fn proxy_request(mode: &str) -> InventoryProxyRequest {
        InventoryProxyRequest {
            ids: vec![1, 2, 3],
            mode: mode.to_string(),
            proxy_resource_id: None,
            proxy_resource_ids: Vec::new(),
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
        }
    }

    #[test]
    fn proxy_plans_validate_and_rotate() {
        assert_eq!(
            ProxyPlan::parse(&proxy_request("none")),
            Ok(ProxyPlan::None)
        );
        assert_eq!(ProxyPlan::None.patch(0), json!({}));
        assert!(ProxyPlan::parse(&proxy_request("single")).is_err());
        assert!(ProxyPlan::parse(&proxy_request("round_robin")).is_err());
        assert!(ProxyPlan::parse(&proxy_request("direct_url")).is_err());
        assert!(ProxyPlan::parse(&proxy_request("socks")).is_err());

        let single = ProxyPlan::parse(&InventoryProxyRequest {
            proxy_resource_id: Some(7),
            ..proxy_request("single")
        })
        .unwrap();
        assert_eq!(single.patch(2), json!({"proxyResourceId": 7}));

        let rotation = ProxyPlan::parse(&InventoryProxyRequest {
            proxy_resource_ids: vec![4, 5, 4],
            ..proxy_request("round_robin")
        })
        .unwrap();
        assert_eq!(rotation, ProxyPlan::Resources(vec![4, 5]));
        let assigned: Vec<_> = (0..3).map(|index| rotation.patch(index)).collect();
        assert_eq!(
            assigned,
            vec![
                json!({"proxyResourceId": 4}),
                json!({"proxyResourceId": 5}),
                json!({"proxyResourceId": 4}),
            ]
        );

        let direct = ProxyPlan::parse(&InventoryProxyRequest {
            proxy_url: Some(" http://proxy.example:8080 ".to_string()),
            proxy_username: Some("user".to_string()),
            proxy_password: Some("  ".to_string()),
            ..proxy_request("direct_url")
        })
        .unwrap();
        assert_eq!(
            direct.patch(0),
            json!({"proxyUrl": "http://proxy.example:8080", "proxyUsername": "user"})
        );
    }

    #[test]
    fn data_edits_drop_keys_before_setting_them() {
        let mut edit = DataEdit::default();
        edit.set_or_remove("authRegion", "");
        edit.set_or_remove("apiRegion", "eu-west-1");
        edit.remove(&DIRECT_PROXY_KEYS);
        edit.set("proxyResourceId", json!(3));
        edit.remove(&["proxyResourceId"]);
        assert_eq!(
            edit.remove,
            vec![
                "authRegion",
                "apiRegion",
                "proxyUrl",
                "proxyUsername",
                "proxyPassword",
                "proxyResourceId"
            ]
        );
        assert_eq!(
            serde_json::Value::Object(edit.patch),
            json!({"apiRegion": "eu-west-1"}),
            "a key removed after being set stays removed"
        );
    }

    #[test]
    fn auth_refusals_are_worth_one_refresh() {
        assert!(looks_like_auth_error("upstream returned 403 Forbidden"));
        assert!(looks_like_auth_error(
            "The bearer token included in the request is invalid token"
        ));
        assert!(looks_like_auth_error("token expired"));
        assert!(!looks_like_auth_error(
            "error sending request: connection refused"
        ));
        assert!(!looks_like_auth_error("429 Too Many Requests"));
    }

    #[test]
    fn row_failures_map_to_deferred_items_and_test_outcomes() {
        let item = RowFailure::Limited.item(5);
        assert!(item.deferred && !item.ok);
        assert!(RowFailure::Busy.item(5).deferred);
        assert!(!RowFailure::Failed("x".to_string()).item(5).deferred);
        let response = InventoryActionResponse::from_items(vec![
            RowFailure::Limited.item(1),
            RowFailure::Invalid("bad".to_string()).item(2),
            InventoryActionItem {
                id: 3,
                ok: true,
                credential_id: None,
                message: None,
                deferred: false,
            },
        ]);
        assert_eq!(
            (response.succeeded, response.failed, response.deferred),
            (1, 1, 1)
        );
        let base = InventoryTestResponse {
            id: 1,
            outcome: "success",
            stage: None,
            model: "m".to_string(),
            model_id: "m".to_string(),
            response: None,
            refreshed: false,
            duration_ms: 0,
            message: None,
        };
        let invalid =
            RowFailure::Invalid("rejected".to_string()).test_response(base.clone(), "refresh");
        assert_eq!(
            (invalid.outcome, invalid.stage),
            ("invalid", Some("refresh"))
        );
        assert_eq!(
            RowFailure::Busy.test_response(base, "refresh").outcome,
            "deferred"
        );
    }

    #[test]
    fn the_quota_summary_folds_titles_into_the_account_page_tiers() {
        let titles = vec![
            InventoryTitleSummary {
                title: "KIRO PRO".to_string(),
                accounts: 2,
                remaining: 30.0,
                usage_limit: 200.0,
                ..InventoryTitleSummary::default()
            },
            InventoryTitleSummary {
                title: "Kiro Pro".to_string(),
                accounts: 1,
                remaining: 10.0,
                usage_limit: 100.0,
                ..InventoryTitleSummary::default()
            },
            InventoryTitleSummary {
                title: String::new(),
                accounts: 4,
                unchecked: 4,
                ..InventoryTitleSummary::default()
            },
        ];
        let summary = summarize(&titles, vec!["social".to_string()]);
        assert_eq!(
            (
                summary.accounts,
                summary.unchecked,
                summary.remaining,
                summary.usage_limit
            ),
            (7, 4, 40.0, 300.0)
        );
        assert_eq!(
            summary.by_subscription,
            vec![
                InventorySubscriptionSummary {
                    key: "unknown".to_string(),
                    accounts: 4,
                    remaining: 0.0,
                },
                InventorySubscriptionSummary {
                    key: "pro".to_string(),
                    accounts: 3,
                    remaining: 40.0,
                },
            ]
        );
        let all = || {
            vec![
                "KIRO PRO".to_string(),
                "KIRO FREE".to_string(),
                String::new(),
            ]
        };
        assert_eq!(titles_of_tier(all(), "pro"), vec!["KIRO PRO"]);
        assert_eq!(titles_of_tier(all(), "unknown"), vec![""]);
        assert!(titles_of_tier(all(), "power").is_empty());
    }

    #[test]
    fn imports_only_reject_secrets_in_the_pool_or_already_accepted_in_the_batch() {
        let pool = PoolLookup {
            accounts: Default::default(),
            hashes: HashSet::from(["h-pool".to_string()]),
            proxy_names: Default::default(),
        };
        let mut seen = HashSet::new();
        assert!(
            duplicate_reason(&pool, Some("h-pool"), &mut seen)
                .unwrap()
                .contains("账号池")
        );
        assert!(duplicate_reason(&pool, Some("h-new"), &mut seen).is_none());
        assert!(duplicate_reason(&pool, Some("h-other"), &mut seen).is_none());
        assert!(
            duplicate_reason(&pool, Some("h-new"), &mut seen)
                .unwrap()
                .contains("本次导入")
        );
    }

    #[test]
    fn inventory_defaults_keep_the_accounts_own_proxy_and_region() {
        let defaults = InventoryImportDefaults {
            auth_region: Some("eu-central-1".to_string()),
            api_region: Some("us-east-1".to_string()),
            proxy_resource_id: Some(7),
            ..Default::default()
        };
        let mut own: AddCredentialRequest = serde_json::from_value(json!({
            "refreshToken": "rt", "authRegion": "us-west-2", "proxyUrl": "socks5h://u:p@host:1"
        }))
        .unwrap();
        apply_inventory_defaults(&mut own, &defaults, None);
        assert_eq!(own.auth_region.as_deref(), Some("us-west-2"));
        assert_eq!(own.api_region.as_deref(), Some("us-east-1"));
        assert_eq!(own.proxy_resource_id, None);

        let mut bare: AddCredentialRequest =
            serde_json::from_value(json!({ "refreshToken": "rt" })).unwrap();
        apply_inventory_defaults(&mut bare, &defaults, Some(9));
        assert_eq!(bare.auth_region.as_deref(), Some("eu-central-1"));
        assert_eq!(bare.proxy_resource_id, Some(9));
    }

    #[test]
    fn proxy_unbind_is_distinct_from_missing() {
        let unbind: InventoryUpdateRequest =
            serde_json::from_value(json!({ "proxyResourceId": null })).unwrap();
        assert_eq!(unbind.proxy_resource_id, Some(None));
        let missing: InventoryUpdateRequest =
            serde_json::from_value(json!({ "note": "x" })).unwrap();
        assert_eq!(missing.proxy_resource_id, None);
        let bind: InventoryUpdateRequest =
            serde_json::from_value(json!({ "proxyResourceId": 4 })).unwrap();
        assert_eq!(bind.proxy_resource_id, Some(Some(4)));
    }

    #[test]
    fn proxy_credentials_are_masked() {
        assert_eq!(
            mask_proxy_url("socks5h://user:pass@1.2.3.4:1080"),
            "socks5h://***@1.2.3.4:1080"
        );
        assert_eq!(mask_proxy_url("http://1.2.3.4:8080"), "http://1.2.3.4:8080");
    }

    fn pool_credential() -> KiroCredentials {
        KiroCredentials {
            id: Some(12),
            auth_method: Some("social".to_string()),
            email: Some("pool@example.com".to_string()),
            refresh_token: Some("rt-pool".to_string()),
            machine_id: Some("machine-1".to_string()),
            priority: 3,
            fast: 1,
            max_concurrent_requests: Some(4),
            rpm: Some(30),
            supported_models: vec!["claude-sonnet-4-5".to_string()],
            proxy_url: Some("socks5h://u:p@host:1".to_string()),
            proxy_username: Some("u".to_string()),
            proxy_password: Some("p".to_string()),
            proxy_resource_id: Some(7),
            disabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn moved_accounts_drop_scheduling_and_by_default_the_proxy() {
        let mut moved = pool_credential();
        prepare_moved_credential(&mut moved, false);
        assert_eq!(moved.id, None);
        assert!(!moved.disabled);
        assert_eq!((moved.priority, moved.fast), (0, 0));
        assert_eq!(moved.max_concurrent_requests, None);
        assert_eq!(moved.rpm, None);
        assert!(moved.supported_models.is_empty());
        assert_eq!(moved.proxy_url, None);
        assert_eq!(moved.proxy_username, None);
        assert_eq!(moved.proxy_password, None);
        assert_eq!(moved.proxy_resource_id, None);
        // The login and the device fingerprint stay.
        assert_eq!(moved.refresh_token.as_deref(), Some("rt-pool"));
        assert_eq!(moved.machine_id.as_deref(), Some("machine-1"));
        assert!(credential_json(&moved).unwrap().get("id").is_none());

        let mut kept = pool_credential();
        prepare_moved_credential(&mut kept, true);
        assert_eq!(kept.proxy_resource_id, Some(7));
        assert_eq!(kept.proxy_url.as_deref(), Some("socks5h://u:p@host:1"));
        assert_eq!(kept.priority, 0);
    }

    #[test]
    fn group_names_are_normalized_and_bounded() {
        assert_eq!(normalize_group_name(None).unwrap(), None);
        assert_eq!(normalize_group_name(Some("   ")).unwrap(), None);
        assert_eq!(
            normalize_group_name(Some("  月底   恢复 "))
                .unwrap()
                .as_deref(),
            Some("月底 恢复")
        );
        assert!(normalize_group_name(Some(UNGROUPED_FILTER)).is_err());
        let long = "分".repeat(MAX_GROUP_NAME_CHARS + 1);
        assert!(normalize_group_name(Some(&long)).is_err());
        assert!(required_group_name(" ").is_err());
    }

    #[test]
    fn the_pool_quota_snapshot_becomes_an_inventory_balance() {
        let info: CredentialAccountInfo = serde_json::from_value(json!({
            "subscriptionTitle": "KIRO PRO",
            "currentUsage": 1000.0,
            "usageLimit": 1000.0,
            "remaining": 0.0,
            "usagePercentage": 100.0,
            "nextResetAt": 1800000000.0,
            "checkedAt": "2026-11-18T08:00:00Z",
            "meteredSinceCheck": 3.0,
            "estimatedRemaining": 0.0
        }))
        .unwrap();
        let (value, at) = account_info_snapshot(12, &info).unwrap();
        assert!(value.get("meteredSinceCheck").is_none());
        let balance: BalanceResponse = serde_json::from_value(value).unwrap();
        assert_eq!(balance.id, 12);
        assert_eq!(balance.subscription_title.as_deref(), Some("KIRO PRO"));
        assert_eq!(balance.usage_limit, 1000.0);
        assert_eq!(at.unwrap().to_rfc3339(), "2026-11-18T08:00:00+00:00");
    }

    #[test]
    fn export_id_lists_accept_hashes_and_reject_garbage() {
        assert_eq!(parse_id_list(None).unwrap(), Vec::<u64>::new());
        assert_eq!(parse_id_list(Some("3, #5,3,")).unwrap(), vec![3, 5]);
        assert!(parse_id_list(Some("3,x")).is_err());
    }

    #[test]
    fn move_requests_default_to_excluding_abnormal_and_dropping_the_proxy() {
        let req: MoveToInventoryRequest = serde_json::from_value(json!({})).unwrap();
        assert!(req.exclude_abnormal);
        assert!(!req.keep_proxy);
        assert!(!req.check);
        assert!(req.ids.is_empty());
        assert_eq!(req.group, None);
    }

    #[test]
    fn only_quota_manual_and_unknown_reasons_are_suggested() {
        assert!(reason_suggested(None));
        assert!(reason_suggested(Some("QuotaExceeded")));
        assert!(reason_suggested(Some("Manual")));
        for reason in [
            "InvalidRefreshToken",
            "TooManyRefreshFailures",
            "TooManyFailures",
            "AccountSuspended",
            "AccountLocked",
            "TemporarilySuspended",
            "InvalidConfig",
        ] {
            assert!(!reason_suggested(Some(reason)), "{reason}");
        }
    }

    #[test]
    fn a_push_restores_the_accounts_own_scheduling_settings() {
        let origin = OriginSnapshot {
            credential_id: 12,
            priority: 3,
            fast: 1,
            rpm: Some(30),
            max_concurrent_requests: Some(4),
            supported_models: vec!["claude-sonnet-4-5".to_string()],
            tags: vec!["vip".to_string()],
            moved_at: Some(Utc::now()),
            ..OriginSnapshot::default()
        };
        let mut request: AddCredentialRequest =
            serde_json::from_value(json!({ "refreshToken": "rt" })).unwrap();
        origin.restore_settings(&mut request);
        assert_eq!((request.priority, request.fast), (3, 1));
        assert_eq!(request.rpm, Some(30));
        assert_eq!(request.max_concurrent_requests, Some(4));
        assert_eq!(
            request.supported_models,
            vec!["claude-sonnet-4-5".to_string()]
        );
        assert_eq!(request.tags, vec!["vip".to_string()]);
    }

    #[test]
    fn a_restored_push_keeps_default_settings_over_the_push_defaults() {
        // Priority 0, no fast level, RPM and concurrency following the global settings: what
        // most pool accounts have. The push defaults must not replace them.
        let origin = OriginSnapshot {
            credential_id: 12,
            moved_at: Some(Utc::now()),
            ..OriginSnapshot::default()
        };
        let defaults: BatchCredentialImportDefaults = serde_json::from_value(json!({
            "priority": 99,
            "fast": 5,
            "rpm": 50,
            "maxConcurrentRequests": 2,
            "supportedModels": ["claude-haiku-4-5"],
            "tags": ["imported"],
        }))
        .unwrap();
        let request: AddCredentialRequest =
            serde_json::from_value(json!({ "refreshToken": "rt" })).unwrap();
        let mut request =
            super::super::service::apply_batch_import_defaults_public(request, &defaults, None);
        assert_eq!(request.priority, 99, "the defaults apply first");
        origin.restore_settings(&mut request);
        assert_eq!((request.priority, request.fast), (0, 0));
        assert_eq!(request.rpm, None);
        assert_eq!(request.max_concurrent_requests, None);
        assert!(request.supported_models.is_empty());
        assert!(request.tags.is_empty());

        // A row without a recorded snapshot keeps the push defaults.
        let mut bare = request.clone();
        bare.priority = 99;
        OriginSnapshot {
            credential_id: 12,
            ..OriginSnapshot::default()
        }
        .restore_settings(&mut bare);
        assert_eq!(bare.priority, 99);
    }

    #[test]
    fn rows_without_a_snapshot_still_name_their_pool_account() {
        let row = |origin_credential_id, origin_snapshot| InventoryRow {
            id: 1,
            status: STATUS_STORED.to_string(),
            auth_kind: "social".to_string(),
            refresh_token_hash: None,
            api_key_hash: None,
            identity_key: None,
            email: None,
            data: None,
            source: None,
            note: None,
            account_info: None,
            last_check_at: None,
            last_check_error: None,
            last_refresh_at: None,
            last_refresh_error: None,
            refresh_failure_count: 0,
            pushed_credential_id: None,
            pushed_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            group_name: None,
            origin_credential_id,
            origin_reason: Some("QuotaExceeded".to_string()),
            origin_snapshot,
            next_renew_at: None,
        };
        assert_eq!(OriginSnapshot::of_row(&row(None, None)), None);
        let fallback = OriginSnapshot::of_row(&row(Some(9), None)).unwrap();
        assert_eq!(fallback.credential_id, 9);
        assert_eq!(fallback.disabled_reason.as_deref(), Some("QuotaExceeded"));
        let full = OriginSnapshot::of_row(&row(
            Some(9),
            Some(json!({ "credentialId": 9, "priority": 5, "healthStatus": "quota_exhausted" })),
        ))
        .unwrap();
        assert_eq!(full.priority, 5);
        assert_eq!(full.health_status.as_deref(), Some("quota_exhausted"));
        assert_eq!(full.disabled_reason.as_deref(), Some("QuotaExceeded"));
    }

    #[test]
    fn push_requests_restore_origin_settings_by_default() {
        let req: InventoryPushRequest = serde_json::from_value(json!({ "ids": [1] })).unwrap();
        assert!(req.restore_origin_settings);
        let move_req: MoveToInventoryRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(move_req.reasons, None);
    }

    #[test]
    fn only_refreshes_turned_away_locally_are_deferred() {
        let failure = |stage, kind, send_committed| {
            anyhow::Error::new(RefreshFailure::new(stage, kind, None, None, send_committed))
        };
        // The shared limiter said no before anything was sent: not the account's fault.
        assert!(refresh_deferred_locally(&failure(
            RefreshFailureStage::Coordination,
            RefreshFailureKind::RateLimited,
            false
        )));
        assert!(refresh_deferred_locally(&failure(
            RefreshFailureStage::Coordination,
            RefreshFailureKind::Coordination,
            false
        )));
        // Anything that reached the upstream counts against the account.
        assert!(!refresh_deferred_locally(&failure(
            RefreshFailureStage::ResponseStatus,
            RefreshFailureKind::RateLimited,
            true
        )));
        assert!(!refresh_deferred_locally(&failure(
            RefreshFailureStage::ResponseStatus,
            RefreshFailureKind::InvalidGrant,
            true
        )));
        assert!(!refresh_deferred_locally(&anyhow::anyhow!("network down")));
    }

    #[test]
    fn group_update_tells_clearing_from_keeping() {
        let keep: InventoryUpdateRequest = serde_json::from_value(json!({ "note": "x" })).unwrap();
        assert_eq!(keep.group, None);
        let clear: InventoryUpdateRequest =
            serde_json::from_value(json!({ "group": null })).unwrap();
        assert_eq!(clear.group, Some(None));
        let set: InventoryUpdateRequest = serde_json::from_value(json!({ "group": "甲" })).unwrap();
        assert_eq!(set.group, Some(Some("甲".to_string())));
    }
}
