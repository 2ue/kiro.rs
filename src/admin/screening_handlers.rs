//! Admin-only incident evidence and independent review / release actions.
use super::middleware::AdminState;
use crate::model::request_screening::{
    RequestScreeningConfig, ScreeningAction, ScreeningRule, ScreeningScope,
};
use crate::storage::screening;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ScreeningSettingsUpdate {
    pub screening_revision: String,
    pub request_screening: crate::model::request_screening::RequestScreeningUpdate,
    pub reasoning_extraction_guard: crate::model::config::ReasoningExtractionGuard,
}

pub(super) async fn update_settings(
    State(state): State<AdminState>,
    Json(update): Json<ScreeningSettingsUpdate>,
) -> Response {
    match state.service.update_screening_settings(update) {
        Ok(config) => Json(config).into_response(),
        Err(error) => (error.status_code(), Json(error.into_response())).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListQuery {
    limit: Option<u32>,
    before: Option<String>,
}

fn failed(error: anyhow::Error) -> Response {
    tracing::error!(%error,"screening incident admin operation failed");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error":"封控记录存储暂不可用"})),
    )
        .into_response()
}

pub(super) async fn list(
    State(state): State<AdminState>,
    Query(query): Query<ListQuery>,
) -> Response {
    let store = state.service.screening_store();
    match screening::list(
        store.pool(),
        query.limit.unwrap_or(50),
        query.before.as_deref(),
    )
    .await
    {
        Ok(rows) => Json(json!({"items":rows})).into_response(),
        Err(e) => failed(e),
    }
}

pub(super) async fn search(
    State(state): State<AdminState>,
    Json(query): Json<screening::IncidentQuery>,
) -> Response {
    if let Err(error) = query.validate() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response();
    }
    let store = state.service.screening_store();
    match screening::search(store.pool(), &query).await {
        Ok(page) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(page),
        )
            .into_response(),
        Err(error) => failed(error),
    }
}

pub(super) async fn detail(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    let store = state.service.screening_store();
    match screening::detail(store.pool(), &id).await {
        Ok(Some(row)) => {
            ([(axum::http::header::CACHE_CONTROL, "no-store")], Json(row)).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    actor: String,
    verdict: String,
    note: String,
    reference: Option<String>,
}

pub(super) async fn review(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(review): Json<Review>,
) -> Response {
    if !matches!(review.actor.as_str(), "human" | "ai")
        || !matches!(
            review.verdict.as_str(),
            "confirm" | "false_positive" | "uncertain"
        )
        || review.note.trim().is_empty()
        || review.note.len() > 16384
        || review
            .reference
            .as_ref()
            .is_some_and(|r| r.is_empty() || r.len() > 200)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"审核来源、结论或意见无效"})),
        )
            .into_response();
    }
    let store = state.service.screening_store();
    match screening::review(
        store.pool(),
        &id,
        &review.actor,
        &review.verdict,
        &review.note,
        review.reference.as_deref(),
    )
    .await
    {
        Ok(()) => Json(json!({"ok":true})).into_response(),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    note: String,
}

