//! Admin API：vm 二期槽位管理（/api/admin/slots*）。
//!
//! 只在 `slots.enabled=true` 时可用；关闭时返回 409，不触碰任何槽位表或 Docker。

use axum::{
    Json,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::{error::AdminServiceError, middleware::AdminState};

fn slot_error(error: impl std::fmt::Display) -> AdminServiceError {
    AdminServiceError::InternalError(format!("槽位操作失败: {error}"))
}

fn disabled_error() -> AdminServiceError {
    AdminServiceError::Conflict("槽位池未启用（slots.enabled=false）".to_string())
}

fn ok_json(value: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn err_response(error: AdminServiceError) -> Response {
    (error.status_code(), Json(error.into_response())).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotEventsQuery {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotLogsQuery {
    #[serde(default)]
    pub tail: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintSlotKeyRequest {
    #[serde(default)]
    pub label: Option<String>,
}

/// GET /api/admin/slots
pub async fn list_slots(State(state): State<AdminState>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.list_slot_views().await {
        Ok(views) => ok_json(json!({ "slots": views, "total": views.len() })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// GET /api/admin/slots/summary
pub async fn slots_summary(State(state): State<AdminState>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.summary().await {
        Ok(summary) => ok_json(json!(summary)),
        Err(error) => err_response(slot_error(error)),
    }
}

/// GET /api/admin/slots/{id}
pub async fn get_slot_detail(
    State(state): State<AdminState>,
    Path(id): Path<u64>,
    Query(query): Query<SlotEventsQuery>,
) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    let record = match pool.slot_record(id).await {
        Ok(record) => record,
        Err(error) => return err_response(slot_error(error)),
    };
    let events = match pool
        .slot_events(id, query.limit.unwrap_or(50), query.offset.unwrap_or(0))
        .await
    {
        Ok(events) => events,
        Err(error) => return err_response(slot_error(error)),
    };
    let key_bindings = match pool.slot_key_bindings(id).await {
        Ok(bindings) => bindings,
        Err(error) => return err_response(slot_error(error)),
    };
    let views = pool.list_slot_views().await.unwrap_or_default();
    let view = views.into_iter().find(|view| view.credential_id == id);
    ok_json(json!({
        "credentialId": id,
        "slot": record,
        "view": view,
        "events": events,
        "keyBindings": key_bindings,
    }))
}

/// POST /api/admin/slots/{id}/start
pub async fn start_slot(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.set_desired_state(id, "on").await {
        Ok(record) => ok_json(json!({ "success": true, "slot": record })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/stop
pub async fn stop_slot(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.set_desired_state(id, "off").await {
        Ok(record) => ok_json(json!({ "success": true, "slot": record })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/recreate
pub async fn recreate_slot(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.recreate_slot(id).await {
        Ok(record) => ok_json(json!({ "success": true, "slot": record })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// DELETE /api/admin/slots/{id}
pub async fn destroy_slot(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.destroy_slot(id).await {
        Ok(()) => ok_json(json!({ "success": true })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/health-check
pub async fn health_check_slot(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.health_check_slot(id).await {
        Ok(health) => ok_json(json!({ "success": true, "health": health })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// GET /api/admin/slots/{id}/events
pub async fn slot_events(
    State(state): State<AdminState>,
    Path(id): Path<u64>,
    Query(query): Query<SlotEventsQuery>,
) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool
        .slot_events(id, query.limit.unwrap_or(100), query.offset.unwrap_or(0))
        .await
    {
        Ok(events) => ok_json(json!({ "events": events })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// GET /api/admin/slots/{id}/logs
pub async fn slot_logs(
    State(state): State<AdminState>,
    Path(id): Path<u64>,
    Query(query): Query<SlotLogsQuery>,
) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.slot_logs(id, query.tail.unwrap_or(200)).await {
        Ok(logs) => ok_json(json!({ "logs": logs })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/mint-key
pub async fn mint_slot_key(
    State(state): State<AdminState>,
    Path(id): Path<u64>,
    payload: Option<Json<MintSlotKeyRequest>>,
) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    let label = payload.and_then(|Json(body)| body.label);
    match pool.mint_slot_key(id, label.as_deref()).await {
        Ok(key) => ok_json(json!({
            "success": true,
            "keyId": key.key_id,
            "label": key.label,
            "credentialId": key.credential_id,
        })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/rotate-key
pub async fn rotate_slot_key(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.rotate_slot_key(id).await {
        Ok(outcome) => ok_json(json!({
            "success": true,
            "keyId": outcome.new_key.key_id,
            "label": outcome.new_key.label,
            "retiredKeyId": outcome.retired_key_id,
            "revokeError": outcome.revoke_error,
        })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/{id}/push-auth
pub async fn push_slot_auth(State(state): State<AdminState>, Path(id): Path<u64>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.push_auth(id).await {
        Ok(()) => ok_json(json!({ "success": true })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/reconcile
pub async fn reconcile_slots(State(state): State<AdminState>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.reconcile_once().await {
        Ok(()) => ok_json(json!({ "success": true })),
        Err(error) => err_response(slot_error(error)),
    }
}

/// POST /api/admin/slots/provision-missing
pub async fn provision_missing_slots(State(state): State<AdminState>) -> Response {
    let Some(pool) = state.service.slot_pool_handle() else {
        return err_response(disabled_error());
    };
    match pool.provision_missing().await {
        Ok(created) => ok_json(json!({ "success": true, "created": created })),
        Err(error) => err_response(slot_error(error)),
    }
}
