//! Read-only fee receipts for an explicitly opted-in receiving gateway.
//! The inference response remains an error/refusal and its token counts remain real.
use super::{envelope, middleware::AppState};
use crate::common::auth::RequestApiKeyIdentity;
use axum::{
    Extension, Json,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

async fn receipt(
    pool: &sqlx::PgPool,
    request_id: &str,
    key_id: &str,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    Ok(sqlx::query_as::<_,(String,serde_json::Value)>("SELECT id,data->'handlingFee' FROM screening_incidents WHERE request_id=$1 AND request_key_id=$2 AND jsonb_typeof(data->'handlingFee')='object' ORDER BY created_at,id LIMIT 1")
        .bind(request_id).bind(key_id).fetch_optional(pool).await?
        .map(|(id,fee)|json!({"requestId":request_id,"receiptId":id,"fee":fee})))
}

pub(crate) async fn lookup_receipt(
    State(state): State<AppState>,
    identity: Option<Extension<RequestApiKeyIdentity>>,
    Path(request_id): Path<String>,
) -> Response {
    let Some(Extension(identity)) = identity else {
        return envelope::error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "A request API key is required.",
        );
    };
    if request_id.len() > 128
        || !request_id.starts_with("req_")
        || !request_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            "No handling-fee receipt exists for this request.",
        );
    }
    let Some(pool) = state
        .kiro_provider
        .as_ref()
        .and_then(|provider| provider.screening_pool())
    else {
        return envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Fee receipt storage is unavailable.",
        );
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        receipt(&pool, &request_id, &identity.stable_id()),
    )
    .await;
    let mut response = match result {
        Ok(Ok(Some(receipt))) => (StatusCode::OK, Json(receipt)).into_response(),
        Ok(Ok(None)) => envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            "No handling-fee receipt exists for this request.",
        ),
        _ => envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Fee receipt storage is unavailable.",
        ),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) async fn receipt_hint(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let inference = request.method() == axum::http::Method::POST
        && ["/messages", "/chat/completions", "/responses"]
            .iter()
            .any(|suffix| request.uri().path().ends_with(suffix));
    let enabled = inference
        && state.kiro_provider.as_ref().is_some_and(|provider| {
            let config = provider.runtime_config_snapshot();
            let fee = &config.request_screening.session_protection.handling_fee;
            fee.enabled && fee.amount_units().is_ok_and(|amount| amount > 0)
        });
    let mut response = next.run(request).await;
    if enabled {
        response
            .headers_mut()
            .insert("x-policy-fee-lookup", HeaderValue::from_static("v1"));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        anthropic::session_protection::ProtectionContext, kiro::model::events::MetadataEvent,
        model::request_screening::SessionProtectionConfig,
    };

    #[test]
    fn handling_fee_amounts_use_fixed_precision_and_reject_invalid_values() {
        use crate::model::request_screening::UpstreamHandlingFeeConfig as Fee;
        for (text, expected) in [
            ("0", 0),
            ("0.00000001", 1),
            ("0.05", 5_000_000),
            ("12.345", 1_234_500_000),
            ("1000", 100_000_000_000),
        ] {
            assert_eq!(
                Fee {
                    enabled: true,
                    amount_usd: text.into()
                }
                .amount_units()
                .unwrap(),
                expected
            );
        }
        for text in [
            "-1",
            "NaN",
            "1e3",
            "1000.00000001",
            "0.000000001",
            "1.2.3",
            "美元1",
        ] {
            assert!(
                Fee {
                    enabled: true,
                    amount_usd: text.into()
                }
                .amount_units()
                .is_err()
            );
        }
        assert!(!Fee::default().enabled);
    }

    #[tokio::test]
    async fn handling_fee_receipt_is_independent_key_scoped_and_coalesces_account_retries() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let mut policy = SessionProtectionConfig {
            enabled: false,
            ..Default::default()
        };
        policy.handling_fee.enabled = true;
        policy.handling_fee.amount_usd = "0.05".into();
        policy.upstream_error_markers = vec!["model_access_restricted".into()];
        let body = bytes::Bytes::from_static(
            br#"{"messages":[{"role":"user","content":"ordinary request"}]}"#,
        );
        let context = ProtectionContext::new(
            store.pool().clone(),
            policy,
            &axum::http::HeaderMap::new(),
            body,
            "/v1/messages".into(),
            Some("payer-a".into()),
            Some("测试渠道".into()),
            None,
            &json!({}),
        )
        .unwrap();
        let metadata = MetadataEvent::from_upstream_error(
            "error",
            "model_access_restricted",
            "model_access_restricted",
        )
        .unwrap();
        for credential in [10, 11, 10] {
            context
                .upstream(
                    "req_feetest",
                    credential,
                    Some(format!("账号{credential}")),
                    &metadata,
                )
                .await
                .unwrap();
        }
        assert!(context.existing_block().await.unwrap().is_none());
        let first = receipt(store.pool(), "req_feetest", "payer-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first["fee"]["amountUnits"], 5_000_000);
        assert_eq!(first["fee"]["rawTokenUsageUnchanged"], true);
        assert!(
            receipt(store.pool(), "req_feetest", "payer-b")
                .await
                .unwrap()
                .is_none()
        );
        let again = receipt(store.pool(), "req_feetest", "payer-a")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            first, again,
            "multiple account incidents yield one stable receipt"
        );
        assert!(!first.to_string().contains("ordinary request"));
    }
}
