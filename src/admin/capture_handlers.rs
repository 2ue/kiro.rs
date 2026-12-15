//! LLM 明文采集 Admin API
//!
//! - `GET  /diagnostics/capture`                 当前会话状态与历史
//! - `POST /diagnostics/capture/start`           启动采集（可选 limits）
//! - `POST /diagnostics/capture/stop`            停止并打包
//! - `GET  /diagnostics/capture/{id}/download`   下载已完成会话的 ZIP

use axum::{
    Json,
    body::Body,
    extract::Path,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use super::types::AdminErrorResponse;
use crate::diagnostics::capture::{self, CaptureError, CaptureLimits, CaptureManager};

fn manager() -> Option<&'static std::sync::Arc<CaptureManager>> {
    capture::global()
}

fn not_initialized() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(AdminErrorResponse::api_error(
            "LLM capture is not initialized",
        )),
    )
        .into_response()
}

fn capture_error_response(error: CaptureError) -> Response {
    let status = match error {
        CaptureError::AlreadyRunning | CaptureError::NotRunning => StatusCode::CONFLICT,
        CaptureError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(AdminErrorResponse::new("capture_error", error.to_string())),
    )
        .into_response()
}

pub async fn get_capture_overview() -> Response {
    match manager() {
        Some(manager) => Json(manager.overview()).into_response(),
        None => not_initialized(),
    }
}