pub(super) async fn release(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(release): Json<Release>,
) -> Response {
    if release.note.trim().is_empty() || release.note.len() > 4096 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"请填写解封原因（最多4096字节）"})),
        )
            .into_response();
    }
    let store = state.service.screening_store();
    match screening::release(store.pool(), &id, &release.note).await {
        Ok(changed) => Json(json!({"ok":true,"released":changed})).into_response(),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum RuleChange {
    Disable { expected: Box<ScreeningRule> },
    Remove { expected: Box<ScreeningRule> },
    Observe { keyword: String },
}

impl RuleChange {
    pub(super) fn action(&self) -> &'static str {
        match self {
            Self::Disable { .. } => "disable",
            Self::Remove { .. } => "remove",
            Self::Observe { .. } => "observe",
        }
    }

    fn verify(&self, incident: &serde_json::Value) -> Result<(), &'static str> {
        match self {
            Self::Disable { expected } | Self::Remove { expected } => {
                let data = incident["data"]
                    .get("requestScreening")
                    .filter(|v| v.is_object())
                    .unwrap_or(&incident["data"]["poolScreening"]);
                let hits = data.pointer("/facts/hits").or_else(|| data.get("hits"));
                if expected.id == "builtin-reasoning-guard"
                    || !hits.and_then(|v| v.as_array()).is_some_and(|hits| {
                        hits.iter().any(|h| {
                            h["source"] != "third_party"
                                && h["rule"] == expected.id
                                && h["name"] == expected.name
                        })
                    })
                {
                    return Err("这条记录没有命中指定的可编辑规则");
                }
            }
            Self::Observe { keyword } => {
                let keyword = keyword.trim();
                if keyword.is_empty()
                    || keyword.chars().count() > 120
                    || keyword.chars().any(char::is_control)
                {
                    return Err("请填写不超过 120 个字符的单行关键词");
                }
            }
        }
        Ok(())
    }

    pub(super) fn apply(self, config: &mut RequestScreeningConfig) -> anyhow::Result<String> {
        let remove = matches!(self, Self::Remove { .. });
        match self {
            Self::Disable { expected } | Self::Remove { expected } => {
                let Some(index) = config
                    .rules
                    .iter()
                    .position(|rule| rule == expected.as_ref())
                else {
                    anyhow::bail!("规则已变更或已移除，请刷新后重试");
                };
                if remove {
                    config.rules.remove(index);
                } else {
                    config.rules[index].action = ScreeningAction::Off;
                }
                Ok(expected.id)
            }
            Self::Observe { keyword } => {
                let keyword = keyword.trim().to_owned();
                anyhow::ensure!(
                    !config.rules.iter().any(|rule| rule
                        .scopes
                        .contains(&ScreeningScope::CurrentUser)
                        && rule.keyword_groups.iter().any(|group| group.len() == 1
                            && group[0].to_lowercase() == keyword.to_lowercase())),
                    "当前用户范围已有相同的单关键词规则"
                );
                let id = format!("review-{}", uuid::Uuid::new_v4().simple());
                config.rules.push(ScreeningRule {
                    id: id.clone(),
                    name: format!(
                        "复核观察 · {}",
                        keyword.chars().take(32).collect::<String>()
                    ),
                    action: ScreeningAction::Observe,
                    scopes: vec![ScreeningScope::CurrentUser],
                    keyword_groups: vec![vec![keyword]],
                    ..Default::default()
                });
                Ok(id)
            }
        }
    }
}

pub(super) async fn change_rule(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(change): Json<RuleChange>,
) -> Response {
    let store = state.service.screening_store();
    let incident = match screening::detail(store.pool(), &id).await {
        Ok(Some(row)) => row,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return failed(error),
    };
    if let Err(error) = change.verify(&incident) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response();
    }
    match state.service.change_screening_rule(&id, change) {
        Ok(rule_id) => Json(json!({"ok":true,"ruleId":rule_id})).into_response(),
        Err(error) => (
            error.status_code(),
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screening_rule_actions_require_real_hits_and_preserve_concurrent_changes() {
        let mut config = RequestScreeningConfig::new_install();
        let before = config.clone();
        let make_change = |op: &str, rule: &ScreeningRule| {
            serde_json::from_value::<RuleChange>(json!({"operation":op,"expected":rule})).unwrap()
        };
        let observe = RuleChange::Observe {
            keyword: " 待复核的示例 ".into(),
        };
        observe.verify(&json!({})).unwrap();
        let id = observe.apply(&mut config).unwrap();
        config.validate().unwrap();
        let added = config.rules.last().unwrap().clone();
        assert_eq!(added.action, ScreeningAction::Observe);
        assert_eq!(added.keyword_groups[0][0], "待复核的示例");
        let mut incident = json!({"data":{"requestScreening":{"facts":{"hits":[{"rule":id,"name":added.name,"source":"current_user"}]}}}});
        let disable = make_change("disable", &added);
        disable.verify(&incident).unwrap();
        incident["data"]["requestScreening"]["facts"]["hits"][0]["source"] = json!("third_party");
        assert!(disable.verify(&incident).is_err());
        disable.apply(&mut config).unwrap();
        assert!(make_change("remove", &added).apply(&mut config).is_err());
        make_change("remove", config.rules.last().unwrap())
            .apply(&mut config)
            .unwrap();
        assert_eq!(before, config);
    }
}
