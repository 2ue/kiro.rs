pub(super) mod fields;
mod projection;
mod query;
pub(crate) use fields::{decode_snapshot, encode_snapshot, platform_index};

#[cfg(test)]
mod tests {
    use super::fields::{decode_snapshot, encode_snapshot};
    use crate::usage::UsageRecord;

    fn fixture() -> UsageRecord {
        serde_json::from_str(
            r#"
{
            "platform": "gemini",
            "routeId": 42,
            "configGeneration": 7,
            "accountCostUsd": 0.25,
            "id": "hash-snapshot-roundtrip",
            "createdAt": "2026-05-01T12:00:00Z",
            "endpoint": "/gemini/team/v1beta/models/x:generateContent",
            "stream": true,
            "model": "requested",
            "upstreamModel": "mapped",
            "upstreamResponseModel": "served",
            "modelResolutionSource": "route",
            "conversationId": "conversation",
            "requestApiKeyId": "key-id",
            "credentialId": 17,
            "credentialLabel": "credential",
            "status": "success",
            "usageSource": "upstream_metadata",
            "rawUsage": {
                "totalInputTokens": 10, "inputTokens": 8, "billableInputTokens": 8,
                "outputTokens": 4, "cacheReadInputTokens": 2,
                "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
                "cacheCreation1hInputTokens": 0
            },
            "rawUpstreamUsage": {"usageMetadata":{"promptTokenCount":10}},
            "totalInputTokens": 10, "compatInputTokens": 10, "billableInputTokens": 8,
            "outputTokens": 4, "cacheReadInputTokens": 2, "cacheCreationInputTokens": 0,
            "cacheCreation5mInputTokens": 0, "cacheCreation1hInputTokens": 0,
            "estimatedCostUsd": 0.4, "originalCostUsd": 0.3, "pricingAvailable": true,
            "pricingModel": "price-model", "durationMs": 120, "firstTokenLatencyMs": 25,
            "responseLatencyMs": 110,
            "latencyTrace": {"upstreamHeaderMs": 20, "chunksBeforeFirstOutput": 2},
            "simulated": false, "routeKind": "account", "routeSubtype": "account",
            "accountId": 93, "accountName": "target",
            "externalAttempts": [{
                "attempt": 1, "poolId": 93, "poolName": "target",
                "outboundModel": "mapped", "status": 200, "action": "success",
                "durationMs": 100, "rawUpstreamError": {
                    "source": "kept", "body": "upstream body",
                    "bodyBytes": 13, "truncated": false
                }
            }],
            "usageProjectionApplied": true,
            "accountBilling": {
                "rawUsageSource": "upstream_last",
                "rawUsage": {
                    "totalInputTokens": 10, "inputTokens": 8, "billableInputTokens": 8,
                    "outputTokens": 4, "cacheReadInputTokens": 2,
                    "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
                    "cacheCreation1hInputTokens": 0
                },
                "rawCostUsage": {
                    "totalInputTokens": 9, "inputTokens": 7, "billableInputTokens": 7,
                    "outputTokens": 3, "cacheReadInputTokens": 1,
                    "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
                    "cacheCreation1hInputTokens": 0
                },
                "shapedUsage": {
                    "totalInputTokens": 10, "inputTokens": 8, "billableInputTokens": 8,
                    "outputTokens": 4, "cacheReadInputTokens": 2,
                    "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
                    "cacheCreation1hInputTokens": 0
                },
                "reportedUsage": {
                    "totalInputTokens": 10, "inputTokens": 8, "billableInputTokens": 8,
                    "outputTokens": 4, "cacheReadInputTokens": 2,
                    "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
                    "cacheCreation1hInputTokens": 0
                },
                "rawCostUsd": 0.1, "shapedCostUsd": 0.2, "upliftedCostUsd": 0.25,
                "profitUsd": 0.15, "reportedCostUsd": 0.2, "billableCostUsd": 0.2,
                "costFloorDeltaUsd": 0.01, "costFloorApplied": true,
                "pricingAvailable": true, "pricingModel": "billing-price",
                "usageProjectionMode": "preserve", "usageEstimated": false
            },
            "errorType": "sample-error", "errorMessage": "bounded diagnostic",
            "errorStatusCode": 429, "errorId": "error-id",
            "errorMetadata": {"requestId":"redacted-id"},
            "rawUpstreamError": {
                "source":"provider", "body":"provider error",
                "bodyBytes":14, "truncated":false
            }, "payloadBreakdown":{"bytes":12}
}
"#,
        )
        .unwrap()
    }

