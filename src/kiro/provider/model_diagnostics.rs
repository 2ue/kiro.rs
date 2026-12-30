use super::*;
use crate::kiro::endpoint::{CliEndpoint, EndpointAuthKind, IdeEndpoint, endpoint_auth_kind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogSnapshot {
    pub checked_at: String,
    pub context_key: String,
    pub models: Vec<String>,
    pub claude_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCatalogProbe {
    pub source: String,
    pub origin: String,
    pub status: String,
    pub error_kind: Option<String>,
    pub http_sends: usize,
    pub current: Option<ModelCatalogSnapshot>,
    pub last_success: Option<ModelCatalogSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelAccessReport {
    pub credential_id: u64,
    pub credential_revision: u64,
    pub checked_at: String,
    pub api_region: String,
    pub kiro_version: String,
    pub context_key: String,
    pub sources: Vec<ModelCatalogProbe>,
    pub comparison: String,
    #[serde(default)]
    pub credential_changed: bool,
}

impl ModelAccessReport {
    pub fn retain_last_success(&mut self, previous: Option<&Self>) {
        for probe in &mut self.sources {
            probe.last_success = probe.current.clone().or_else(|| {
                previous
                    .and_then(|report| report.sources.iter().find(|p| p.source == probe.source))
                    .and_then(|p| p.last_success.clone().or_else(|| p.current.clone()))
            });
        }
        let ide = self
            .sources
            .iter()
            .find(|p| p.source == "ide")
            .and_then(|p| p.current.as_ref());
        let cli = self
            .sources
            .iter()
            .find(|p| p.source == "cli")
            .and_then(|p| p.current.as_ref());
        self.comparison = match (ide, cli) {
            (Some(ide), Some(cli)) if ide.models == cli.models => "same_catalog",
            (Some(ide), Some(cli)) if ide.claude_present && !cli.claude_present => {
                "claude_only_in_ide"
            }
            (Some(ide), Some(cli)) if !ide.claude_present && cli.claude_present => {
                "claude_only_in_cli"
            }
            (Some(_), Some(_)) => "different_catalogs",
            _ => "inconclusive",
        }
        .to_string();
    }
}

fn probe_error_kind(error: &anyhow::Error) -> &'static str {
    let text = error.to_string();
    if text.contains("protocol_error") {
        "protocol_error"
    } else if text.contains("budget exhausted") {
        "send_budget_exhausted"
    } else if text.contains("upstream_status=401") || text.contains("upstream_status=403") {
        "auth_or_access_denied"
    } else if text.contains("upstream_status=429") {
        "rate_limited"
    } else if text.contains("upstream_timeout") {
        "timeout"
    } else if text.contains("upstream_status=") {
        "upstream_http_error"
    } else {
        "transport_or_local_error"
    }
}

impl KiroProvider {
    pub async fn diagnose_model_access(&self, id: u64) -> anyhow::Result<ModelAccessReport> {
        let mut config = self
            .token_manager
            .runtime_config_snapshot()
            .as_ref()
            .clone();
        let version = config.effective_kiro_version();
        config.pin_kiro_version_for_request(version.clone());
        let ctx = self
            .token_manager
            .acquire_context_for_credential_with_version(id, Some(&version))
            .await
            .map_err(|_| anyhow::anyhow!("diagnostic_token_unavailable"))?;
        let machine = machine_id::generate_from_credentials(&ctx.credentials, &config);
        let controller = self.token_manager.auxiliary_concurrency_controller();
        let _permit = controller.try_acquire(AuxiliaryConcurrencyKind::ModelDiscovery)?;
        let region = ctx.credentials.effective_api_region(&config).to_string();
        let context_key = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(
                ctx.credentials.storage_revision,
                &region,
                &version,
                endpoint_auth_kind(&ctx.credentials) as u8,
                resolve_models_profile_arn(&ctx.credentials, &config),
                &config.kiro_upstream_base_url,
            ))?)
        );
        let mut report = ModelAccessReport {
            credential_id: id,
            credential_revision: ctx.credentials.storage_revision,
            checked_at: Utc::now().to_rfc3339(),
            api_region: region,
            kiro_version: version,
            context_key: context_key.clone(),
            sources: Vec::new(),
            comparison: "inconclusive".into(),
            credential_changed: false,
        };
        let mut budget = ModelDiscoverySendBudget::new();
        let endpoints: [(Arc<dyn KiroEndpoint>, &str); 2] = [
            (Arc::new(IdeEndpoint), "AI_EDITOR"),
            (Arc::new(CliEndpoint::new()), "KIRO_CLI"),
        ];
        let auth_kind = endpoint_auth_kind(&ctx.credentials);
        for (endpoint, origin) in endpoints {
            let mut probe = ModelCatalogProbe {
                source: endpoint.name().into(),
                origin: origin.into(),
                status: "error".into(),
                error_kind: None,
                http_sends: 0,
                current: None,
                last_success: None,
            };
            if auth_kind == EndpointAuthKind::Unknown
                || (endpoint.name() == "ide" && !endpoint.supports_auth_kind(auth_kind))
            {
                probe.status = "unsupported".into();
                report.sources.push(probe);
                continue;
            }
            // Each source owns half the shared send ceiling; one endless catalog cannot starve the other.
            let before = budget.consumed;
            budget.limit =
                (before + MODEL_DISCOVERY_MAX_HTTP_SENDS / 2).min(MODEL_DISCOVERY_MAX_HTTP_SENDS);
            let routes = vec![(endpoint, None)];
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                self.list_models_on_routes(&ctx, &config, &machine, &routes, &mut budget),
            )
            .await;
            probe.http_sends = budget.consumed - before;
            match result {
                Ok(Ok(models)) => {
                    let mut ids = models.into_iter().map(|m| m.model_id).collect::<Vec<_>>();
                    ids.sort();
                    ids.dedup();
                    if ids.len() > 2048 || ids.iter().any(|id| id.len() > 256) {
                        probe.error_kind = Some("catalog_too_large".into());
                    } else {
                        probe.status = "success".into();
                        probe.current = Some(ModelCatalogSnapshot {
                            checked_at: Utc::now().to_rfc3339(),
                            context_key: context_key.clone(),
                            claude_present: ids
                                .iter()
                                .any(|id| id.to_ascii_lowercase().contains("claude")),
                            models: ids,
                        });
                    }
                }
                Ok(Err(error)) => probe.error_kind = Some(probe_error_kind(&error).into()),
                Err(_) => probe.error_kind = Some("timeout".into()),
            }
            report.sources.push(probe);
        }
        report.retain_last_success(None);
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_error_classification_never_returns_raw_error() {
        for (raw, expected) in [
            ("protocol_error; body_preview=secret", "protocol_error"),
            ("upstream_status=403 token=secret", "auth_or_access_denied"),
            ("upstream_status=429", "rate_limited"),
            (
                "HTTP send budget exhausted (10/10)",
                "send_budget_exhausted",
            ),
            ("https://secret@host", "transport_or_local_error"),
        ] {
            assert_eq!(probe_error_kind(&anyhow::anyhow!(raw)), expected);
        }
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::http_client::ProxyConfig;
    use axum::{
        Json, Router,
        extract::{Query, State},
        http::{HeaderMap, Method},
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    #[derive(Clone, Default)]
    struct FakeState {
        requests: Arc<Mutex<Vec<(String, String, String)>>>,
        mode: Arc<Mutex<String>>,
    }

    async fn catalog(
        State(state): State<FakeState>,
        Query(query): Query<BTreeMap<String, String>>,
        method: Method,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> Json<Value> {
        let origin = query.get("origin").cloned().unwrap_or_default();
        let token = headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(token, "Bearer diagnostic-test-token");
        let api_key = headers
            .get("tokentype")
            .is_some_and(|value| value == "API_KEY");
        if api_key {
            assert!(!query.contains_key("profileArn"));
        } else {
            assert!(query.get("profileArn").unwrap().contains("MODELTEST"));
        }
        if origin == "KIRO_CLI" {
            assert_eq!(method, Method::POST);
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["origin"], "KIRO_CLI");
            if api_key {
                assert!(parsed.get("profileArn").is_none());
            } else {
                assert_eq!(parsed["profileArn"], query["profileArn"]);
            }
            assert_eq!(
                headers["x-amz-target"],
                "KiroControlPlaneBearerService.ListAvailableModels"
            );
        } else {
            assert_eq!(origin, "AI_EDITOR");
            assert_eq!(method, Method::GET);
        }
        state.requests.lock().push((
            origin.clone(),
            token,
            query.get("nextToken").cloned().unwrap_or_default(),
        ));
        let mode = state.mode.lock().clone();
        if mode == "invalid" && origin == "KIRO_CLI" {
            return Json(json!({"models":null,"secret":"never expose"}));
        }
        if mode == "endless" {
            return Json(
                json!({"models":[{"modelId":"partial-model"}],"nextToken":uuid::Uuid::new_v4().to_string()}),
            );
        }
        if mode == "empty" {
            return Json(json!({"models":[]}));
        }
        if !query.contains_key("nextToken") {
            Json(json!({"models":[{"modelId":"common-model"}],"nextToken":"page-two"}))
        } else {
            Json(
                json!({"models":[{"modelId":if origin == "AI_EDITOR" {"claude-sonnet-4"} else {"cli-other"}}]}),
            )
        }
    }

    #[tokio::test]
    async fn model_diagnostics_same_identity_sources_last_good_and_bounded_pagination() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = FakeState::default();
        let router = Router::new()
            .route("/ListAvailableModels", get(catalog))
            .route("/", post(catalog))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = super::super::tests::fake_model_discovery_provider(
            &format!("http://{address}"),
            ["diagnostic-test-token".into()],
        );
        let first = provider.diagnose_model_access(1).await.unwrap();
        assert_eq!(first.comparison, "claude_only_in_ide");
        assert_eq!(first.sources[0].http_sends, 2);
        assert_eq!(first.sources[1].http_sends, 2);
        assert_eq!(state.requests.lock().len(), 4);
        assert_eq!(first.sources[0].current.as_ref().unwrap().models.len(), 2);
        *state.mode.lock() = "invalid".into();
        let mut failed = provider.diagnose_model_access(1).await.unwrap();
        failed.retain_last_success(Some(&first));
        assert_eq!(failed.comparison, "inconclusive");
        assert!(failed.sources[1].current.is_none());
        assert_eq!(
            failed.sources[1].last_success.as_ref().unwrap().models,
            first.sources[1].current.as_ref().unwrap().models
        );
        assert!(
            !serde_json::to_string(&failed)
                .unwrap()
                .contains("never expose")
        );
        *state.mode.lock() = "endless".into();
        let endless = provider.diagnose_model_access(1).await.unwrap();
        assert_eq!(
            endless.sources.iter().map(|p| p.http_sends).sum::<usize>(),
            20
        );
        assert!(endless.sources.iter().all(
            |p| p.current.is_none() && p.error_kind.as_deref() == Some("send_budget_exhausted")
        ));
        *state.mode.lock() = "empty".into();
        let empty = provider.diagnose_model_access(1).await.unwrap();
        assert_eq!(empty.comparison, "same_catalog");
        assert!(empty.sources.iter().all(|p| {
            p.current
                .as_ref()
                .is_some_and(|s| s.models.is_empty() && !s.claude_present)
        }));
        assert_eq!(
            provider.token_manager.runtime_config().default_endpoint,
            "cli"
        );
        assert!(
            provider
                .token_manager
                .model_access_review_snapshot(1)
                .is_some()
        );
        let runtime = provider.token_manager.runtime_snapshot_for_ids(&[1]);
        assert_eq!(runtime.entries.len(), 1);
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(format!("http://{address}"));
        let manager = Arc::new(
            MultiTokenManager::new(
                config,
                vec![KiroCredentials {
                    id: Some(1),
                    kiro_api_key: Some("diagnostic-test-token".into()),
                    auth_method: Some("api_key".into()),
                    endpoint: Some("cli".into()),
                    profile_arn: Some(
                        "arn:aws:codewhisperer:us-east-1:123456789012:profile/MODELTEST".into(),
                    ),
                    ..Default::default()
                }],
                None,
                None,
                false,
            )
            .unwrap(),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("cli".into(), Arc::new(CliEndpoint::new()));
        let api_provider = KiroProvider::with_proxy(
            manager,
            Some(ProxyConfig::new(ProxyConfig::DIRECT)),
            endpoints,
            "cli".into(),
        );
        let api_report = api_provider.diagnose_model_access(1).await.unwrap();
        assert_eq!(api_report.sources[0].status, "unsupported");
        assert_eq!(api_report.sources[0].http_sends, 0);
        assert_eq!(api_report.sources[1].status, "success");
        assert_eq!(api_report.comparison, "inconclusive");
        server.abort();
        let _ = server.await;
    }
}
