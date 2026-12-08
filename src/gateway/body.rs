use axum::{
    extract::{FromRequest, Request, rejection::BytesRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use bytes::Bytes;

use crate::common::auth::RequestApiKeyIdentity;

use super::{
    admission::{RequestRejectionAttribution, RequestRejectionReason},
    envelope,
};

pub(crate) use crate::common::contracts::request::MAX_REQUEST_BODY_SIZE as MAX_MESSAGES_BODY_SIZE;
const BODY_LIMIT_MESSAGE: &str = "The request body exceeds the 50 MiB limit.";

/// Source-owned request body extraction for gateway endpoints.
///
/// A `413` observed here can only be the `Bytes` buffering limit rejection.
/// Downstream handler or upstream `413` responses never pass through this code.
pub(crate) struct IngressBody(
    pub(crate) Bytes,
    pub(crate) Option<String>,
    pub(crate) Option<String>,
);

#[cfg(test)]
pub(crate) use IngressBody as MessagesBody;

impl<S> FromRequest<S> for IngressBody
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let platform = request
            .extensions()
            .get::<crate::common::contracts::ingress::ProtocolEndpoint>()
            .map(|endpoint| endpoint.platform)
            .unwrap_or_default();
        let attribution = request
            .extensions()
            .get::<RequestRejectionAttribution>()
            .cloned();
        let request_api_key_id = attribution
            .as_ref()
            .map(RequestRejectionAttribution::request_api_key_id)
            .or_else(|| {
                request
                    .extensions()
                    .get::<RequestApiKeyIdentity>()
                    .copied()
                    .map(RequestApiKeyIdentity::stable_id)
            });
        let ingress_id =
            crate::diagnostics::capture::ingress_id_from_extensions(request.extensions());
        // 嵌套路由下 uri() 已被剥掉前缀，拒绝记录要用完整入口路径。
        let endpoint = super::admission::request_endpoint_path(&request);
        match Bytes::from_request(request, state).await {
            Ok(body) => Ok(Self(body, request_api_key_id, ingress_id)),
            Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                let request_id = envelope::request_id();
                let message = if platform == crate::common::contracts::platform::Platform::Claude {
                    BODY_LIMIT_MESSAGE
                } else {
                    crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE
                };
                let response = super::admission::platform_error_response(
                    platform,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "request_too_large",
                    message,
                    &request_id,
                    [],
                );
                if let Some(attribution) = attribution.as_ref() {
                    attribution.record(
                        RequestRejectionReason::BodyTooLarge,
                        "body_extractor",
                        response.status(),
                        &request_id,
                        &endpoint,
                    );
                }
                Err(response)
            }
            Err(rejection) => {
                let request_id = envelope::request_id();
                let response = if platform == crate::common::contracts::platform::Platform::Claude {
                    let mut response = bytes_rejection_response(rejection);
                    envelope::insert_request_id_headers(response.headers_mut(), &request_id);
                    response
                } else {
                    super::admission::platform_error_response(
                        platform,
                        rejection.status(),
                        "invalid_request_error",
                        crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE,
                        &request_id,
                        [],
                    )
                };
                let status = response.status();
                if let Some(attribution) = attribution.as_ref() {
                    attribution.record(
                        RequestRejectionReason::BodyReadFailed,
                        "body_extractor",
                        status,
                        &request_id,
                        &endpoint,
                    );
                }
                Err(response)
            }
        }
    }
}

