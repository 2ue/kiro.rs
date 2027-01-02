//! Exercise the production Messages router, scheduler, slot UDS protocol, and
//! external pool with local upstreams. No Docker daemon or live credentials.
use super::*;
use crate::kiro::slots::{
    SlotPool,
    bus::{SlotChatRequest, SlotStreamFrame as Frame, encode_chunked_frames},
    storage,
};
use crate::model::{config::ExternalPoolRouteMode as Route, model_support::ModelFilterMode};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const SONNET: &str = "claude-sonnet-5";
const HAIKU: &str = "claude-haiku-4-5";
const OPUS: &str = "claude-opus-5-5";
const PATH: &str = "/cc/v1/messages";

#[derive(Default, Clone)]
struct MockBus {
    hits: Arc<StdMutex<Vec<(u64, String)>>>,
    errors: Arc<StdMutex<HashMap<u64, &'static str>>>,
    hold: Arc<AtomicBool>,
    release: Arc<tokio::sync::Notify>,
}

impl MockBus {
    fn listen(&self, dir: &std::path::Path, id: u64) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(dir.join(format!("slot-{id}.sock"))).unwrap();
        let bus = self.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let bus = bus.clone();
                tokio::spawn(async move {
                    let (reader, mut writer) = socket.into_split();
                    let mut reader = BufReader::new(reader);
                    let mut size = 0;
                    let mut line = String::new();
                    // A revoked selection can close the socket before the first byte.
                    if reader.read_line(&mut line).await.unwrap() == 0 {
                        return;
                    }
                    assert!(line.starts_with("POST /internal/v1/chat "));
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).await.unwrap() == 0 {
                            return;
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            size = n.trim().parse().unwrap();
                        }
                    }
                    let mut bytes = vec![0u8; size];
                    reader.read_exact(&mut bytes).await.unwrap();
                    let chat: SlotChatRequest = serde_json::from_slice(&bytes).unwrap();
                    bus.hits.lock().unwrap().push((id, chat.model));
                    let error = bus.errors.lock().unwrap().get(&id).copied();
                    if error == Some("no_headers") {
                        bus.release.notified().await;
                        return;
                    }
                    if error == Some("busy") {
                        let _ = writer
                            .write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    }
                    if writer
                        .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let release = bus.release.notified();
                    if bus.hold.load(Ordering::Acquire) {
                        release.await;
                    }
                    let mut frames = vec![Frame::Session {
                        cli_session: format!("session-{id}"),
                    }];
                    if let Some(kind) = error {
                        if kind == "partial" {
                            frames.push(Frame::Text {
                                text: "partial".into(),
                            });
                        }
                        frames.push(Frame::Error {
                            kind: "acp_error".into(),
                            message: Some(kind.into()),
                        });
                    } else {
                        frames.push(Frame::Text {
                            text: format!("slot-ok-{id}"),
                        });
                        frames.push(Frame::End {
                            cli_exit_code: 0,
                            cli_session: None,
                            stop_reason: Some("end_turn".into()),
                        });
                    }
                    let _ = writer.write_all(&encode_chunked_frames(&frames)).await;
                });
            }
        })
    }
    fn seen(&self) -> Vec<(u64, String)> {
        self.hits.lock().unwrap().clone()
    }
    fn resume(&self) {
        self.hold.store(false, Ordering::Release);
        self.release.notify_waiters();
    }
}

