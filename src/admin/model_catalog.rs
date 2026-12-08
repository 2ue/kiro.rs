//! 模型清单的维护操作：恢复内置、清空、批量添加、删除、按号池上游同步。
//!
//! 清单同时是放行名单（见 `models/catalog.rs`），这里的每个操作都直接落库并更新内存。

use std::collections::{BTreeMap, BTreeSet, HashSet};

use axum::{
    Json,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};

use super::*;
use crate::admin::middleware::AdminState;
use crate::common::contracts::models::ModelCapabilityItem;
use crate::config::ModelMappingConfig;
use crate::models::catalog::{
    builtin_model_for_platform, builtin_models_for_platform, normalize_model_id_for_platform,
};
use crate::models::support::{AccountModelMapping, account_outbound_model};
use crate::platform::Platform;

/// 同时探测多少个账号的上游模型列表。
const ACCOUNT_PROBE_CONCURRENCY: usize = 4;
/// 预览里最多带回多少个“上游有、内置表没有”的名字。
const UPSTREAM_ONLY_PREVIEW_LIMIT: usize = 200;

fn default_listed() -> bool {
    true
}

/// 批量添加里的一项：只写模型名，或者再指定从哪个模型抄能力信息（上下限、输入类型等）。
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ModelCatalogAddItem {
    Id(String),
    #[serde(rename_all = "camelCase")]
    Detailed {
        model: String,
        #[serde(default)]
        inherit_from: Option<String>,
    },
}