    #[test]
    fn redis_usage_snapshot_roundtrips_fields_without_a_record_blob() {
        let mut expected = fixture();
        let billing = expected.account_billing.as_mut().unwrap();
        billing.raw_cost_present = false;
        billing.reported_cost_present = false;
        billing.raw_cost_usage_present = false;
        let mut fields = encode_snapshot(&expected).unwrap();
        assert!(
            !fields
                .iter()
                .any(|(key, _)| key == "data" || key == "record")
        );
        assert!(
            fields
                .iter()
                .any(|(key, _)| key == "accountBilling:rawCostUsd")
        );
        assert!(fields.iter().any(|(key, _)| key == "attempt:0:poolId"));
        assert!(fields.iter().any(|(key, _)| key == "totalInputTokens"));
        fields.push(("__fingerprint".to_owned(), "internal-only".to_owned()));
        let actual = decode_snapshot(fields.into_iter().collect()).unwrap();
        assert_eq!(actual.id, expected.id);
        assert_eq!(actual.platform, expected.platform);
        assert_eq!(actual.route_id, expected.route_id);
        assert_eq!(actual.config_generation, expected.config_generation);
        assert_eq!(actual.account_id, expected.account_id);
        assert_eq!(actual.credential_id, expected.credential_id);
        assert_eq!(actual.total_input_tokens, expected.total_input_tokens);
        assert_eq!(
            actual
                .account_billing
                .as_ref()
                .unwrap()
                .raw_cost_usage
                .input_tokens,
            7
        );
        assert!(!actual.account_billing.as_ref().unwrap().raw_cost_present);
        assert!(
            !actual
                .account_billing
                .as_ref()
                .unwrap()
                .reported_cost_present
        );
        assert!(
            !actual
                .account_billing
                .as_ref()
                .unwrap()
                .raw_cost_usage_present
        );
        assert_eq!(actual.external_attempts[0].pool_id, 93);
        assert_eq!(
            actual.external_attempts[0]
                .raw_upstream_error
                .as_ref()
                .unwrap()
                .source
                .as_str(),
            "kept"
        );
        assert_eq!(actual.raw_upstream_usage, expected.raw_upstream_usage);
        assert_eq!(actual.error_metadata, expected.error_metadata);
        assert_eq!(
            actual.latency_trace.as_ref().unwrap().upstream_header_ms,
            Some(20)
        );
    }

    #[test]
    fn redis_usage_snapshot_bounds_sparse_diagnostics_and_attempts() {
        let mut record = fixture();
        record.error_message = Some("x".repeat(140_000));
        let template = record.external_attempts[0].clone();
        record.external_attempts.resize(129, template);
        let fields = encode_snapshot(&record).unwrap();
        assert!(
            fields
                .iter()
                .any(|(key, value)| key == "incomplete" && value == "b:true")
        );
        assert!(!fields.iter().any(|(key, _)| key == "errorMessage"));
        let actual = decode_snapshot(fields.into_iter().collect()).unwrap();
        assert!(actual.external_attempts.is_empty());
    }

    #[test]
    fn redis_usage_snapshot_preserves_an_empty_attempt_list() {
        let mut record = fixture();
        record.external_attempts.clear();
        let fields = encode_snapshot(&record).unwrap();
        assert!(
            fields
                .iter()
                .any(|(key, value)| key == "attemptCount" && value == "n:0")
        );
        let actual = decode_snapshot(fields.into_iter().collect()).unwrap();
        assert!(actual.external_attempts.is_empty());
    }
}