struct Fixture {
    app: Router,
    bus: MockBus,
    slots: Arc<SlotPool>,
    manager: Arc<MultiTokenManager>,
    recorder: Arc<UsageRecorder>,
    local: HandlerEventStreamFaultUpstream,
    external: ExternalMessagesUpstream,
    postgres: Arc<PostgresStore>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    dir: std::path::PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl Fixture {
    async fn new(
        count: u64,
        configure: impl FnOnce(&mut Config, &mut [KiroCredentials]),
    ) -> Option<Self> {
        Self::with_mode(count, ExternalPoolRequestBodyMode::Normalized, configure).await
    }
    async fn with_mode(
        count: u64,
        mode: ExternalPoolRequestBodyMode,
        configure: impl FnOnce(&mut Config, &mut [KiroCredentials]),
    ) -> Option<Self> {
        Self::with_scheduler(count, mode, None, configure).await
    }
    async fn with_scheduler(
        count: u64,
        mode: ExternalPoolRequestBodyMode,
        redis: Option<Arc<RedisStore>>,
        configure: impl FnOnce(&mut Config, &mut [KiroCredentials]),
    ) -> Option<Self> {
        let local =
            HandlerEventStreamFaultUpstream::start(HandlerEventStreamFault::NonStreamSmallBody)
                .await;
        let external = ExternalMessagesUpstream::start().await;
        let (pools, postgres) =
            test_external_pool_manager_with_store_for_handlers(&external.base_url, mode).await?;
        let dir = std::env::temp_dir().join(format!("vm-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        let mut config = Config::default();
        config.kiro_upstream_base_url = Some(local.base_url.clone());
        config.credential_dispatch_max_wait_secs = 1;
        config.dispatch_max_queued_requests = 1;
        config.credential_max_concurrent_requests = 8;
        config.credential_retry_max_attempts = 3;
        config.slots.enabled = true;
        config.slots.auto_mint_api_key = false;
        config.slots.require_egress_proxy = false;
        config.slots.max_concurrent_per_slot = 1;
        config.slots.socket_dir = dir.to_string_lossy().into_owned();
        config.slots.state_dir = config.slots.socket_dir.clone();
        config.external_pools.external_pools_enabled = true;
        config.external_pools.fallback_on_unsupported_model = true;
        config.external_pools.local_pool_preflight_enabled = true;
        config.external_pools.external_direct_policy_enabled = false;
        config.model_resolution_mode = ModelResolutionMode::AliasOnly;
        let mut credentials: Vec<_> = (1..=count)
            .map(|id| KiroCredentials {
                id: Some(id),
                email: Some(format!("vm-mock-{id}")),
                access_token: Some(format!("mock-{id}")),
                profile_arn: Some(format!(
                    "arn:aws:codewhisperer:us-east-1:123456789012:profile/TEST_{id}"
                )),
                expires_at: Some((Utc::now() + chrono::Duration::hours(2)).to_rfc3339()),
                auth_method: Some("social".into()),
                ..Default::default()
            })
            .collect();
        configure(&mut config, &mut credentials);
        postgres.save_credentials(&credentials).await.unwrap();
        let bus = MockBus::default();
        let mut tasks = vec![];
        for c in credentials.iter().filter(|c| c.is_vm_enabled()) {
            let id = c.id.unwrap();
            let folder = dir.join(id.to_string());
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("internal.token"), "mock").unwrap();
            storage::upsert_slot(
                postgres.pool(),
                id,
                &format!("mock-{id}"),
                "mock",
                "mock",
                None,
                &json!({}),
                "v1",
                "running",
                "on",
                None,
            )
            .await
            .unwrap();
            tasks.push(bus.listen(&dir, id));
        }
        let manager = Arc::new(
            MultiTokenManager::new_with_stores(
                config.clone(),
                credentials,
                None,
                None,
                false,
                None,
                redis,
            )
            .unwrap(),
        );
        let mut endpoints: HashMap<String, Arc<dyn KiroEndpoint>> = HashMap::new();
        endpoints.insert("ide".into(), Arc::new(IdeEndpoint));
        let provider = Arc::new(KiroProvider::with_proxy(
            manager.clone(),
            Some(ProxyConfig::new(ProxyConfig::DIRECT)),
            endpoints,
            "ide".into(),
        ));
        let slots = Arc::new(SlotPool::new(
            manager.clone(),
            postgres.clone(),
            provider.clone(),
            &config.slots,
        ));
        slots.refresh_states_from_db().await.unwrap();
        let recorder = Arc::new(UsageRecorder::new(1000));
        let app = create_router_with_provider(
            AnthropicRouterDependencies {
                request_api_keys: Arc::new(RequestApiKeyStore::new(["b07-handler-key"])),
                request_admission: Arc::new(RequestAdmissionController::new(
                    RequestAdmissionConfig::disabled(),
                )),
                kiro_provider: Some(provider),
                usage_recorder: recorder.clone(),
                prompt_cache: Arc::new(PromptCacheTracker::default()),
                prompt_cache_creation_controller: Arc::new(PromptCacheCreationController::default()),
                pricing_catalog: Arc::new(PricingCatalog::new()),
                model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
                external_pool_manager: Some(pools),
                slot_pool: Some(slots.clone()),
            },
            AnthropicRouterConfig::from_runtime_config(&config),
        );
        Some(Self {
            app,
            bus,
            slots,
            manager,
            recorder,
            local,
            external,
            postgres,
            tasks,
            dir,
        })
    }
    fn call(
        &self,
        model: &str,
        stream: bool,
    ) -> impl Future<Output = (StatusCode, String, String)> + Send + use<> {
        self.call_path(PATH, model, stream)
    }
    fn call_path(
        &self,
        path: &str,
        model: &str,
        stream: bool,
    ) -> impl Future<Output = (StatusCode, String, String)> + Send + use<> {
        let app = self.app.clone();
        let request = multimodal_handler_request(
            path,
            json!({"model":model,"max_tokens":128,"stream":stream,
            "messages":[{"role":"user","content":"vm dispatch test"}],
            "metadata":{"user_id":"user_mock_session_vmrouting"}})
            .to_string(),
        );
        async move {
            tokio::time::timeout(Duration::from_secs(5), async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let id = response_request_id(&response);
                let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                (status, id, String::from_utf8(bytes.to_vec()).unwrap())
            })
            .await
            .expect("bounded dispatch")
        }
    }
    async fn finish(&self) {
        let snapshot = self.manager.summary_snapshot();
        assert_eq!(
            (snapshot.global_in_flight_requests, snapshot.queued_requests),
            (0, 0)
        );
        assert!(
            self.slots
                .list_slot_views()
                .await
                .unwrap()
                .iter()
                .all(|s| s.in_flight == 0)
        );
        self.postgres.drop_test_schema().await.unwrap();
    }
}

#[test]
fn models_routes_and_sticky_revalidation() {
    run_handler_fixture_on_large_stack_thread("vm-models", || async {
        let Some(f) = Fixture::new(3, |_, c| {
            c[0].supported_models = vec![HAIKU.into()];
            c[1].supported_models = vec![OPUS.into(), SONNET.into()];
            c[1].route_mode = Route::AllowList;
            c[1].route_rules = vec!["/cc".into()];
            c[2].supported_models = vec![SONNET.into()];
            c[2].route_mode = Route::DenyList;
            c[2].route_rules = vec!["/cc".into()];
        })
        .await
        else {
            return;
        };
        for (model, wire, id, stream) in [
            (HAIKU, "claude-haiku-4.5", 1, false),
            (SONNET, SONNET, 2, true),
            (OPUS, "claude-opus-5.5", 2, false),
        ] {
            let (status, rid, body) = f.call(model, stream).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(f.bus.seen().last(), Some(&(id, wire.to_string())), "{body}");
            assert!(body.contains(&format!("slot-ok-{id}")), "{body}");
            let record = usage_record_for_request(&f.recorder, &rid);
            assert_eq!(record.credential_id, Some(id));
        }
        f.manager
            .set_credential_route_policy(2, Route::AllowList, vec!["/other".into()])
            .unwrap();
        let (status, _, body) = f.call(SONNET, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.bus.seen().len(), 3);
        assert_eq!(f.external.state.hits(), 1);
        assert_eq!(f.local.hits(), 0);
        f.finish().await;
    });
}

#[test]
fn no_model_or_disabled_never_sends_local() {
    run_handler_fixture_on_large_stack_thread("vm-no-model", || async {
        let Some(f) = Fixture::new(3, |_, c| {
            c[0].supported_models = vec![HAIKU.into()];
            c[1].supported_models = vec![OPUS.into(), SONNET.into()];
            c[1].model_filter_mode = ModelFilterMode::Denylist;
            c[2].disabled = true;
        })
        .await
        else {
            return;
        };
        for (model, stream) in [(OPUS, true), (SONNET, false)] {
            let (status, rid, body) = f.call(model, stream).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(f.bus.seen(), vec![]);
            let record = usage_record_for_request(&f.recorder, &rid);
            let a = record.latency_trace.unwrap().inference_attempts.unwrap();
            assert_eq!((a.local_attempts, a.external_attempts), (0, 1));
        }
        assert_eq!(f.external.state.hits(), 2);
        assert_eq!(f.local.hits(), 0);
        f.finish().await;
    });
}

impl Fixture {
    async fn until(&self, condition: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "missed state, bus {:?}, http {}, external {}, queued {}",
                self.bus.seen(),
                self.local.hits(),
                self.external.state.hits(),
                self.manager.summary_snapshot().queued_requests
            )
        });
    }
    async fn hold_slot(&self) -> tokio::task::JoinHandle<(StatusCode, String, String)> {
        self.bus.hold.store(true, Ordering::Release);
        let first = tokio::spawn(self.call(HAIKU, false));
        self.until(|| !self.bus.seen().is_empty()).await;
        first
    }
}

