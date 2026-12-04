//! Admin-only incident evidence and independent review / release actions.
use super::middleware::AdminState;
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

pub(super) async fn detail(State(state): State<AdminState>, Path(id): Path<String>) -> Response {
    let store = state.service.screening_store();
    match screening::detail(store.pool(), &id).await {
        Ok(Some(row)) => Json(row).into_response(),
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
