//! Route scenarios: named snapshots of route definitions and per-account route rules.
//! Applying a scenario writes those values through the existing setters.
//!
//! Applying is idempotent: each item is written to its target value, so a retry of the failed
//! items converges without touching the ones that succeeded.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::error::AdminServiceError;
use super::service::{AdminService, block_on_admin_store_public};
use crate::accounts::UpdateAccountRequest;
use crate::common::contracts::platform::Platform;
use crate::config::{RouteRuleMode, normalize_route_rules};

const MAX_SCENARIO_NAME_CHARS: usize = 64;
const MAX_SCENARIO_DESCRIPTION_CHARS: usize = 500;
const MAX_SCENARIO_ACCOUNTS: usize = 5000;
const MAX_RULES_PER_POLICY: usize = 200;
const MAX_RULE_CHARS: usize = 256;

/// A route rule set: the same shape every route policy in the system uses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePolicy {
    #[serde(default)]
    pub route_mode: RouteRuleMode,
    #[serde(default)]
    pub route_rules: Vec<String>,
}

impl RoutePolicy {
    fn normalized(&self) -> Self {
        let route_rules = if self.route_mode == RouteRuleMode::AllowAll {
            Vec::new()
        } else {
            normalize_route_rules(&self.route_rules)
        };
        Self {
            route_mode: self.route_mode,
            route_rules,
        }
    }

    fn unrestricted() -> Self {
        Self::default()
    }