#[test]
fn busy_sticky_overflows_without_wait_and_recovers() {
    run_handler_fixture_on_large_stack_thread("vm-overflow", || async {
        let Some(f) = Fixture::new(2, |_, c| c[1].supported_models = vec![OPUS.into()]).await
        else {
            return;
        };
        let first = f.hold_slot().await;
        for stream in [true, false] {
            let (status, rid, body) = f.call(HAIKU, stream).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(f.bus.seen().len(), 1);
            assert_eq!(f.manager.summary_snapshot().queued_requests, 0);
            let a = usage_record_for_request(&f.recorder, &rid)
                .latency_trace
                .unwrap()
                .inference_attempts
                .unwrap();
            assert_eq!((a.local_attempts, a.external_attempts), (0, 1));
        }
        f.bus.resume();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        assert!(f.call(HAIKU, true).await.2.contains("slot-ok-1"));
        assert_eq!(f.external.state.hits(), 2);
        assert_eq!(f.local.hits(), 0);
        f.finish().await;
    });
}

#[test]
fn local_queue_wakes_rejects_full_and_cleans_cancelled_waiters() {
    run_handler_fixture_on_large_stack_thread("vm-wait", || async {
        let Some(f) = Fixture::new(1, |config, _| {
            config.external_pools.fallback_on_local_capacity_exhausted = false;
            config.credential_dispatch_max_wait_secs = 3;
        })
        .await
        else {
            return;
        };
        let first = f.hold_slot().await;
        let cancelled = tokio::spawn(f.call(HAIKU, false));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        cancelled.abort();
        let _ = cancelled.await;
        f.until(|| f.manager.summary_snapshot().queued_requests == 0)
            .await;
        let queued = tokio::spawn(f.call(HAIKU, true));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        let (status, _, body) = f.call(HAIKU, false).await;
        assert!(matches!(status.as_u16(), 429 | 503), "{status}: {body}");
        assert_eq!(f.bus.seen().len(), 1);
        f.bus.resume();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        assert!(queued.await.unwrap().2.contains("slot-ok-1"));
        assert_eq!(f.bus.seen().len(), 2);
        assert_eq!((f.local.hits(), f.external.state.hits()), (0, 0));
        f.finish().await;
    });
}