impl ModelCatalogAddItem {
    fn parts(&self) -> (&str, Option<&str>) {
        match self {
            Self::Id(model) => (model, None),
            Self::Detailed {
                model,
                inherit_from,
            } => (model, inherit_from.as_deref()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogBatchAddRequest {
    #[serde(default)]
    pub platform: Platform,
    pub models: Vec<ModelCatalogAddItem>,
    /// 加入后是否在模型列表接口里列出；默认列出。
    #[serde(default = "default_listed")]
    pub listed: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogRemoveRequest {
    #[serde(default)]
    pub platform: Platform,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogAccountSyncRequest {
    #[serde(default)]
    pub platform: Platform,
    /// false：只探测并返回结果；true：把结果写进清单。
    #[serde(default)]
    pub apply: bool,
    /// 写入时用这份名单（一般是上一步预览的结果），不再重新探测；不给就现探测现写。
    #[serde(default)]
    pub models: Option<Vec<String>>,
}

/// 清单改动后的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogChangeResponse {
    pub platform: Platform,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// 批量添加时已在清单里、没有改动的模型。
    pub skipped: Vec<String>,
    pub status: ModelCapabilitiesStatus,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogBuiltinResponse {
    pub by_platform: BTreeMap<Platform, Vec<ModelCapabilityItem>>,
}

/// 一个账号的探测结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogAccountProbe {
    pub account_id: u64,
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 上游报出的模型数。
    pub upstream_count: usize,
    /// 这个账号能承接的内置模型：上游报出的，加上映射后落在上游模型上的映射前名字。
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogAccountSyncResponse {
    pub platform: Platform,
    pub applied: bool,
    pub accounts: Vec<ModelCatalogAccountProbe>,
    /// 各账号能承接的模型合起来，与内置模型表的交集，按内置表的顺序。
    pub models: Vec<String>,
    /// 清单里现有的非内置模型，同步不动它们。
    pub kept_custom: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// 上游报出、但不在内置表里的名字；不会进清单，要用可以手动添加。
    pub upstream_only: Vec<String>,
    pub upstream_only_total: usize,
    pub status: ModelCapabilitiesStatus,
}

/// 一个账号能对外承接、且上游确实报出了对应模型的名字（规范化后）。
///
/// 候选名字是上游报出的模型、账号映射规则的来源名、全局映射规则的来源名；每个名字按
/// “全局映射 → 账号映射”算出会发给上游的模型名，这个名字在上游报出的模型里才算能承接。
/// 账号自己的支持名单不参与：它是清单之外的另一道限制。
pub(crate) fn account_servable_models(
    platform: Platform,
    account: &Account,
    upstream_models: &[String],
    global_mapping: &ModelMappingConfig,
) -> BTreeSet<String> {
    let upstream = upstream_models
        .iter()
        .map(|model| normalize_model_id_for_platform(platform, model))
        .filter(|model| !model.is_empty())
        .collect::<HashSet<_>>();
    let mapping = AccountModelMapping {
        mode: account.model_mapping_mode,
        rules: &account.model_mapping_rules,
        require_match: account.model_mapping_require_match,
    };
    let mut candidates = upstream.iter().cloned().collect::<BTreeSet<_>>();
    let rule_sources = account
        .model_mapping_rules
        .iter()
        .chain(
            global_mapping
                .rules
                .iter()
                .filter(|_| global_mapping.enabled),
        )
        .filter(|rule| rule.enabled)
        .map(|rule| normalize_model_id_for_platform(platform, &rule.source))
        .filter(|source| !source.is_empty());
    candidates.extend(rule_sources);
    candidates
        .into_iter()
        .filter(|name| {
            let processed = global_mapping
                .target_for(name)
                .map(|target| normalize_model_id_for_platform(platform, target))
                .filter(|target| !target.is_empty());
            let processed = processed.as_deref().unwrap_or(name);
            account_outbound_model(platform, mapping, name.as_str(), processed)
                .is_some_and(|outbound| upstream.contains(outbound.as_ref()))
        })
        .collect()
}

/// 按探测结果算出同步后的清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountSyncPlan {
    /// 同步后清单里的内置模型，按内置表的顺序。
    pub(crate) models: Vec<String>,
    pub(crate) kept_custom: Vec<String>,
    pub(crate) added: Vec<String>,
    pub(crate) removed: Vec<String>,
}

/// `servable` 与内置表取交集得到同步后的内置模型；清单里现有的非内置模型原样保留。
pub(crate) fn plan_account_sync(
    current: &[ModelCapabilityItem],
    builtin: &[ModelCapabilityItem],
    servable: &BTreeSet<String>,
) -> AccountSyncPlan {
    let builtin_ids = builtin
        .iter()
        .map(|item| item.model.as_str())
        .collect::<HashSet<_>>();
    let current_ids = current
        .iter()
        .map(|item| item.model.as_str())
        .collect::<HashSet<_>>();
    let models = builtin
        .iter()
        .filter(|item| servable.contains(&item.model))
        .map(|item| item.model.clone())
        .collect::<Vec<_>>();
    let kept_custom = current
        .iter()
        .filter(|item| !builtin_ids.contains(item.model.as_str()))
        .map(|item| item.model.clone())
        .collect();
    let added = models
        .iter()
        .filter(|model| !current_ids.contains(model.as_str()))
        .cloned()
        .collect();
    let removed = current
        .iter()
        .filter(|item| builtin_ids.contains(item.model.as_str()) && !models.contains(&item.model))
        .map(|item| item.model.clone())
        .collect();
    AccountSyncPlan {
        models,
        kept_custom,
        added,
        removed,
    }
}

/// 同步后清单的条目：`models` 里的内置模型（清单里已有的沿用现有条目，保住“列出”开关和改过的
/// 字段），加上清单里现有的非内置模型。
fn synced_catalog_items(
    current: &[ModelCapabilityItem],
    builtin: &[ModelCapabilityItem],
    models: &[String],
) -> Vec<ModelCapabilityItem> {
    let builtin_ids = builtin
        .iter()
        .map(|item| item.model.as_str())
        .collect::<HashSet<_>>();
    let mut items = models
        .iter()
        .filter_map(|model| {
            current
                .iter()
                .chain(builtin.iter())
                .find(|item| &item.model == model)
                .cloned()
        })
        .collect::<Vec<_>>();
    items.extend(
        current
            .iter()
            .filter(|item| !builtin_ids.contains(item.model.as_str()))
            .cloned(),
    );
    items
}

fn catalog_change_error(action: &str, error: impl std::fmt::Display) -> AdminServiceError {
    AdminServiceError::InternalError(format!("{action}失败: {error}"))
}

impl AdminService {
    /// 各平台的内置模型表，供控制台做快捷添加和“与内置表求交集”。
    pub fn builtin_models(&self, platform: Option<Platform>) -> ModelCatalogBuiltinResponse {
        ModelCatalogBuiltinResponse {
            by_platform: selected_model_platforms(platform)
                .into_iter()
                .map(|platform| (platform, builtin_models_for_platform(platform)))
                .collect(),
        }
    }

    /// 把该平台的清单整体换成 `items`，落库后更新内存，并清掉被移除模型的手动价格。
    async fn replace_model_catalog(
        &self,
        platform: Platform,
        action: &str,
        items: Vec<ModelCapabilityItem>,
    ) -> Result<(Vec<String>, ModelCapabilitiesStatus), AdminServiceError> {
        let mut status = self.model_capabilities.status_for_platform(platform);
        let previous = status
            .models
            .iter()
            .map(|item| item.model.clone())
            .collect::<Vec<_>>();
        status.models = items;
        status.model_count = status.models.len();
        status.available = !status.models.is_empty();
        let removed_in_store = self
            .postgres_store
            .replace_model_catalog_for_platform(platform, &status)
            .await
            .map_err(|err| catalog_change_error(action, err))?;
        let status = self
            .model_capabilities
            .replace_models_for_platform(platform, status.models);
        // 被移除的模型以改动前内存里的清单为准；库里多出来的（内存没有的）也算上。
        let kept = status
            .models
            .iter()
            .map(|item| item.model.as_str())
            .collect::<HashSet<_>>();
        let mut removed = Vec::new();
        for model in previous.into_iter().chain(removed_in_store) {
            if !kept.contains(model.as_str()) && !removed.contains(&model) {
                removed.push(model);
            }
        }
        for model in &removed {
            self.pricing_catalog
                .delete_manual_price_for_platform(platform, model);
        }
        Ok((removed, status))
    }

    /// 恢复内置模型：清单换成内置模型表，不在内置表里的条目（包括手动添加的）移除。
    pub async fn restore_builtin_models(
        &self,
        platform: Platform,
    ) -> Result<ModelCatalogChangeResponse, AdminServiceError> {
        let current = self.model_capabilities.status_for_platform(platform).models;
        let builtin = builtin_models_for_platform(platform);
        if builtin.is_empty() {
            return Err(AdminServiceError::InvalidRequest(
                "该平台没有内置模型表".to_string(),
            ));
        }
        let added = builtin
            .iter()
            .filter(|item| !current.iter().any(|existing| existing.model == item.model))
            .map(|item| item.model.clone())
            .collect::<Vec<_>>();
        let (removed, status) = self
            .replace_model_catalog(platform, "恢复内置模型", builtin)
            .await?;
        self.audit(
            "restore_builtin_models",
            "model_capabilities",
            None,
            true,
            None,
            json!({ "platform": platform, "added": added, "removed": removed, "modelCount": status.model_count }),
        );
        Ok(ModelCatalogChangeResponse {
            platform,
            added,
            removed,
            skipped: Vec::new(),
            status,
        })
    }

    /// 清空清单：之后该平台不限制模型，重启后仍是空清单。
    pub async fn clear_model_catalog(
        &self,
        platform: Platform,
    ) -> Result<ModelCatalogChangeResponse, AdminServiceError> {
        let (removed, status) = self
            .replace_model_catalog(platform, "清空模型清单", Vec::new())
            .await?;
        self.audit(
            "clear_model_catalog",
            "model_capabilities",
            None,
            true,
            None,
            json!({ "platform": platform, "removed": removed }),
        );
        Ok(ModelCatalogChangeResponse {
            platform,
            added: Vec::new(),
            removed,
            skipped: Vec::new(),
            status,
        })
    }

    /// 批量添加：内置模型带上内置的能力信息；其它名字只有名字，或按 `inheritFrom` 抄另一个模型的
    /// 能力信息。已在清单里的跳过，不覆盖。
    pub async fn add_models_to_catalog(
        &self,
        request: ModelCatalogBatchAddRequest,
    ) -> Result<ModelCatalogChangeResponse, AdminServiceError> {
        let platform = request.platform;
        if request.models.is_empty() {
            return Err(AdminServiceError::InvalidRequest(
                "没有要添加的模型".to_string(),
            ));
        }
        let mut items = self.model_capabilities.status_for_platform(platform).models;
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        for entry in &request.models {
            let (raw_model, inherit_from) = entry.parts();
            let model = normalize_model_id_for_platform(platform, raw_model);
            validate_manual_model_id(&model)?;
            if items.iter().any(|item| item.model == model) {
                if !skipped.contains(&model) {
                    skipped.push(model);
                }
                continue;
            }
            let mut item = match builtin_model_for_platform(platform, &model) {
                Some(builtin) => builtin,
                None => {
                    let base = inherit_from.and_then(|base| {
                        let base = normalize_model_id_for_platform(platform, base);
                        items
                            .iter()
                            .find(|item| item.model == base)
                            .cloned()
                            .or_else(|| builtin_model_for_platform(platform, &base))
                    });
                    ModelCapabilityItem {
                        platform,
                        listed: true,
                        display_name: display_name_for_model(&model),
                        model: model.clone(),
                        description: None,
                        max_input_tokens: base.as_ref().and_then(|base| base.max_input_tokens),
                        max_output_tokens: base.as_ref().and_then(|base| base.max_output_tokens),
                        supports_prompt_caching: base
                            .as_ref()
                            .and_then(|base| base.supports_prompt_caching),
                        supported_input_types: base
                            .map(|base| base.supported_input_types)
                            .unwrap_or_else(|| vec!["TEXT".to_string()]),
                        source: Some(MANUAL_SOURCE.to_string()),
                    }
                }
            };
            item.listed = request.listed;
            items.push(item);
            added.push(model);
        }
        let status = if added.is_empty() {
            self.model_capabilities.status_for_platform(platform)
        } else {
            let (_, status) = self
                .replace_model_catalog(platform, "添加模型", items)
                .await?;
            self.audit(
                "add_models_to_catalog",
                "model_capabilities",
                None,
                true,
                None,
                json!({ "platform": platform, "added": added, "skipped": skipped, "listed": request.listed }),
            );
            status
        };
        Ok(ModelCatalogChangeResponse {
            platform,
            added,
            removed: Vec::new(),
            skipped,
            status,
        })
    }

    /// 从清单里删除模型，不区分来源（内置的也能删）。
    pub async fn remove_models_from_catalog(
        &self,
        request: ModelCatalogRemoveRequest,
    ) -> Result<ModelCatalogChangeResponse, AdminServiceError> {
        let platform = request.platform;
        let mut models = Vec::new();
        for model in &request.models {
            let model = normalize_model_id_for_platform(platform, model);
            if !model.is_empty() && !models.contains(&model) {
                models.push(model);
            }
        }
        if models.is_empty() {
            return Err(AdminServiceError::InvalidRequest(
                "没有要删除的模型".to_string(),
            ));
        }
        let source = self.model_capabilities.status_for_platform(platform).source;
        let removed = self
            .postgres_store
            .remove_models_for_platform(platform, &models, &source)
            .await
            .map_err(|err| catalog_change_error("删除模型", err))?;
        // 库里没有、只在内存里的条目（比如落库失败后留下的）也一并拿掉。
        let removed_in_memory = self
            .model_capabilities
            .remove_models_for_platform(platform, &models);
        // 按请求里的顺序给出结果。
        let removed = models
            .iter()
            .filter(|model| removed.contains(model) || removed_in_memory.contains(model))
            .cloned()
            .collect::<Vec<_>>();
        if removed.is_empty() {
            return Err(AdminServiceError::InvalidRequest(format!(
                "清单里没有这些模型: {}",
                models.join(", ")
            )));
        }
        for model in &removed {
            self.pricing_catalog
                .delete_manual_price_for_platform(platform, model);
        }
        self.audit(
            "remove_models_from_catalog",
            "model_capabilities",
            None,
            true,
            None,
            json!({ "platform": platform, "removed": removed }),
        );
        Ok(ModelCatalogChangeResponse {
            platform,
            added: Vec::new(),
            removed,
            skipped: Vec::new(),
            status: self.model_capabilities.status_for_platform(platform),
        })
    }

    /// 探测该平台每个启用账号的上游模型列表，算出每个账号能承接的名字。
    async fn probe_account_models(
        &self,
        platform: Platform,
    ) -> Result<
        (
            Vec<ModelCatalogAccountProbe>,
            BTreeSet<String>,
            BTreeSet<String>,
        ),
        AdminServiceError,
    > {
        let accounts = self
            .postgres_store
            .list_accounts(true)
            .await
            .map_err(|err| AdminServiceError::InternalError(err.to_string()))?
            .into_iter()
            .filter(|account| account.platform == platform && account.enabled)
            .collect::<Vec<_>>();
        if accounts.is_empty() {
            return Err(AdminServiceError::InvalidRequest(
                "该平台没有启用的账号，无法探测上游模型".to_string(),
            ));
        }
        let global_mapping = self.runtime.config().model_mapping.clone().normalized();
        let builtin = builtin_models_for_platform(platform)
            .into_iter()
            .map(|item| item.model)
            .collect::<HashSet<_>>();
        let mut results = futures::stream::iter(accounts.into_iter().enumerate())
            .map(|(index, account)| async move {
                let discovered = self
                    .discover_account_supported_model_ids(
                        Some(account.id),
                        DiscoverAccountSupportedModelsRequest::default(),
                    )
                    .await;
                (index, account, discovered)
            })
            .buffer_unordered(ACCOUNT_PROBE_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        results.sort_by_key(|(index, _, _)| *index);

        let mut probes = Vec::with_capacity(results.len());
        let mut servable = BTreeSet::new();
        let mut upstream_only = BTreeSet::new();
        for (_, account, discovered) in results {
            match discovered {
                Ok(upstream) => {
                    let names =
                        account_servable_models(platform, &account, &upstream, &global_mapping);
                    upstream_only.extend(
                        upstream
                            .iter()
                            .map(|model| normalize_model_id_for_platform(platform, model))
                            .filter(|model| !model.is_empty() && !builtin.contains(model)),
                    );
                    probes.push(ModelCatalogAccountProbe {
                        account_id: account.id,
                        name: account.name.clone(),
                        ok: true,
                        error: None,
                        upstream_count: upstream.len(),
                        models: names
                            .iter()
                            .filter(|model| builtin.contains(*model))
                            .cloned()
                            .collect(),
                    });
                    servable.extend(names);
                }
                Err(error) => probes.push(ModelCatalogAccountProbe {
                    account_id: account.id,
                    name: account.name.clone(),
                    ok: false,
                    error: Some(error.to_string()),
                    upstream_count: 0,
                    models: Vec::new(),
                }),
            }
        }
        Ok((probes, servable, upstream_only))
    }

    /// 同步号池上游模型：各启用账号上游报出的模型（写了映射的把映射前的名字也算上）合起来，
    /// 与内置模型表取交集，作为清单里的内置模型；清单里现有的非内置模型不动。
    ///
    /// `apply=false` 只返回探测结果；`apply=true` 写入。交集为空时不写：那会让清单失去全部内置模型。
    pub async fn sync_catalog_with_accounts(
        &self,
        request: ModelCatalogAccountSyncRequest,
    ) -> Result<ModelCatalogAccountSyncResponse, AdminServiceError> {
        let platform = request.platform;
        let builtin = builtin_models_for_platform(platform);
        let current = self.model_capabilities.status_for_platform(platform).models;

        let (accounts, servable, upstream_only) = match (&request.models, request.apply) {
            (Some(models), true) => {
                let mut servable = BTreeSet::new();
                for model in models {
                    let model = normalize_model_id_for_platform(platform, model);
                    if !builtin.iter().any(|item| item.model == model) {
                        return Err(AdminServiceError::InvalidRequest(format!(
                            "{model} 不在内置模型表里，不能通过同步加入清单"
                        )));
                    }
                    servable.insert(model);
                }
                (Vec::new(), servable, BTreeSet::new())
            }
            _ => {
                let (accounts, servable, upstream_only) =
                    self.probe_account_models(platform).await?;
                if accounts.iter().all(|account| !account.ok) {
                    return Err(AdminServiceError::InvalidRequest(format!(
                        "所有账号的上游模型列表都没有取到：{}",
                        accounts
                            .iter()
                            .map(|account| format!(
                                "{}（{}）",
                                account.name,
                                account.error.as_deref().unwrap_or("未知错误")
                            ))
                            .collect::<Vec<_>>()
                            .join("；")
                    )));
                }
                (accounts, servable, upstream_only)
            }
        };

        let plan = plan_account_sync(&current, &builtin, &servable);
        let upstream_only_total = upstream_only.len();
        let upstream_only = upstream_only
            .into_iter()
            .take(UPSTREAM_ONLY_PREVIEW_LIMIT)
            .collect::<Vec<_>>();
        let mut response = ModelCatalogAccountSyncResponse {
            platform,
            applied: false,
            accounts,
            models: plan.models.clone(),
            kept_custom: plan.kept_custom.clone(),
            added: plan.added.clone(),
            removed: plan.removed.clone(),
            upstream_only,
            upstream_only_total,
            status: self.model_capabilities.status_for_platform(platform),
        };
        if !request.apply {
            return Ok(response);
        }
        if plan.models.is_empty() {
            return Err(AdminServiceError::InvalidRequest(
                "号池上游的模型与内置模型表没有交集，清单没有改动".to_string(),
            ));
        }
        let items = synced_catalog_items(&current, &builtin, &plan.models);
        let (_, status) = self
            .replace_model_catalog(platform, "同步号池上游模型", items)
            .await?;
        self.audit(
            "sync_catalog_with_accounts",
            "model_capabilities",
            None,
            true,
            None,
            json!({
                "platform": platform,
                "models": plan.models,
                "added": plan.added,
                "removed": plan.removed,
                "keptCustom": plan.kept_custom,
                "accounts": response.accounts.iter().map(|account| json!({
                    "id": account.account_id,
                    "ok": account.ok,
                    "upstreamCount": account.upstream_count,
                })).collect::<Vec<_>>(),
            }),
        );
        response.applied = true;
        response.status = status;
        Ok(response)
    }
}

fn respond<T: Serialize>(result: Result<T, AdminServiceError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => (error.status_code(), Json(error.into_response())).into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct BuiltinModelsQuery {
    #[serde(default)]
    platform: Option<Platform>,
}

/// GET /api/admin/model-capabilities/builtin
pub async fn builtin_models(
    State(state): State<AdminState>,
    Query(params): Query<BuiltinModelsQuery>,
) -> Response {
    Json(state.service.builtin_models(params.platform)).into_response()
}

/// POST /api/admin/model-capabilities/restore-builtin
pub async fn restore_builtin_models(
    State(state): State<AdminState>,
    Query(params): Query<crate::admin::handlers::ModelWritePlatformQuery>,
) -> Response {
    respond(state.service.restore_builtin_models(params.platform).await)
}

/// POST /api/admin/model-capabilities/clear
pub async fn clear_model_catalog(
    State(state): State<AdminState>,
    Query(params): Query<crate::admin::handlers::ModelWritePlatformQuery>,
) -> Response {
    respond(state.service.clear_model_catalog(params.platform).await)
}

/// POST /api/admin/model-capabilities/batch-add
pub async fn add_models_to_catalog(
    State(state): State<AdminState>,
    Json(payload): Json<ModelCatalogBatchAddRequest>,
) -> Response {
    respond(state.service.add_models_to_catalog(payload).await)
}

/// POST /api/admin/model-capabilities/remove
pub async fn remove_models_from_catalog(
    State(state): State<AdminState>,
    Json(payload): Json<ModelCatalogRemoveRequest>,
) -> Response {
    respond(state.service.remove_models_from_catalog(payload).await)
}

/// POST /api/admin/model-capabilities/sync-accounts
pub async fn sync_catalog_with_accounts(
    State(state): State<AdminState>,
    Json(payload): Json<ModelCatalogAccountSyncRequest>,
) -> Response {
    respond(state.service.sync_catalog_with_accounts(payload).await)
}

#[cfg(test)]
#[path = "model_catalog_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "model_catalog_http_tests.rs"]
mod http_tests;