    fn summary(&self) -> String {
        match self.route_mode {
            RouteRuleMode::AllowAll => "不限制".to_string(),
            RouteRuleMode::AllowList => format!("仅允许 {}", self.route_rules.join(", ")),
            RouteRuleMode::DenyList => format!("禁止 {}", self.route_rules.join(", ")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRoutePolicy {
    pub id: u64,
    #[serde(flatten)]
    pub policy: RoutePolicy,
}

/// Scenario body. Accounts not listed are reset to "unrestricted" when the scenario is applied.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioContent {
    #[serde(default)]
    pub routes: crate::config::routes::RoutesConfig,
    #[serde(default)]
    pub external_accounts: Vec<AccountRoutePolicy>,
}

impl RouteScenarioContent {
    fn normalized(&self) -> Self {
        let dedup = |accounts: &[AccountRoutePolicy]| {
            let mut by_id = BTreeMap::new();
            for account in accounts {
                by_id.insert(account.id, account.policy.normalized());
            }
            by_id
                .into_iter()
                .map(|(id, policy)| AccountRoutePolicy { id, policy })
                .collect()
        };
        Self {
            routes: self.routes.clone(),
            external_accounts: dedup(&self.external_accounts),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenario {
    pub id: u64,
    pub name: String,
    pub description: Option<String>,
    pub content: RouteScenarioContent,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveRouteScenarioRequest {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub content: RouteScenarioContent,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioListResponse {
    pub scenarios: Vec<RouteScenario>,
    /// Scenario most recently applied with every item succeeding, if any.
    pub active_scenario_id: Option<u64>,
    /// Whether the current settings still equal the active scenario.
    pub active_in_sync: bool,
}

/// What a scenario can select: the configured routes and the accounts it covers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioOptions {
    pub routes: Vec<String>,
    pub external_accounts: Vec<RouteScenarioAccountOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioAccountOption {
    pub id: u64,
    pub platform: Platform,
    pub label: String,
    #[serde(flatten)]
    pub current: RoutePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteScenarioItemKind {
    Account,
    ExternalAccount,
}

/// One write the scenario implies. `id` is 0 for the two pool-wide items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioItemKey {
    pub kind: RouteScenarioItemKind,
    #[serde(default)]
    pub id: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    #[serde(flatten)]
    pub key: RouteScenarioItemKey,
    pub label: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioPreview {
    pub changes: Vec<RouteScenarioChange>,
    pub unchanged: usize,
    /// Scenario entries for accounts that no longer exist; skipped on apply.
    pub missing_accounts: Vec<RouteScenarioItemKey>,
    /// Rules that are not one of the selectable routes.
    pub unknown_routes: Vec<String>,
    /// Routes no local / external account would accept under the scenario.
    pub uncovered_external_routes: Vec<String>,
    pub uncovered_external_routes_by_platform: BTreeMap<Platform, Vec<String>>,
    pub available_external_accounts_by_platform:
        BTreeMap<Platform, Vec<RouteScenarioAccountOption>>,
    pub availability_definition: &'static str,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyRouteScenarioRequest {
    /// Only these items are written (retry of failed items). Empty applies everything.
    #[serde(default)]
    pub only: Vec<RouteScenarioItemKey>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioApplyItem {
    #[serde(flatten)]
    pub key: RouteScenarioItemKey,
    pub label: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteScenarioApplyResponse {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    /// Items already at the scenario value; nothing was written for them.
    pub skipped: usize,
    pub items: Vec<RouteScenarioApplyItem>,
}

/// Current state of every item a scenario covers.
struct RouteState {
    account_platforms: BTreeMap<u64, Platform>,
    available_account_platforms: BTreeMap<u64, Platform>,
    routes: crate::config::routes::RoutesConfig,
    external_accounts: BTreeMap<u64, (String, RoutePolicy)>,
}

struct PlannedItem {
    key: RouteScenarioItemKey,
    label: String,
    before: RoutePolicy,
    after: RoutePolicy,
    route_before: Option<crate::config::routes::RoutesConfig>,
    route_after: Option<crate::config::routes::RoutesConfig>,
}

impl PlannedItem {
    fn unchanged(&self) -> bool {
        self.before == self.after && self.route_before == self.route_after
    }
}

fn validate_policy(policy: &RoutePolicy, label: &str) -> Result<(), AdminServiceError> {
    if policy.route_rules.len() > MAX_RULES_PER_POLICY {
        return Err(AdminServiceError::InvalidCredential(format!(
            "{label} 的路由不能超过 {MAX_RULES_PER_POLICY} 条"
        )));
    }
    if policy
        .route_rules
        .iter()
        .any(|rule| rule.len() > MAX_RULE_CHARS)
    {
        return Err(AdminServiceError::InvalidCredential(format!(
            "{label} 的路由单条长度不能超过 {MAX_RULE_CHARS}"
        )));
    }
    Ok(())
}

pub(super) fn validate_request(
    req: &SaveRouteScenarioRequest,
) -> Result<(String, Option<String>, RouteScenarioContent), AdminServiceError> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(AdminServiceError::InvalidCredential(
            "场景名称不能为空".to_string(),
        ));
    }
    if name.chars().count() > MAX_SCENARIO_NAME_CHARS {
        return Err(AdminServiceError::InvalidCredential(format!(
            "场景名称不能超过 {MAX_SCENARIO_NAME_CHARS} 个字符"
        )));
    }
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if description
        .as_deref()
        .is_some_and(|value| value.chars().count() > MAX_SCENARIO_DESCRIPTION_CHARS)
    {
        return Err(AdminServiceError::InvalidCredential(format!(
            "场景说明不能超过 {MAX_SCENARIO_DESCRIPTION_CHARS} 个字符"
        )));
    }
    let content = req.content.normalized();
    if content.external_accounts.len() > MAX_SCENARIO_ACCOUNTS {
        return Err(AdminServiceError::InvalidCredential(format!(
            "单个场景最多包含 {MAX_SCENARIO_ACCOUNTS} 个账号规则"
        )));
    }
    content
        .routes
        .validate()
        .map_err(AdminServiceError::InvalidCredential)?;
    for account in &content.external_accounts {
        validate_policy(&account.policy, &format!("账号 #{}", account.id))?;
    }
    Ok((name, description, content))
}

fn scenario_from_row(row: crate::storage::postgres::RouteScenarioRow) -> RouteScenario {
    let content = serde_json::from_value::<RouteScenarioContent>(row.content)
        .unwrap_or_default()
        .normalized();
    RouteScenario {
        id: row.id,
        name: row.name,
        description: row.description,
        content,
        revision: row.revision,
        created_at: row.created_at.to_rfc3339(),
        updated_at: row.updated_at.to_rfc3339(),
    }
}

/// Whether a route policy accepts `route` (a selectable route prefix).
fn policy_accepts(policy: &RoutePolicy, route: &str) -> bool {
    crate::config::route_policy_allows(policy.route_mode, &policy.route_rules, route)
}

fn plan_items(
    content: &RouteScenarioContent,
    state: &RouteState,
) -> (Vec<PlannedItem>, Vec<RouteScenarioItemKey>) {
    let mut items = vec![PlannedItem {
        key: RouteScenarioItemKey {
            kind: RouteScenarioItemKind::Account,
            id: 0,
        },
        label: "路由定义".to_string(),
        before: Default::default(),
        after: Default::default(),
        route_before: Some(state.routes.clone()),
        route_after: Some(content.routes.clone()),
    }];
    let mut missing = Vec::new();
    for (kind, listed, current) in [(
        RouteScenarioItemKind::ExternalAccount,
        &content.external_accounts,
        &state.external_accounts,
    )] {
        let listed: BTreeMap<u64, &RoutePolicy> = listed
            .iter()
            .map(|account| (account.id, &account.policy))
            .collect();
        for id in listed.keys().filter(|id| !current.contains_key(id)) {
            missing.push(RouteScenarioItemKey { kind, id: *id });
        }
        for (id, (label, before)) in current {
            let after = listed
                .get(id)
                .map(|policy| (*policy).clone())
                .unwrap_or_else(RoutePolicy::unrestricted);
            items.push(PlannedItem {
                key: RouteScenarioItemKey { kind, id: *id },
                label: label.clone(),
                before: before.clone(),
                after,
                route_before: None,
                route_after: None,
            });
        }
    }
    (items, missing)
}

fn uncovered_routes_by_platform(
    routes: &crate::config::routes::RoutesConfig,
    items: &[PlannedItem],
    platforms: &BTreeMap<u64, Platform>,
    generate_path: &str,
) -> BTreeMap<Platform, Vec<String>> {
    Platform::ALL
        .into_iter()
        .map(|platform| {
            let uncovered = routes
                .routes
                .iter()
                .filter(|route| route.enabled_for_platform(platform))
                .filter(|route| {
                    let endpoint = format!("{}{generate_path}", route.prefix);
                    !items.iter().any(|item| {
                        item.key.kind == RouteScenarioItemKind::ExternalAccount
                            && platforms.get(&item.key.id) == Some(&platform)
                            && route.account_rule.allows_account(item.key.id)
                            && policy_accepts(&item.after, &endpoint)
                    })
                })
                .map(|route| route.prefix.clone())
                .collect();
            (platform, uncovered)
        })
        .collect()
}

fn available_accounts_by_platform(
    items: &[PlannedItem],
    available: &BTreeMap<u64, Platform>,
) -> BTreeMap<Platform, Vec<RouteScenarioAccountOption>> {
    Platform::ALL
        .into_iter()
        .map(|platform| {
            let accounts = items
                .iter()
                .filter(|item| {
                    item.key.kind == RouteScenarioItemKind::ExternalAccount
                        && available.get(&item.key.id) == Some(&platform)
                })
                .map(|item| RouteScenarioAccountOption {
                    id: item.key.id,
                    platform,
                    label: item.label.clone(),
                    current: item.after.clone(),
                })
                .collect();
            (platform, accounts)
        })
        .collect()
}

impl AdminService {
    fn route_state(&self) -> Result<RouteState, AdminServiceError> {
        let config = self.route_scenario_runtime_config();
        let pools = self.list_accounts()?;
        let account_platforms = pools.iter().map(|pool| (pool.id, pool.platform)).collect();
        let available_account_platforms = pools
            .iter()
            .filter(|pool| pool.enabled && !pool.is_auto_disabled_now())
            .map(|pool| (pool.id, pool.platform))
            .collect();
        let external_accounts = pools
            .into_iter()
            .map(|pool| {
                let label = format!("{} · {}", pool.name, pool.base_url);
                let policy = RoutePolicy {
                    route_mode: pool.route_mode,
                    route_rules: pool.route_rules,
                }
                .normalized();
                (pool.id, (label, policy))
            })
            .collect();
        Ok(RouteState {
            account_platforms,
            available_account_platforms,
            routes: config.routes,
            external_accounts,
        })
    }

    /// Selectable routes (the route policies listed on the route policy page) and the accounts
    /// a scenario covers, with their current rules.
    pub fn route_scenario_options(&self) -> Result<RouteScenarioOptions, AdminServiceError> {
        let state = self.route_state()?;
        let accounts = |accounts: BTreeMap<u64, (String, RoutePolicy)>| {
            accounts
                .into_iter()
                .map(|(id, (label, current))| RouteScenarioAccountOption {
                    id,
                    platform: state.account_platforms[&id],
                    label,
                    current,
                })
                .collect()
        };
        Ok(RouteScenarioOptions {
            routes: self.route_scenario_routes(),
            external_accounts: accounts(state.external_accounts),
        })
    }

    pub fn list_route_scenarios(&self) -> Result<RouteScenarioListResponse, AdminServiceError> {
        let store = self.route_scenario_store();
        let rows = block_on_admin_store_public(async move { store.list_route_scenarios().await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let scenarios: Vec<RouteScenario> = rows.into_iter().map(scenario_from_row).collect();
        let active_scenario_id = self.route_scenario_active_id();
        let active_in_sync = match active_scenario_id
            .and_then(|id| scenarios.iter().find(|scenario| scenario.id == id))
        {
            Some(scenario) => {
                let state = self.route_state()?;
                let (items, _) = plan_items(&scenario.content, &state);
                items.iter().all(|item| item.unchanged())
            }
            None => false,
        };
        Ok(RouteScenarioListResponse {
            scenarios,
            active_scenario_id,
            active_in_sync,
        })
    }

    fn get_route_scenario(&self, id: u64) -> Result<RouteScenario, AdminServiceError> {
        let store = self.route_scenario_store();
        let row = block_on_admin_store_public(async move { store.get_route_scenario(id).await })
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .ok_or(AdminServiceError::NotFound { id })?;
        Ok(scenario_from_row(row))
    }

    pub fn create_route_scenario(
        &self,
        req: SaveRouteScenarioRequest,
    ) -> Result<RouteScenario, AdminServiceError> {
        let (name, description, mut content) = validate_request(&req)?;
        content.routes = self.normalize_route_scenario_routes(content.routes)?;
        let value = serde_json::to_value(&content)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let store = self.route_scenario_store();
        let row = block_on_admin_store_public(async move {
            store
                .insert_route_scenario(&name, description.as_deref(), &value)
                .await
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let scenario = scenario_from_row(row);
        self.route_scenario_audit(
            "create_route_scenario",
            scenario.id,
            json!({ "name": scenario.name }),
        );
        Ok(scenario)
    }

    pub fn update_route_scenario(
        &self,
        id: u64,
        req: SaveRouteScenarioRequest,
    ) -> Result<RouteScenario, AdminServiceError> {
        let (name, description, mut content) = validate_request(&req)?;
        content.routes = self.normalize_route_scenario_routes(content.routes)?;
        let value = serde_json::to_value(&content)
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        let store = self.route_scenario_store();
        let row = block_on_admin_store_public(async move {
            store
                .update_route_scenario(id, &name, description.as_deref(), &value)
                .await
        })
        .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
        .ok_or(AdminServiceError::NotFound { id })?;
        let scenario = scenario_from_row(row);
        self.route_scenario_audit(
            "update_route_scenario",
            id,
            json!({ "name": scenario.name }),
        );
        Ok(scenario)
    }

    pub fn delete_route_scenario(&self, id: u64) -> Result<(), AdminServiceError> {
        let store = self.route_scenario_store();
        let deleted =
            block_on_admin_store_public(async move { store.delete_route_scenario(id).await })
                .map_err(|err| AdminServiceError::InternalError(err.to_string()))?;
        if !deleted {
            return Err(AdminServiceError::NotFound { id });
        }
        if self.route_scenario_active_id() == Some(id) {
            self.set_route_scenario_active_id(None);
        }
        self.route_scenario_audit("delete_route_scenario", id, json!({}));
        Ok(())
    }

    /// Current settings as scenario content, for "save current settings as a scenario".
    pub fn current_route_scenario_content(
        &self,
    ) -> Result<RouteScenarioContent, AdminServiceError> {
        let state = self.route_state()?;
        let restricted = |accounts: &BTreeMap<u64, (String, RoutePolicy)>| {
            accounts
                .iter()
                .filter(|(_, (_, policy))| policy.route_mode != RouteRuleMode::AllowAll)
                .map(|(id, (_, policy))| AccountRoutePolicy {
                    id: *id,
                    policy: policy.clone(),
                })
                .collect()
        };
        Ok(RouteScenarioContent {
            routes: state.routes.clone(),
            external_accounts: restricted(&state.external_accounts),
        })
    }

    pub fn preview_route_scenario(
        &self,
        id: u64,
    ) -> Result<RouteScenarioPreview, AdminServiceError> {
        let scenario = self.get_route_scenario(id)?;
        let state = self.route_state()?;
        let (items, missing_accounts) = plan_items(&scenario.content, &state);
        let routes = self.route_scenario_routes();
        let known: BTreeSet<&str> = routes.iter().map(String::as_str).collect();

        let mut unknown_routes = BTreeSet::new();
        for item in &items {
            for rule in &item.after.route_rules {
                if !known.contains(rule.as_str()) {
                    unknown_routes.insert(rule.clone());
                }
            }
        }

        let generate_path = crate::platform::adapter(Platform::Claude)
            .ingress()
            .ingress_routes()
            .iter()
            .find(|ingress| ingress.action == crate::platform::ingress::IngressAction::Generate)
            .map(|ingress| ingress.path)
            .ok_or_else(|| {
                AdminServiceError::InternalError("当前平台未声明生成入口".to_string())
            })?;
        let uncovered_external_routes_by_platform = uncovered_routes_by_platform(
            &scenario.content.routes,
            &items,
            &state.available_account_platforms,
            generate_path,
        );
        let uncovered_external_routes = uncovered_routes_by_platform(
            &scenario.content.routes,
            &items,
            &state.account_platforms,
            generate_path,
        )
        .get(&Platform::Claude)
        .cloned()
        .unwrap_or_default();

        let available_external_accounts_by_platform =
            available_accounts_by_platform(&items, &state.available_account_platforms);
        let mut changes = Vec::new();
        let mut unchanged = 0;
        for item in items {
            if item.unchanged() {
                unchanged += 1;
            } else {
                changes.push(RouteScenarioChange {
                    platform: state.account_platforms.get(&item.key.id).copied(),
                    key: item.key,
                    label: item.label,
                    before: item
                        .route_before
                        .as_ref()
                        .map(|routes| format!("{} 条路由", routes.routes.len()))
                        .unwrap_or_else(|| item.before.summary()),
                    after: item
                        .route_after
                        .as_ref()
                        .map(|routes| format!("{} 条路由", routes.routes.len()))
                        .unwrap_or_else(|| item.after.summary()),
                });
            }
        }
        Ok(RouteScenarioPreview {
            changes,
            unchanged,
            missing_accounts,
            unknown_routes: unknown_routes.into_iter().collect(),
            uncovered_external_routes,
            uncovered_external_routes_by_platform,
            available_external_accounts_by_platform,
            availability_definition: "enabled_and_not_auto_disabled; temporary_cooldown_and_capacity_not_evaluated",
        })
    }

    /// Writes the scenario item by item and reports every result. Items already at their target
    /// value are skipped. `only` restricts the run to the listed items (retry of failures).
    pub fn apply_route_scenario(
        &self,
        id: u64,
        req: ApplyRouteScenarioRequest,
    ) -> Result<RouteScenarioApplyResponse, AdminServiceError> {
        let scenario = self.get_route_scenario(id)?;
        let state = self.route_state()?;
        let (items, _) = plan_items(&scenario.content, &state);
        let selected: Vec<PlannedItem> = if req.only.is_empty() {
            items
        } else {
            items
                .into_iter()
                .filter(|item| req.only.contains(&item.key))
                .collect()
        };

        let total = selected.len();
        let mut results = Vec::new();
        let mut skipped = 0;
        let mut pool_update: Option<crate::config::routes::RoutesConfig> = None;
        let mut pool_items = Vec::new();
        for item in selected {
            if item.unchanged() {
                skipped += 1;
                continue;
            }
            match item.key.kind {
                RouteScenarioItemKind::Account => {
                    pool_update = item.route_after.clone();
                    pool_items.push(item);
                }
                RouteScenarioItemKind::ExternalAccount => {
                    let result = self
                        .update_account(
                            item.key.id,
                            UpdateAccountRequest {
                                route_mode: Some(item.after.route_mode),
                                route_rules: Some(item.after.route_rules.clone()),
                                ..UpdateAccountRequest::default()
                            },
                        )
                        .map(|_| ());
                    results.push(apply_item(item, result));
                }
            }
        }
        if let Some(external) = pool_update {
            let error = self
                .set_route_scenario_definitions(&external)
                .err()
                .map(|err| err.to_string());
            for item in pool_items {
                results.push(item_result(item, error.clone()));
            }
        }

        let success = results.iter().filter(|item| item.success).count();
        let failed = results.len() - success;
        // The scenario becomes the active one once every item is written: directly for a full
        // run without failures, and for a retry run when nothing is left to change.
        if failed == 0 {
            let fully_applied = req.only.is_empty()
                || self.route_state().is_ok_and(|state| {
                    plan_items(&scenario.content, &state)
                        .0
                        .iter()
                        .all(|item| item.unchanged())
                });
            if fully_applied {
                self.set_route_scenario_active_id(Some(id));
            }
        }
        self.route_scenario_audit(
            "apply_route_scenario",
            id,
            json!({ "name": scenario.name, "success": success, "failed": failed, "skipped": skipped, "retry": !req.only.is_empty() }),
        );
        Ok(RouteScenarioApplyResponse {
            total,
            success,
            failed,
            skipped,
            items: results,
        })
    }
}

fn apply_item(item: PlannedItem, result: Result<(), AdminServiceError>) -> RouteScenarioApplyItem {
    item_result(item, result.err().map(|err| err.to_string()))
}

fn item_result(item: PlannedItem, error: Option<String>) -> RouteScenarioApplyItem {
    RouteScenarioApplyItem {
        key: item.key,
        label: item.label,
        success: error.is_none(),
        error,
    }
}

// ============ HTTP handlers ============

pub(super) mod http {
    use axum::{
        Json,
        extract::{Path, State},
        response::{IntoResponse, Response},
    };

    use super::{ApplyRouteScenarioRequest, SaveRouteScenarioRequest};
    use crate::admin::error::AdminServiceError;
    use crate::admin::middleware::AdminState;
    use crate::admin::types::SuccessResponse;

    fn respond<T: serde::Serialize>(result: Result<T, AdminServiceError>) -> Response {
        match result {
            Ok(value) => Json(value).into_response(),
            Err(err) => (err.status_code(), Json(err.into_response())).into_response(),
        }
    }

    /// GET /api/admin/route-scenarios
    pub async fn list(State(state): State<AdminState>) -> Response {
        respond(state.service.list_route_scenarios())
    }

    /// GET /api/admin/route-scenarios/options
    pub async fn options(State(state): State<AdminState>) -> Response {
        respond(state.service.route_scenario_options())
    }

    /// GET /api/admin/route-scenarios/current
    pub async fn current(State(state): State<AdminState>) -> Response {
        respond(state.service.current_route_scenario_content())
    }

    /// POST /api/admin/route-scenarios
    pub async fn create(
        State(state): State<AdminState>,
        Json(payload): Json<SaveRouteScenarioRequest>,
    ) -> Response {
        respond(state.service.create_route_scenario(payload))
    }

    /// PUT /api/admin/route-scenarios/{id}
    pub async fn update(
        State(state): State<AdminState>,
        Path(id): Path<u64>,
        Json(payload): Json<SaveRouteScenarioRequest>,
    ) -> Response {
        respond(state.service.update_route_scenario(id, payload))
    }

    /// DELETE /api/admin/route-scenarios/{id}
    pub async fn delete(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
        respond(
            state
                .service
                .delete_route_scenario(id)
                .map(|()| SuccessResponse::new("路由场景已删除")),
        )
    }

    /// GET /api/admin/route-scenarios/{id}/preview
    pub async fn preview(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
        respond(state.service.preview_route_scenario(id))
    }

    /// POST /api/admin/route-scenarios/{id}/apply
    pub async fn apply(
        State(state): State<AdminState>,
        Path(id): Path<u64>,
        payload: Option<Json<ApplyRouteScenarioRequest>>,
    ) -> Response {
        let request = payload.map(|Json(request)| request).unwrap_or_default();
        respond(state.service.apply_route_scenario(id, request))
    }
}

#[cfg(test)]
mod g2_tests {
    use super::*;

    /// 库里旧形态的场景（路由带按平台入口）读出时 Gemini 入口拆到 `/gemini` 命名空间下，再保存就是新形态。
    #[test]
    fn stored_scenario_with_legacy_platform_entries_reads_as_single_platform_routes() {
        let mut stored = serde_json::to_value(RouteScenarioContent::default()).unwrap();
        for route in stored["routes"].as_array_mut().unwrap() {
            if route["prefix"] == "/cc" {
                route["platforms"] = serde_json::json!({"claude": {"enabled": true},
                    "gemini": {"enabled": true,
                        "modelRule": {"mode": "allow_list", "rules": ["gemini-x"]}}});
            }
            if route["prefix"] == "/na" {
                route["platforms"] = serde_json::json!({"claude": {"enabled": false},
                    "gemini": {"enabled": true}});
            }
        }
        let content: RouteScenarioContent = serde_json::from_value(stored.clone()).unwrap();
        let route = |prefix: &str| {
            content
                .routes
                .routes
                .iter()
                .find(|route| route.prefix == prefix)
                .unwrap_or_else(|| panic!("场景里没有路由 {prefix}"))
        };
        assert_eq!(route("/cc").platform, Platform::Claude);
        assert_eq!(route("/gemini/cc").platform, Platform::Gemini);
        assert_eq!(route("/gemini/cc").model_rule.rules, vec!["gemini-x"]);
        // 内置路由只开了 Gemini：原前缀留为停用的 Claude 路由。
        assert_eq!(route("/na").platform, Platform::Claude);
        assert!(!route("/na").enabled);
        assert_eq!(route("/gemini/na").platform, Platform::Gemini);
        assert!(route("/gemini/na").enabled);
        // 同一份旧内容每次读出的结果相同。
        let again: RouteScenarioContent = serde_json::from_value(stored).unwrap();
        assert_eq!(again, content);
        let saved = serde_json::to_value(&content).unwrap();
        assert!(
            saved["routes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|route| route.get("platforms").is_none())
        );
        let reread: RouteScenarioContent = serde_json::from_value(saved).unwrap();
        assert_eq!(reread, content);
    }

    #[test]
    fn g2_scenario_roundtrip_and_preview_coverage_use_the_route_platform_and_accounts() {
        let mut content = RouteScenarioContent::default();
        let route = content.routes.route_mut("/gemini/cc");
        route.model_rule = crate::config::routes::RouteRule {
            mode: RouteRuleMode::AllowList,
            rules: vec!["foo".into()],
        };
        let encoded = serde_json::to_value(&content).unwrap();
        assert_eq!(
            encoded["routes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|route| route["platform"] == "gemini")
                .count(),
            1
        );
        let decoded: RouteScenarioContent = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, content);
        let state = RouteState {
            account_platforms: BTreeMap::from([(1, Platform::Claude), (2, Platform::Gemini)]),
            available_account_platforms: BTreeMap::from([
                (1, Platform::Claude),
                (2, Platform::Gemini),
            ]),
            routes: content.routes.clone(),
            external_accounts: BTreeMap::from([
                (1, ("claude".into(), RoutePolicy::unrestricted())),
                (2, ("gemini".into(), RoutePolicy::unrestricted())),
            ]),
        };
        let (items, missing) = plan_items(&content, &state);
        assert!(missing.is_empty());
        let uncovered = uncovered_routes_by_platform(
            &content.routes,
            &items,
            &state.account_platforms,
            "/v1/messages",
        );
        assert!(uncovered[&Platform::Claude].is_empty());
        assert!(uncovered[&Platform::Gemini].is_empty());
        let unavailable = BTreeMap::new();
        let available_coverage =
            uncovered_routes_by_platform(&content.routes, &items, &unavailable, "/v1/messages");
        let legacy_coverage = uncovered_routes_by_platform(
            &content.routes,
            &items,
            &state.account_platforms,
            "/v1/messages",
        );
        assert!(legacy_coverage[&Platform::Claude].is_empty());
        // 一条路由只属于一个平台：Gemini 路由不会算进 Claude 的未覆盖列表，反之亦然。
        assert!(!available_coverage[&Platform::Claude].contains(&"/gemini/cc".to_string()));
        assert!(available_coverage[&Platform::Claude].contains(&"/ha".to_string()));
        assert_eq!(available_coverage[&Platform::Gemini], vec!["/gemini/cc"]);
        let claude_only = BTreeMap::from([(1, Platform::Claude)]);
        let uncovered =
            uncovered_routes_by_platform(&content.routes, &items, &claude_only, "/v1/messages");
        assert!(uncovered[&Platform::Claude].is_empty());
        assert_eq!(uncovered[&Platform::Gemini], vec!["/gemini/cc"]);
        content.routes.route_mut("/gemini/cc").enabled = false;
        let uncovered =
            uncovered_routes_by_platform(&content.routes, &items, &claude_only, "/v1/messages");
        assert!(uncovered[&Platform::Gemini].is_empty());
    }
}