#[test]
fn external_model_ineligible_waits_locally_and_times_out_without_bypass() {
    run_handler_fixture_on_large_stack_thread("vm-queue-timeout", || async {
        let Some(f) = Fixture::new(1, |_, _| {}).await else {
            return;
        };
        let pool = f
            .postgres
            .list_external_pools(false)
            .await
            .unwrap()
            .remove(0);
        f.postgres
            .update_external_pool(
                pool.id,
                crate::external_pool::UpdateExternalPoolRequest {
                    supported_models: Some(vec![OPUS.into()]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let first = f.hold_slot().await;
        let queued = tokio::spawn(f.call(HAIKU, false));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        let (status, _, body) = queued.await.unwrap();
        assert!(
            matches!(status.as_u16(), 429 | 503 | 504),
            "{status}: {body}"
        );
        assert_eq!(f.bus.seen().len(), 1);
        assert_eq!((f.local.hits(), f.external.state.hits()), (0, 0));
        f.bus.resume();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        f.finish().await;
    })
}

#[test]
fn tier_default_explicit_override_unknown_and_disabled() {
    run_handler_fixture_on_large_stack_thread("vm-tiers", || async {
        let Some(f) = Fixture::new(3, |config, c| {
            config.subscription_model_lists.insert(
                "free".to_string(),
                crate::model::config::SubscriptionModelList {
                    models: vec![HAIKU.into()],
                    ..Default::default()
                },
            );
            c[0].subscription_title = Some("KIRO FREE".into());
            c[1].subscription_title = Some("KIRO FREE".into());
            c[1].supported_models = vec![SONNET.into()];
            c[2].subscription_title = Some("KIRO PRO".into());
            c[2].disabled = true;
        })
        .await
        else {
            return;
        };
        for (model, id) in [(HAIKU, 1), (SONNET, 2)] {
            let (status, _, body) = f.call(model, false).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains(&format!("slot-ok-{id}")), "{body}");
        }
        f.manager.set_disabled(3, false).unwrap();
        assert!(f.call(OPUS, false).await.2.contains("slot-ok-3"));
        for id in 1..=3 {
            f.manager.set_disabled(id, true).unwrap();
        }
        assert_eq!(f.call(HAIKU, true).await.0, StatusCode::OK);
        assert_eq!(f.external.state.hits(), 1);
        assert_eq!(f.bus.seen().len(), 3);
        f.finish().await;
    })
}

#[test]
fn policy_controls_external_direct_blocked_local_and_no_fallback() {
    run_handler_fixture_on_large_stack_thread("vm-policy", || async {
        for scenario in 0..5 {
            let Some(f) = Fixture::new(1, |config, c| {
                let pools = &mut config.external_pools;
                match scenario {
                    0 => {
                        pools.external_direct_policy_enabled = true;
                        pools.direct_external_model_rules = vec![HAIKU.into()];
                    }
                    1 => {
                        pools.local_pool_route_mode = Route::DenyList;
                        pools.local_pool_route_rules = vec!["/cc".into()];
                    }
                    2 => {
                        c[0].supported_models = vec![OPUS.into()];
                        pools.fallback_on_unsupported_model = false;
                    }
                    3 => {
                        c[0].disabled = true;
                        pools.fallback_on_no_available_credentials = false;
                    }
                    _ => {
                        c[0].route_mode = Route::AllowList;
                        c[0].route_rules = vec!["/blocked".into()];
                        pools.external_pool_route_mode = Route::DenyList;
                        pools.external_pool_route_rules = vec!["/cc".into()];
                    }
                }
            })
            .await
            else {
                return;
            };
            let (status, _, body) = f.call(HAIKU, false).await;
            assert_eq!(status.is_success(), scenario < 2, "{scenario}: {body}");
            assert_eq!(
                f.external.state.hits(),
                usize::from(scenario < 2),
                "case {scenario}"
            );
            assert_eq!(f.bus.seen().len(), 0, "case {scenario}");
            assert_eq!(f.local.hits(), 0);
            f.finish().await;
        }
    });
}

#[test]
fn mixed_http_and_vm_accounts_and_tools_obey_route_and_model() {
    run_handler_fixture_on_large_stack_thread("vm-mixed", || async {
        let Some(f) = Fixture::new(2, |_, c| {
            c[0].supported_models = vec![OPUS.into()];
            c[1].vm_enabled = Some(false);
            c[1].supported_models = vec![HAIKU.into()];
        })
        .await
        else {
            return;
        };
        let (_, _, body) = f.call(HAIKU, false).await;
        assert!(body.contains("recovered-ok"), "{body}");
        assert_eq!(f.local.hits(), 1);
        assert!(f.bus.seen().is_empty());
        assert!(f.call(OPUS, true).await.2.contains("slot-ok-1"));
        let req = multimodal_handler_request(
            PATH,
            json!({"model":OPUS,"max_tokens":128,"messages":[{"role":"user","content":"hello"}],
            "tools":[{"name":"read","input_schema":{"type":"object","properties":{}}}]})
            .to_string(),
        );
        let response = f.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            (f.local.hits(), f.bus.seen().len(), f.external.state.hits()),
            (2, 1, 0)
        );
        f.finish().await;
    })
}

#[test]
fn daemon_explicit_model_rejection_and_busy_are_bounded() {
    run_handler_fixture_on_large_stack_thread("vm-acp", || async {
        for kind in [
            "The model 'claude-sonnet-5' is not available. Please select a different model and try again.",
            "busy",
        ] {
            let Some(f) = Fixture::new(1, |_, _| {}).await else {
                return;
            };
            f.bus.errors.lock().unwrap().insert(1, kind);
            for stream in [true, false] {
                let (status, rid, body) = f.call(SONNET, stream).await;
                assert_eq!(status, StatusCode::OK, "{kind}: {body}");
                let a = usage_record_for_request(&f.recorder, &rid)
                    .latency_trace
                    .unwrap()
                    .inference_attempts
                    .unwrap();
                assert_eq!((a.local_attempts, a.external_attempts), (1, 1));
            }
            assert_eq!(f.bus.seen().len(), 2);
            assert_eq!((f.external.state.hits(), f.local.hits()), (2, 0));
            f.finish().await;
        }
    })
}

#[test]
fn broken_socket_skips_to_local_then_external_without_sending() {
    run_handler_fixture_on_large_stack_thread("vm-bus", || async {
        let Some(f) = Fixture::new(2, |_, c| {
            c[0].priority = 0;
            c[1].priority = 10;
        })
        .await
        else {
            return;
        };
        std::fs::remove_file(f.dir.join("slot-1.sock")).unwrap();
        assert!(f.call(HAIKU, false).await.2.contains("slot-ok-2"));
        std::fs::remove_file(f.dir.join("slot-2.sock")).unwrap();
        let (status, rid, body) = f.call(HAIKU, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let a = usage_record_for_request(&f.recorder, &rid)
            .latency_trace
            .unwrap()
            .inference_attempts
            .unwrap();
        assert_eq!((a.local_attempts, a.external_attempts), (0, 1));
        assert_eq!(f.bus.seen().len(), 1);
        assert_eq!((f.external.state.hits(), f.local.hits()), (1, 0));
        f.finish().await;
    });
}

#[test]
fn opaque_or_partial_daemon_failure_never_replays_prompt() {
    run_handler_fixture_on_large_stack_thread("vm-ambiguous", || async {
        for (kind, stream) in [("protocol failure", false), ("partial", true)] {
            let Some(f) = Fixture::new(1, |_, _| {}).await else {
                return;
            };
            f.bus.errors.lock().unwrap().insert(1, kind);
            let (status, _, body) = f.call(HAIKU, stream).await;
            assert!(!status.is_success() || body.contains("error"), "{body}");
            assert_eq!(f.bus.seen().len(), 1);
            assert_eq!((f.local.hits(), f.external.state.hits()), (0, 0));
            f.finish().await;
        }
    });
}

#[test]
fn all_balancing_modes_fill_eligible_fast_tiers_before_overflow() {
    run_handler_fixture_on_large_stack_thread("vm-fast", || async {
        for mode in [
            "priority",
            "balanced",
            "health_balanced",
            "weighted_least_inflight",
        ] {
            let Some(f) = Fixture::new(3, |cfg, c| {
                cfg.load_balancing_mode = mode.into();
                cfg.credential_warmup_requests = 0;
                c[0].fast = 15;
                c[0].supported_models = vec![OPUS.into()];
                c[1].fast = 10;
                c[2].fast = 0;
            })
            .await
            else {
                return;
            };
            let first = f.hold_slot().await;
            assert_eq!(f.bus.seen()[0].0, 2, "{mode}");
            let second = tokio::spawn(f.call(HAIKU, true));
            f.until(|| f.bus.seen().len() == 2).await;
            assert_eq!(f.bus.seen()[1].0, 3, "{mode}");
            let (status, rid, body) = f.call(HAIKU, false).await;
            assert_eq!(status, StatusCode::OK, "{mode}: {body}");
            let record = usage_record_for_request(&f.recorder, &rid);
            assert_eq!(
                record.fallback_reason.as_deref(),
                Some("local_capacity_full")
            );
            assert_eq!(record.local_attempted, Some(false));
            assert_eq!(f.external.state.hits(), 1);
            f.bus.resume();
            assert!(first.await.unwrap().2.contains("slot-ok-2"));
            assert!(second.await.unwrap().2.contains("slot-ok-3"));
            assert_eq!(f.local.hits(), 0);
            f.finish().await;
        }
    })
}

#[test]
fn same_session_rechecks_permissions_restricted_slots_and_cooldowns() {
    run_handler_fixture_on_large_stack_thread("vm-sticky", || async {
        let Some(f) = Fixture::new(2, |config, c| {
            config.credential_warmup_requests = 0;
            c[0].fast = 10;
        })
        .await
        else {
            return;
        };
        assert!(f.call(HAIKU, false).await.2.contains("slot-ok-1"));
        storage::update_observed_state(
            f.postgres.pool(),
            1,
            "running",
            "restricted",
            Some("maintenance"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        f.slots.refresh_states_from_db().await.unwrap();
        assert!(f.call(HAIKU, true).await.2.contains("slot-ok-1"));
        assert!(f.call(SONNET, false).await.2.contains("slot-ok-2"));
        f.manager
            .set_credential_supported_models(1, vec![OPUS.into()])
            .unwrap();
        assert!(f.call(HAIKU, false).await.2.contains("slot-ok-2"));
        f.manager
            .report_transient_failure(
                2,
                Some(HAIKU),
                Some(Duration::from_secs(30)),
                "mock cooldown",
            )
            .unwrap();
        assert_eq!(f.call(HAIKU, false).await.0, StatusCode::OK);
        assert_eq!(f.external.state.hits(), 1);
        storage::update_observed_state(
            f.postgres.pool(),
            2,
            "stopped",
            "unschedulable",
            Some("daemon_unreachable"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        f.slots.refresh_states_from_db().await.unwrap();
        assert_eq!(f.call(SONNET, true).await.0, StatusCode::OK);
        assert_eq!(
            (f.external.state.hits(), f.local.hits(), f.bus.seen().len()),
            (2, 0, 4)
        );
        f.finish().await;
    })
}

#[test]
fn daemon_rejection_tries_another_local_before_external_and_respects_budget() {
    run_handler_fixture_on_large_stack_thread("vm-retry", || async {
        for limit in [1, 4] {
            let Some(f) = Fixture::new(2, |config, c| {
                config.inference_upstream_max_attempts = limit;
                config.credential_warmup_requests = 0;
                c[0].fast = 10;
            })
            .await
            else {
                return;
            };
            f.bus
                .errors
                .lock()
                .unwrap()
                .insert(1, "The model 'claude-sonnet-5' is not available.");
            let (status, rid, body) = f.call(SONNET, false).await;
            if limit == 1 {
                assert!(!status.is_success(), "{body}");
                assert_eq!(f.bus.seen().len(), 1);
            } else {
                assert!(body.contains("slot-ok-2"), "{body}");
                assert_eq!(f.bus.seen(), vec![(1, SONNET.into()), (2, SONNET.into())]);
                let a = usage_record_for_request(&f.recorder, &rid)
                    .latency_trace
                    .unwrap()
                    .inference_attempts
                    .unwrap();
                assert_eq!((a.local_attempts, a.external_attempts), (2, 0));
            }
            assert_eq!((f.external.state.hits(), f.local.hits()), (0, 0));
            f.finish().await;
        }
    })
}

#[test]
fn queued_request_rechecks_model_and_route_after_wake() {
    run_handler_fixture_on_large_stack_thread("vm-queued-change", || async {
        let Some(f) = Fixture::new(1, |config, _| {
            config.external_pools.fallback_on_local_capacity_exhausted = false;
            config.credential_dispatch_max_wait_secs = 3;
        })
        .await
        else {
            return;
        };
        let first = f.hold_slot().await;
        let queued = tokio::spawn(f.call(HAIKU, true));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        f.manager
            .set_credential_supported_models(1, vec![OPUS.into()])
            .unwrap();
        let (status, _, body) = queued.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.external.state.hits(), 1);
        assert_eq!(f.bus.seen().len(), 1);
        f.bus.resume();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        f.finish().await;
    })
}

#[test]
fn disabled_vm_and_unavailable_egress_never_cross_transports() {
    run_handler_fixture_on_large_stack_thread("vm-egress", || async {
        for enabled in [true, false] {
            let Some(f) = Fixture::new(1, |config, _| {
                config.slots.enabled = enabled;
                config.slots.require_egress_proxy = true;
            })
            .await
            else {
                return;
            };
            let (status, _, body) = f.call(HAIKU, false).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(f.bus.seen().is_empty());
            assert_eq!(
                (f.external.state.hits(), f.local.hits()),
                (usize::from(enabled), usize::from(!enabled))
            );
            f.finish().await;
        }
    })
}

#[test]
fn no_preflight_still_honors_capacity_and_queue_timeout_policy() {
    run_handler_fixture_on_large_stack_thread("vm-no-preflight", || async {
        let Some(f) = Fixture::new(1, |config, _| {
            config.external_pools.local_pool_preflight_enabled = false;
        })
        .await
        else {
            return;
        };
        let first = f.hold_slot().await;
        let queued = tokio::spawn(f.call(HAIKU, false));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        let (status, rid, body) = queued.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        let a = usage_record_for_request(&f.recorder, &rid)
            .latency_trace
            .unwrap()
            .inference_attempts
            .unwrap();
        assert_eq!((a.local_attempts, a.external_attempts), (0, 1));
        assert_eq!(f.external.state.hits(), 1);
        f.bus.resume();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        f.finish().await;
    })
}

#[test]
fn forced_local_mapping_keeps_original_model_for_external() {
    run_handler_fixture_on_large_stack_thread("vm-mapped", || async {
        let Some(f) = Fixture::new(1, |config, c| {
            config.forced_model_mapping.enabled = true;
            config.forced_model_mapping.default_target = HAIKU.into();
            c[0].supported_models = vec![HAIKU.into()];
        })
        .await
        else {
            return;
        };
        let (status, _, body) = f.call(SONNET, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.bus.seen(), vec![(1, "claude-haiku-4.5".into())], "{body}");
        f.manager.set_disabled(1, true).unwrap();
        let (status, _, body) = f.call(SONNET, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.external.state.hits(), 1);
        let value: Value = serde_json::from_str(&f.external.state.bodies()[0]).unwrap();
        assert_eq!(value["model"], SONNET);
        f.finish().await;
    })
}

// A small exhaustive truth table. The oracle uses only the policy inputs,
// never the scheduler's own predicates. Reuse one live session across changes.
#[test]
fn account_model_and_route_matrix() {
    run_handler_fixture_on_large_stack_thread("vm-matrix", || async {
        let Some(f) = Fixture::new(2, |config, _| {
            config.credential_rpm = Some(0);
            config.credential_warmup_requests = 0;
            config.model_resolution_mode = ModelResolutionMode::Compatible;
            config.model_mapping.allow_version_fallback = false;
        })
        .await
        else {
            return;
        };
        let options = [
            (ModelFilterMode::Allowlist, vec![], true),
            (ModelFilterMode::Allowlist, vec![HAIKU.into()], false),
            (
                ModelFilterMode::Allowlist,
                vec![HAIKU.into(), SONNET.into()],
                true,
            ),
            (ModelFilterMode::Denylist, vec![SONNET.into()], false),
        ];
        for (mode_a, models_a, match_a) in &options {
            for (mode_b, models_b, match_b) in &options {
                f.manager
                    .set_credential_model_filter(1, Some(*mode_a), models_a.clone())
                    .unwrap();
                f.manager
                    .set_credential_model_filter(2, Some(*mode_b), models_b.clone())
                    .unwrap();
                for mask in 0..4 {
                    let allowed = [*match_a && mask & 1 != 0, *match_b && mask & 2 != 0];
                    for id in 1..=2 {
                        f.manager
                            .set_credential_route_policy(
                                id,
                                if mask & (1 << (id - 1)) != 0 {
                                    Route::AllowList
                                } else {
                                    Route::DenyList
                                },
                                vec!["/cc".into()],
                            )
                            .unwrap();
                    }
                    for stream in [false, true] {
                        let before = f.bus.seen().len();
                        let external = f.external.state.hits();
                        let (status, rid, body) = f.call(SONNET, stream).await;
                        assert_eq!(status, StatusCode::OK, "{allowed:?} {body}");
                        let hits = f.bus.seen();
                        let local = allowed.contains(&true);
                        assert_eq!(
                            hits.len() - before,
                            usize::from(local),
                            "{allowed:?} {body}"
                        );
                        assert_eq!(f.external.state.hits() - external, usize::from(!local));
                        if local {
                            let (id, model) = hits.last().unwrap();
                            assert!(allowed[(*id - 1) as usize]);
                            assert_eq!(model, SONNET);
                            assert!(body.contains(&format!("slot-ok-{id}")), "{body}");
                        }
                        let a = usage_record_for_request(&f.recorder, &rid)
                            .latency_trace
                            .unwrap()
                            .inference_attempts
                            .unwrap();
                        assert_eq!(
                            (a.local_attempts, a.external_attempts),
                            (u32::from(local), u32::from(!local))
                        );
                    }
                }
            }
        }
        assert_eq!(f.local.hits(), 0);
        assert_eq!((f.bus.seen().len(), f.external.state.hits()), (56, 72));
        f.finish().await;
    });
}

#[test]
fn verified_catalog_expiry_and_credential_rpm_limit() {
    run_handler_fixture_on_large_stack_thread("vm-catalog", || async {
        let Some(f) = Fixture::new(2, |config, c| {
            config.credential_rpm = Some(1);
            config.credential_warmup_requests = 0;
            for (index, account) in c.iter_mut().enumerate() {
                account.supported_models = vec![SONNET.into()];
                account.verified_model_catalog = Some(vec![HAIKU.into()]);
                account.verified_model_catalog_expires_at_ms =
                    Some(Utc::now().timestamp_millis() + if index == 0 { 60000 } else { -60000 });
            }
        })
        .await
        else {
            return;
        };
        let (_, _, body) = f.call(SONNET, false).await;
        assert!(body.contains("slot-ok-2"), "{body}");
        assert_eq!(f.call(SONNET, true).await.0, StatusCode::OK);
        assert_eq!(f.bus.seen(), vec![(2, SONNET.into())]);
        assert_eq!((f.external.state.hits(), f.local.hits()), (1, 0));
        f.finish().await;
    });
}

#[test]
fn concurrent_burst_admits_only_the_slot_limit_and_releases_on_abort() {
    run_handler_fixture_on_large_stack_thread("vm-burst", || async {
        let Some(f) = Fixture::new(2, |config, _| {
            config.slots.max_concurrent_per_slot = 2;
            config.credential_warmup_requests = 0;
        })
        .await
        else {
            return;
        };
        f.bus.hold.store(true, Ordering::Release);
        let mut requests: Vec<_> = (0..12)
            .map(|i| tokio::spawn(f.call(HAIKU, i % 2 == 0)))
            .collect();
        f.until(|| f.bus.seen().len() == 4 && f.external.state.hits() == 8)
            .await;
        for id in [1, 2] {
            assert_eq!(f.bus.seen().iter().filter(|(n, _)| *n == id).count(), 2);
        }
        f.until(|| requests.iter().filter(|r| r.is_finished()).count() == 8)
            .await;
        let n = requests.iter().position(|r| !r.is_finished()).unwrap();
        let cancelled = requests.swap_remove(n);
        cancelled.abort();
        let _ = cancelled.await;
        f.until(|| f.manager.summary_snapshot().global_in_flight_requests == 3)
            .await;
        f.bus.resume();
        for task in requests {
            let (status, _, body) = task.await.unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert!(f.call(HAIKU, false).await.2.contains("slot-ok-"));
        assert_eq!(
            (f.bus.seen().len(), f.external.state.hits(), f.local.hits()),
            (5, 8, 0)
        );
        f.finish().await;
    });
}

#[test]
fn explicit_external_failure_never_rescues_to_a_forbidden_slot() {
    run_handler_fixture_on_large_stack_thread("vm-external-error", || async {
        let Some(f) = Fixture::new(1, |_, c| {
            c[0].supported_models = vec![HAIKU.into()];
        })
        .await
        else {
            return;
        };
        *f.external.state.failure.lock().unwrap() = Some((
            429,
            json!({"type":"error","error":{"type":"rate_limit_error","message":"mock rate limit"}}),
        ));
        let (status, _, _) = f.call(SONNET, false).await;
        assert!(!status.is_success());
        assert_eq!((f.bus.seen().len(), f.local.hits()), (0, 0));
        assert!((1..=4).contains(&f.external.state.hits()));
        f.finish().await;
    });
}

#[test]
fn real_daemon_with_mock_acp_drains_final_chunks_and_handles_rejection_before_prompt() {
    use crate::kiro::slots::daemon::{SlotDaemonConfig, run_slot_daemon};
    use std::os::unix::fs::PermissionsExt;
    run_handler_fixture_on_large_stack_thread("vm-real-daemon", || async {
        let Some(mut f) = Fixture::new(1, |_, _| {}).await else {
            return;
        };
        let listener = f.tasks.pop().unwrap();
        listener.abort();
        let _ = listener.await;
        let socket = f.dir.join("slot-1.sock");
        std::fs::remove_file(&socket).unwrap();
        let bin = f.dir.join("mock-cli");
        std::fs::write(&bin,r#"#!/bin/sh
set -eu
[ "$1" = acp ] || exit 2
while IFS= read -r request; do
    id=$(printf '%s' "$request" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$request" in
        *session/set_config_option*claude-opus-5.5*)
            printf '{"id":%s,"error":{"message":"The model \047claude-opus-5.5\047 is not available."}}\n' "$id"
            ;;
        *session/new*claude-sonnet-5*)
            printf '{"id":%s,"error":{"message":"The model \047claude-sonnet-5\047 is not available."}}\n' "$id"
            ;;
        *session/new*)
            printf '{"id":%s,"result":{"sessionId":"active"}}\n' "$id"
            ;;
        *session/prompt*)
            echo sent >> "$HOME/prompts"
            printf '%s\n' '{"method":"session/update","params":{"sessionId":"active","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"first-"}}}}'
            printf '%s\n' '{"method":"session/update","params":{"sessionId":"active","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"last"}}}}'
            printf '{"id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
            ;;
        *) printf '{"id":%s,"result":{}}\n' "$id" ;;
    esac
done
"#).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = SlotDaemonConfig {
            slot_id: 1,
            socket_path: socket.clone(),
            auth_file: f.dir.join("1/auth.json"),
            state_dir: f.dir.join("1"),
            kiro_cli_bin: bin.to_string_lossy().into_owned(),
            cli_version: "mock".into(),
            engine: "acp".into(),
            max_concurrent: 1,
            request_timeout_secs: 4,
            trust_all_tools: false,
        };
        f.tasks.push(tokio::spawn(async move {
            run_slot_daemon(config).await.unwrap()
        }));
        f.until(|| socket.exists()).await;
        for stream in [false, true, false, true] {
            let (status, _, body) = f.call(HAIKU, stream).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains("first-") && body.contains("last"), "{body}");
            if stream {
                assert_eq!(body.matches("event: message_start").count(), 1, "{body}");
                assert!(body.contains("event: content_block_delta"), "{body}");
                assert_eq!(body.matches("event: message_stop").count(), 1, "{body}");
                assert!(!body.contains("event: error"), "{body}");
            } else {
                let message: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(message["content"][0]["text"], "first-last");
            }
        }
        for model in [SONNET, OPUS] {
            let (status, _, body) = f.call(model, false).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(
            std::fs::read_to_string(f.dir.join("1/home/prompts"))
                .unwrap()
                .lines()
                .count(),
            4
        );
        assert_eq!((f.local.hits(), f.external.state.hits()), (0, 2));
        f.finish().await;
    })
}

#[test]
fn mixed_free_and_pro_only_dispatch_supported_models_then_overflow() {
    run_handler_fixture_on_large_stack_thread("vm-free-pro", || async {
        let Some(f) = Fixture::new(13, |cfg, c| {
            cfg.credential_warmup_requests = 0;
            cfg.subscription_model_lists.insert(
                "free".into(),
                crate::model::config::SubscriptionModelList {
                    models: vec![HAIKU.into(), "auto".into()],
                    ..Default::default()
                },
            );
            for (i, cred) in c.iter_mut().enumerate() {
                if i < 8 {
                    cred.subscription_title = Some("KIRO FREE".into());
                    cred.fast = 10;
                } else {
                    cred.subscription_title = Some("KIRO PRO".into());
                    cred.supported_models = vec![SONNET.into(), OPUS.into()];
                }
            }
        })
        .await
        else {
            return;
        };
        for (model, pro) in [
            (HAIKU, false),
            ("auto", false),
            (SONNET, true),
            (OPUS, true),
        ] {
            let (status, _, body) = f.call(model, false).await;
            assert_eq!(status, StatusCode::OK, "{model}: {body}");
            let seen = f.bus.seen();
            assert_eq!(seen.last().unwrap().0 > 8, pro, "{model}: {seen:?}");
            assert!(body.contains("slot-ok-"), "{model}: {body}");
        }
        for id in 9..=13 {
            f.manager.set_disabled(id, true).unwrap();
        }
        for model in [SONNET, OPUS] {
            let (status, rid, body) = f.call(model, true).await;
            assert_eq!(status, StatusCode::OK, "{model}: {body}");
            let a = usage_record_for_request(&f.recorder, &rid)
                .latency_trace
                .unwrap()
                .inference_attempts
                .unwrap();
            assert_eq!((a.local_attempts, a.external_attempts), (0, 1));
        }
        assert_eq!(
            (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
            (4, 0, 2)
        );
        f.finish().await;
    })
}

#[test]
fn raw_pool_respects_forced_local_target_and_preserves_external_model() {
    run_handler_fixture_on_large_stack_thread("vm-raw", || async {
        let Some(f) =
            Fixture::with_mode(1, ExternalPoolRequestBodyMode::RawPassthrough, |cfg, c| {
                cfg.forced_model_mapping.enabled = true;
                cfg.forced_model_mapping.default_target = HAIKU.into();
                c[0].supported_models = vec![HAIKU.into()];
            })
            .await
        else {
            return;
        };
        let (status, _, body) = f.call(SONNET, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(f.bus.seen(), vec![(1, "claude-haiku-4.5".into())], "{body}");
        f.manager.set_disabled(1, true).unwrap();
        let (status, _, body) = f.call(SONNET, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
            (1, 0, 1)
        );
        let value: Value = serde_json::from_str(&f.external.state.bodies()[0]).unwrap();
        assert_eq!(value["model"], SONNET);
        f.finish().await;
    })
}

#[test]
fn raw_pool_respects_path_rules_and_slot_capacity() {
    run_handler_fixture_on_large_stack_thread("vm-path", || async {
        let Some(f) =
            Fixture::with_mode(1, ExternalPoolRequestBodyMode::RawPassthrough, |cfg, c| {
                cfg.defined_cache_routes = vec!["/dfcache/demo".into()];
                c[0].route_mode = Route::AllowList;
                c[0].route_rules = vec!["/dfcache/demo".into()];
            })
            .await
        else {
            return;
        };
        let path = "/dfcache/demo/v1/messages";
        let (status, _, body) = f.call(HAIKU, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(f.bus.seen().is_empty());
        f.bus.hold.store(true, Ordering::Release);
        let first = tokio::spawn(f.call_path(path, HAIKU, false));
        f.until(|| f.bus.seen().len() == 1).await;
        let (status, _, body) = f.call_path(path, HAIKU, true).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
            (1, 0, 2)
        );
        f.bus.resume();
        assert!(first.await.unwrap().2.contains("slot-ok-1"));
        f.finish().await;
    })
}

#[test]
fn revocation_between_selection_and_send_consumes_no_attempt() {
    run_handler_fixture_on_large_stack_thread("vm-revoke", || async {
        for reason in ["route", "model", "disabled"] {
            let Some(f) = Fixture::new(2, |cfg, c| {
                cfg.credential_warmup_requests = 0;
                c[0].fast = 10;
            })
            .await
            else {
                return;
            };
            let barrier = f.manager.install_test_selected_dispatch_barrier();
            let task = tokio::spawn(f.call(HAIKU, false));
            tokio::time::timeout(Duration::from_secs(2), barrier.entered.notified())
                .await
                .unwrap();
            match reason {
                "route" => f
                    .manager
                    .set_credential_route_policy(1, Route::DenyList, vec!["/cc".into()])
                    .unwrap(),
                "model" => f
                    .manager
                    .set_credential_supported_models(1, vec![SONNET.into()])
                    .map(|_| ())
                    .unwrap(),
                _ => f.manager.set_disabled(1, true).unwrap(),
            }
            barrier.resume.notify_one();
            let (status, rid, body) = task.await.unwrap();
            assert_eq!(status, StatusCode::OK, "{reason}: {body}");
            assert!(body.contains("slot-ok-2"), "{reason}: {body}");
            assert_eq!(f.bus.seen(), vec![(2, "claude-haiku-4.5".into())]);
            let a = usage_record_for_request(&f.recorder, &rid)
                .latency_trace
                .unwrap()
                .inference_attempts
                .unwrap();
            assert_eq!((a.local_attempts, a.external_attempts), (1, 0));
            assert_eq!((f.external.state.hits(), f.local.hits()), (0, 0));
            f.finish().await;
        }
    })
}

#[test]
fn explicit_daemon_rejections_respect_disabled_overflow_policies() {
    run_handler_fixture_on_large_stack_thread("vm-refusal", || async {
        for kind in ["The model 'claude-sonnet-5' is not available.", "busy"] {
            let Some(f) = Fixture::new(1, |cfg, _| {
                if kind == "busy" {
                    cfg.external_pools.fallback_on_local_capacity_exhausted = false;
                } else {
                    cfg.external_pools.fallback_on_unsupported_model = false;
                }
            })
            .await
            else {
                return;
            };
            f.bus.errors.lock().unwrap().insert(1, kind);
            let (status, _, body) = f.call(SONNET, false).await;
            assert!(!status.is_success(), "{kind}: {body}");
            assert_eq!(
                (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
                (1, 0, 0)
            );
            f.finish().await;
        }
    })
}

#[test]
fn busy_slot_and_cooling_alternate_wake_on_slot_release() {
    run_handler_fixture_on_large_stack_thread("vm-mixed-wait", || async {
        let Some(f) = Fixture::new(2, |cfg, c| {
            cfg.external_pools.fallback_on_local_capacity_exhausted = false;
            cfg.credential_dispatch_max_wait_secs = 3;
            cfg.credential_warmup_requests = 0;
            c[0].fast = 10;
        })
        .await
        else {
            return;
        };
        let first = f.hold_slot().await;
        f.manager
            .report_transient_failure(2, Some(HAIKU), Some(Duration::from_secs(30)), "cooldown")
            .unwrap();
        let next = tokio::spawn(f.call(HAIKU, true));
        f.until(|| f.manager.summary_snapshot().queued_requests == 1)
            .await;
        f.bus.resume();
        assert!(first.await.unwrap().2.contains("slot-ok-1"));
        assert!(next.await.unwrap().2.contains("slot-ok-1"));
        assert_eq!(
            (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
            (2, 0, 0)
        );
        f.finish().await;
    })
}

#[test]
fn stalled_daemon_is_bounded_and_does_not_replay_or_leak_capacity() {
    run_handler_fixture_on_large_stack_thread("vm-stalled", || async {
        for no_headers in [true, false] {
            let Some(f) = Fixture::new(1, |cfg, _| {
                cfg.slots.request_timeout_secs = 1;
            })
            .await
            else {
                return;
            };
            if no_headers {
                f.bus.errors.lock().unwrap().insert(1, "no_headers");
            } else {
                f.bus.hold.store(true, Ordering::Release);
            }
            let (status, _, body) = f.call(SONNET, false).await;
            assert!(!status.is_success(), "{body}");
            assert_eq!(
                (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
                (1, 0, 0)
            );
            f.bus.errors.lock().unwrap().clear();
            f.bus.resume();
            let request = multimodal_handler_request(
                PATH,
                json!({"model":SONNET,"max_tokens":128,
              "messages":[{"role":"user","content":"after timeout"}]})
                .to_string(),
            );
            let response = f.app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers().get("x-kiro-slot").unwrap(), "1");
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&body).contains("slot-ok-1"));
            assert_eq!(
                (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
                (2, 0, 0)
            );
            f.finish().await;
        }
    })
}

#[test]
fn redis_backed_local_queue_releases_both_leases_and_recovers() {
    run_handler_fixture_on_large_stack_thread("vm-redis", || async {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_REDIS_URL") else {
            return;
        };
        let mut config = Config::default();
        config.redis.url = Some(url);
        config.redis.key_prefix = format!("kiro_rs:test:vm:{}", uuid::Uuid::new_v4());
        let redis = Arc::new(RedisStore::connect(&config).await.unwrap());
        let Some(f) = Fixture::with_scheduler(
            1,
            ExternalPoolRequestBodyMode::Normalized,
            Some(redis.clone()),
            |cfg, _| {
                cfg.credential_warmup_requests = 0;
                cfg.credential_dispatch_max_wait_secs = 3;
                cfg.external_pools.fallback_on_local_capacity_exhausted = false;
                cfg.dispatch_global_max_concurrent_requests = 1;
            },
        )
        .await
        else {
            return;
        };
        let first = f.hold_slot().await;
        let next = tokio::spawn(f.call(HAIKU, true));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state = redis.global_capacity_state().await.unwrap();
                if (state.in_flight_requests, state.queued_requests) == (1, 1) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        f.bus.resume();
        assert!(first.await.unwrap().2.contains("slot-ok-1"));
        assert!(next.await.unwrap().2.contains("slot-ok-1"));
        assert!(
            f.manager
                .drain_scheduler_redis_releases(Duration::from_secs(2))
                .await
        );
        let state = redis.global_capacity_state().await.unwrap();
        assert_eq!((state.in_flight_requests, state.queued_requests), (0, 0));
        assert_eq!(
            (f.bus.seen().len(), f.local.hits(), f.external.state.hits()),
            (2, 0, 0)
        );
        f.finish().await;
    })
}