fn bytes_rejection_response(rejection: BytesRejection) -> Response {
    rejection.into_response()
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use axum::{
        Router,
        extract::{DefaultBodyLimit, State},
        middleware,
        routing::post,
    };
    use futures::stream;
    use tower::ServiceExt;

    use crate::{
        common::auth::RequestApiKeyStore,
        config::RequestAdmissionConfig,
        gateway::admission::{
            RequestAdmissionController, RequestAdmissionMiddlewareState,
            request_admission_middleware,
        },
        usage::{UsageRecordQuery, UsageRecorder},
    };

    use super::*;

    async fn body_len(MessagesBody(body, _, _): MessagesBody) -> String {
        body.len().to_string()
    }

    async fn counted_body(
        State(hits): State<Arc<AtomicUsize>>,
        MessagesBody(body, _, _): MessagesBody,
    ) -> String {
        hits.fetch_add(1, Ordering::SeqCst);
        body.len().to_string()
    }

    fn identified_request(
        path: &str,
        body: axum::body::Body,
        identity: RequestApiKeyIdentity,
    ) -> Request {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .body(body)
            .unwrap();
        request.extensions_mut().insert(identity);
        request
    }

    #[tokio::test]
    async fn exact_configured_boundary_is_accepted_and_next_byte_is_normalized() {
        const TEST_LIMIT: usize = 32;
        let app = Router::new()
            .route("/messages", post(body_len))
            .layer(DefaultBodyLimit::max(TEST_LIMIT));

        let accepted = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .body(axum::body::Body::from(vec![b'x'; TEST_LIMIT]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);

        let rejected = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages")
                    .body(axum::body::Body::from(vec![b'x'; TEST_LIMIT + 1]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            rejected
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json")
        );
        assert!(rejected.headers().contains_key("request-id"));
        assert!(rejected.headers().contains_key("anthropic-request-id"));
    }

    #[tokio::test]
    async fn chunked_unknown_length_body_obeys_the_same_boundary_for_five_rounds() {
        const TEST_LIMIT: usize = 32;
        let app = Router::new()
            .route("/messages", post(body_len))
            .layer(DefaultBodyLimit::max(TEST_LIMIT));

        for _ in 0..5 {
            let exact_body = axum::body::Body::from_stream(stream::iter([
                Ok::<_, Infallible>(Bytes::from_static(&[b'x'; 16])),
                Ok::<_, Infallible>(Bytes::from_static(&[b'y'; 16])),
            ]));
            let accepted = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/messages")
                        .body(exact_body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(accepted.status(), StatusCode::OK);

            let oversized_body = axum::body::Body::from_stream(stream::iter([
                Ok::<_, Infallible>(Bytes::from_static(&[b'x'; 16])),
                Ok::<_, Infallible>(Bytes::from_static(&[b'y'; 17])),
            ]));
            let rejected = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/messages")
                        .body(oversized_body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
            let body = axum::body::to_bytes(rejected.into_body(), 4096)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["error"]["type"], "request_too_large");
        }
    }

    #[tokio::test]
    async fn body_limit_attribution_is_sampled_without_double_charging_rpm_for_five_rounds() {
        const TEST_LIMIT: usize = 32;
        for round in 0..5 {
            let key = format!("body-attribution-{round}");
            let store = RequestApiKeyStore::new([key.as_str()]);
            let identity = store.authenticate(&key).unwrap();
            let controller = Arc::new(RequestAdmissionController::new(RequestAdmissionConfig {
                rpm: 2,
                max_concurrent_requests: 1,
                max_queued_requests: 0,
                queue_timeout_ms: 0,
            }));
            let recorder = Arc::new(UsageRecorder::new(16));
            let hits = Arc::new(AtomicUsize::new(0));
            let app = Router::new()
                .route(
                    "/messages",
                    post(counted_body).layer(middleware::from_fn_with_state(
                        RequestAdmissionMiddlewareState::new(
                            controller,
                            recorder.clone(),
                            crate::common::contracts::platform::Platform::Claude,
                        ),
                        request_admission_middleware,
                    )),
                )
                .layer(DefaultBodyLimit::max(TEST_LIMIT))
                .with_state(hits.clone());

            let oversized = app
                .clone()
                .oneshot(identified_request(
                    "/messages",
                    axum::body::Body::from(vec![b'x'; TEST_LIMIT + 1]),
                    identity,
                ))
                .await
                .unwrap();
            assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
            drop(oversized);
            assert_eq!(hits.load(Ordering::SeqCst), 0);

            let accepted = app
                .clone()
                .oneshot(identified_request(
                    "/messages",
                    axum::body::Body::from("ok"),
                    identity,
                ))
                .await
                .unwrap();
            assert_eq!(accepted.status(), StatusCode::OK);
            drop(accepted);
            assert_eq!(hits.load(Ordering::SeqCst), 1);

            let rpm_rejected = app
                .clone()
                .oneshot(identified_request(
                    "/messages",
                    axum::body::Body::from("not-dispatched"),
                    identity,
                ))
                .await
                .unwrap();
            assert_eq!(rpm_rejected.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(hits.load(Ordering::SeqCst), 1);

            let records = recorder.query(UsageRecordQuery::default()).records;
            assert_eq!(records.len(), 2);
            let mut reasons = records
                .iter()
                .filter_map(|record| {
                    record
                        .error_metadata
                        .as_ref()
                        .and_then(|metadata| metadata["reason"].as_str())
                })
                .collect::<Vec<_>>();
            reasons.sort_unstable();
            assert_eq!(reasons, vec!["admission_rpm", "body_too_large"]);
            assert!(records.iter().all(|record| {
                record.total_input_tokens == 0
                    && record.output_tokens == 0
                    && record.request_api_key_id.as_deref() == Some(identity.stable_id().as_str())
            }));
        }
    }
}

#[cfg(test)]
mod g4_platform_error_tests {
    use super::*;
    use axum::{Router, extract::DefaultBodyLimit, routing::post};
    use tower::ServiceExt;

    async fn accepted(IngressBody(body, _, _): IngressBody) -> String {
        body.len().to_string()
    }

    fn gemini_request(body: axum::body::Body) -> Request {
        let uri: axum::http::Uri = "/gemini/v1beta/models/gemini-test:generateContent"
            .parse()
            .unwrap();
        let protocol =
            crate::platform::downstream_protocol(crate::platform::Platform::Gemini).unwrap();
        let endpoint = protocol
            .resolve_endpoint(&axum::http::Method::POST, &uri)
            .unwrap();
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .body(body)
            .unwrap();
        request.extensions_mut().insert(endpoint);
        request
    }

    #[tokio::test]
    async fn gemini_body_limit_keeps_exact_boundary_and_public413() {
        let app = Router::new()
            .route("/gemini/v1beta/models/{*model}", post(accepted))
            .layer(DefaultBodyLimit::max(4));
        let exact = app
            .clone()
            .oneshot(gemini_request(axum::body::Body::from("1234")))
            .await
            .unwrap();
        assert_eq!(exact.status(), StatusCode::OK);
        let rejected = app
            .oneshot(gemini_request(axum::body::Body::from("12345")))
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(rejected.headers().contains_key("x-error-id"));
        let body = axum::body::to_bytes(rejected.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"]["code"], 413);
        assert_eq!(value["error"]["status"], "RESOURCE_EXHAUSTED");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with(crate::common::public_error::PUBLIC_INVALID_REQUEST_MESSAGE)
        );
        assert!(
            !std::str::from_utf8(&body)
                .unwrap()
                .contains(BODY_LIMIT_MESSAGE)
        );
    }

    #[tokio::test]
    async fn gemini_body_read_failure_hides_framework_error_text() {
        let app = Router::new().route("/gemini/v1beta/models/{*model}", post(accepted));
        let body = axum::body::Body::from_stream(futures::stream::once(async {
            Err::<Bytes, _>(std::io::Error::other("framework synthetic private detail"))
        }));
        let response = app.oneshot(gemini_request(body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["x-should-retry"], "false");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            !std::str::from_utf8(&body)
                .unwrap()
                .contains("framework synthetic private detail")
        );
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"]["status"], "INVALID_ARGUMENT");
    }
}

#[cfg(test)]
mod g4_body_rejection_usage_tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn gemini_body_limit_records_the_rendered_status_once() {
        use crate::common::{auth::RequestApiKeyStore, contracts::platform::Platform};
        use crate::gateway::admission::{
            RequestAdmissionController, RequestAdmissionMiddlewareState,
            request_admission_middleware,
        };
        let store = RequestApiKeyStore::new(["body-key"]);
        let identity = store.authenticate("body-key").unwrap();
        let recorder = std::sync::Arc::new(crate::usage::UsageRecorder::new(8));
        let controller = std::sync::Arc::new(RequestAdmissionController::new(
            crate::config::RequestAdmissionConfig::disabled(),
        ));
        let app = axum::Router::new()
            .route(
                "/gemini/v1beta/models/{*model}",
                axum::routing::post(|IngressBody(_, _, _): IngressBody| async { "unreachable" }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(4))
            .layer(axum::middleware::from_fn_with_state(
                RequestAdmissionMiddlewareState::new(
                    controller,
                    recorder.clone(),
                    Platform::Gemini,
                ),
                request_admission_middleware,
            ));
        let uri: axum::http::Uri = "/gemini/v1beta/models/gemini-test:generateContent"
            .parse()
            .unwrap();
        let endpoint = crate::platform::downstream_protocol(Platform::Gemini)
            .unwrap()
            .resolve_endpoint(&axum::http::Method::POST, &uri)
            .unwrap();
        let mut request = Request::builder()
            .method("POST")
            .uri(uri)
            .body(axum::body::Body::from("12345"))
            .unwrap();
        request.extensions_mut().insert(identity);
        request.extensions_mut().insert(endpoint);
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let rows = recorder
            .query(crate::usage::UsageRecordQuery::default())
            .records;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].platform, Platform::Gemini);
        assert_eq!(rows[0].error_status_code, Some(413));
        assert_eq!(
            rows[0].error_metadata.as_ref().unwrap()["reason"],
            "body_too_large"
        );
    }
}