pub async fn start_capture(payload: Option<Json<CaptureLimits>>) -> Response {
    let manager = match manager() {
        Some(manager) => manager,
        None => return not_initialized(),
    };
    let limits = payload.map(|Json(limits)| limits).unwrap_or_default();
    match manager.start(limits) {
        Ok(status) => Json(status).into_response(),
        Err(error) => capture_error_response(error),
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureStopOptions {
    defer_archive: bool,
    expected_session_id: Option<String>,
}

pub async fn stop_capture(payload: Option<Json<CaptureStopOptions>>) -> Response {
    let manager = match manager() {
        Some(manager) => std::sync::Arc::clone(manager),
        None => return not_initialized(),
    };
    let options = payload.map(|Json(options)| options).unwrap_or_default();
    stop_capture_with_manager(manager, options).await
}

async fn stop_capture_with_manager(
    manager: std::sync::Arc<CaptureManager>,
    options: CaptureStopOptions,
) -> Response {
    if options.defer_archive {
        return match manager.stop_deferred("admin_stop", options.expected_session_id.as_deref()) {
            Ok(status) => Json(status).into_response(),
            Err(error) => capture_error_response(error),
        };
    }
    // 停止需要等待写线程落盘并打包 ZIP，放到阻塞线程池。
    match tokio::task::spawn_blocking(move || manager.stop("admin_stop")).await {
        Ok(Ok(status)) => Json(status).into_response(),
        Ok(Err(error)) => capture_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(AdminErrorResponse::internal_error(error.to_string())),
        )
            .into_response(),
    }
}

pub async fn download_capture(Path(session_id): Path<String>) -> Response {
    let manager = match manager() {
        Some(manager) => manager,
        None => return not_initialized(),
    };
    let Some(path) = manager.archive_path(&session_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(AdminErrorResponse::not_found("capture archive not found")),
        )
            .into_response();
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) => {
            return (
                StatusCode::NOT_FOUND,
                Json(AdminErrorResponse::not_found(error.to_string())),
            )
                .into_response();
        }
    };
    let length = file.metadata().await.map(|meta| meta.len()).ok();
    let stream = file_stream(file);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{session_id}.zip\""),
        )
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(length) = length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// 以 64KiB 分块读取文件，避免大归档整体载入内存。
fn file_stream(
    file: tokio::fs::File,
) -> impl futures::Stream<Item = std::io::Result<bytes::Bytes>> + Send + 'static {
    use tokio::io::AsyncReadExt;
    futures::stream::try_unfold(file, |mut file| async move {
        let mut buffer = vec![0u8; 64 * 1024];
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.truncate(read);
        Ok(Some((bytes::Bytes::from(buffer), file)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::PathBuf, sync::Arc, time::Duration};
    use tower::ServiceExt;

    fn fixture() -> (PathBuf, Arc<CaptureManager>) {
        let root = std::env::temp_dir().join(format!(
            "kiro-capture-stop-contract-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let manager = CaptureManager::new(&root);
        (root, manager)
    }

    async fn request_stop(
        manager: Arc<CaptureManager>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let router = axum::Router::new().route(
            "/stop",
            axum::routing::post(move |payload: Option<Json<CaptureStopOptions>>| {
                let manager = Arc::clone(&manager);
                async move {
                    stop_capture_with_manager(
                        manager,
                        payload.map(|Json(options)| options).unwrap_or_default(),
                    )
                    .await
                }
            }),
        );
        let mut request = http::Request::builder().method("POST").uri("/stop");
        let body = if let Some(value) = body {
            request = request.header(http::header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        } else {
            Body::empty()
        };
        let response = router.oneshot(request.body(body).unwrap()).await.unwrap();
        let code = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        (code, serde_json::from_slice(&bytes).unwrap())
    }

    async fn assert_default_stop(body: Option<serde_json::Value>) {
        let (root, manager) = fixture();
        let id = manager
            .start(CaptureLimits::default())
            .unwrap()
            .session_id
            .unwrap();
        let (code, status) = request_stop(Arc::clone(&manager), body).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(status["sessionId"], id);
        assert_eq!(status["state"], "stopped");
        assert!(
            status["archiveBytes"]
                .as_u64()
                .is_some_and(|bytes| bytes > 0)
        );
        assert!(manager.archive_path(&id).is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn default_stop_without_body_returns_final_archive() {
        assert_default_stop(None).await;
    }

    #[tokio::test]
    async fn default_stop_with_empty_json_returns_final_archive() {
        assert_default_stop(Some(serde_json::json!({}))).await;
    }

    #[tokio::test]
    async fn explicit_deferred_stop_returns_detached_status_and_next_session_can_start() {
        let (root, manager) = fixture();
        let old = manager
            .start(CaptureLimits::default())
            .unwrap()
            .session_id
            .unwrap();
        let (code, status) = request_stop(
            Arc::clone(&manager),
            Some(serde_json::json!({"deferArchive":true,"expectedSessionId":old})),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(status["sessionId"], old);
        assert_eq!(status["state"], "archiving");
        assert!(status["archiveBytes"].is_null());
        let next = manager
            .start(CaptureLimits::default())
            .unwrap()
            .session_id
            .unwrap();
        let (code, status) = request_stop(Arc::clone(&manager), Some(serde_json::json!({}))).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(status["sessionId"], next);
        tokio::time::timeout(Duration::from_secs(5), async {
            while manager.archive_path(&old).is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            manager.overview().current.session_id.as_deref(),
            Some(next.as_str())
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn deferred_stop_with_wrong_owner_returns_conflict_and_preserves_capture() {
        let (root, manager) = fixture();
        let id = manager
            .start(CaptureLimits::default())
            .unwrap()
            .session_id
            .unwrap();
        let (code, _) = request_stop(
            Arc::clone(&manager),
            Some(serde_json::json!({"deferArchive":true,"expectedSessionId":"different-owner"})),
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(
            manager.overview().current.session_id.as_deref(),
            Some(id.as_str())
        );
        assert_eq!(manager.overview().current.state, "running");
        request_stop(Arc::clone(&manager), None).await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn inactive_stop_returns_conflict_for_both_contracts() {
        let (_, manager) = fixture();
        for body in [None, Some(serde_json::json!({"deferArchive":true}))] {
            let (code, _) = request_stop(Arc::clone(&manager), body).await;
            assert_eq!(code, StatusCode::CONFLICT);
        }
    }
}
