#[allow(unused_imports)]
use super::*;

pub(super) struct CliStage {
    pub(super) file_config: Config,
}

/// 启动阶段 `cli`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn cli() -> Option<CliStage> {
    // 解析命令行参数
    let args = Args::parse();

    // 初始化日志
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    if matches!(
        args.command,
        Some(Command::ExportLegacy { .. } | Command::ImportLegacy { apply: false, .. })
    ) {
        if let Err(error) = handle_cli_command(args.command.unwrap(), &Config::default()).await {
            tracing::error!("{:#}", error);
            std::process::exit(1);
        }
        return None;
    }

    // 加载配置
    let config_path = args
        .config
        .unwrap_or_else(|| Config::default_config_path().to_string());
    let file_config = Config::load(&config_path).unwrap_or_else(|e| {
        tracing::error!("加载配置失败: {}", e);
        std::process::exit(1);
    });

    if let Some(command) = args.command {
        if let Err(err) = handle_cli_command(command, &file_config).await {
            tracing::error!("{}", err);
            std::process::exit(1);
        }
        return None;
    }
    Some(CliStage { file_config })
}

pub(super) struct StorageStage {
    pub(super) postgres_store: Arc<PostgresStore>,
    pub(super) usage_runtime_guard: PostgresUsageLifecycleGuard,
    pub(super) redis_store: Arc<RedisStore>,
    pub(super) config: Config,
    pub(super) observability_redis_store: Option<Arc<RedisStore>>,
    pub(super) usage_postgres_store: Arc<PostgresStore>,
}

/// 启动阶段 `storage`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn storage(file_config: Config) -> StorageStage {
    let postgres_store = Arc::new(
        retry_startup_dependency(
            "PgSQL",
            STARTUP_DEPENDENCY_MAX_WAIT,
            || PostgresStore::connect(&file_config),
            postgres_startup_error_is_retryable,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::error!("连接或初始化 PgSQL 失败: {:#}", e);
            std::process::exit(1);
        }),
    );
    let usage_runtime_guard = retry_startup_dependency(
        "PgSQL usage runtime fence",
        STARTUP_DEPENDENCY_MAX_WAIT,
        || PostgresUsageLifecycleGuard::acquire_service(&file_config),
        |_| true,
    )
    .await
    .unwrap_or_else(|e| {
        tracing::error!("获取 PgSQL usage runtime fence 失败: {:#}", e);
        std::process::exit(1);
    });
    let redis_store = Arc::new(
        retry_startup_dependency(
            "Redis",
            STARTUP_DEPENDENCY_MAX_WAIT,
            || RedisStore::connect(&file_config),
            |_| true,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::error!("连接 Redis 失败: {:#}", e);
            std::process::exit(1);
        }),
    );
    postgres_store
        .bootstrap_runtime_config_from_file(&file_config)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("从配置文件 bootstrap 运行配置到 PgSQL 失败: {}", e);
            std::process::exit(1);
        });
    let mut config = postgres_store
        .load_runtime_config()
        .await
        .unwrap_or_else(|e| {
            tracing::error!("从 PgSQL 加载运行配置失败: {}", e);
            std::process::exit(1);
        })
        .unwrap_or_else(|| {
            tracing::error!("PgSQL runtime_config 为空，且从配置文件 bootstrap 失败");
            std::process::exit(1);
        });
    // Storage endpoints are deployment authority, not mutable runtime configuration. PostgreSQL
    // may contain an older serialized copy, so always overlay the file/environment values that
    // were used to connect this process before constructing dependent stores.
    config.postgres = file_config.postgres.clone();
    config.redis = file_config.redis.clone();
    config.observability_redis = file_config.observability_redis.clone();
    config.apply_storage_env_overrides();
    config
        .validate_redis_fault_domains()
        .unwrap_or_else(|error| {
            tracing::error!(error = %error, "Redis fault-domain configuration is invalid");
            std::process::exit(1);
        });
    config.set_config_path_for_runtime(None);
    apply_service_bind_env_overrides(&mut config);

    let observability_redis_store = if config
        .observability_redis
        .url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty())
    {
        match tokio::time::timeout(
            OBSERVABILITY_REDIS_CONNECT_TIMEOUT,
            RedisStore::connect_observability(&config.observability_redis),
        )
        .await
        {
            Ok(Ok(store)) => {
                let identity_check = tokio::time::timeout(
                    OBSERVABILITY_REDIS_CONNECT_TIMEOUT,
                    async {
                        let business_run_id = redis_store.server_run_id().await?;
                        let observability_run_id = store.server_run_id().await?;
                        if business_run_id == observability_run_id {
                            anyhow::bail!(
                                "observability Redis resolves to the same server process as business Redis"
                            );
                        }
                        Ok::<(), anyhow::Error>(())
                    },
                )
                .await;
                match identity_check {
                    Ok(Ok(())) => {
                        tracing::info!(
                            observability_redis_enabled = true,
                            "独立 observability Redis 已连接且 server identity 不同；usage/statistics/Admin cache 与业务 Redis 隔离"
                        );
                        Some(Arc::new(store))
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(
                            error = %error,
                            observability_redis_enabled = false,
                            "无法证明 observability Redis 与业务 Redis 是不同 server；降级为 PostgreSQL/进程内观测，不回落到业务 Redis"
                        );
                        None
                    }
                    Err(_) => {
                        tracing::warn!(
                            timeout_ms = OBSERVABILITY_REDIS_CONNECT_TIMEOUT.as_millis(),
                            observability_redis_enabled = false,
                            "观测 Redis server identity 检查超时；降级为 PostgreSQL/进程内观测，不回落到业务 Redis"
                        );
                        None
                    }
                }
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    error = %error,
                    observability_redis_enabled = false,
                    "独立 observability Redis 连接失败；降级为 PostgreSQL/进程内观测，不回落到业务 Redis"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    timeout_ms = OBSERVABILITY_REDIS_CONNECT_TIMEOUT.as_millis(),
                    observability_redis_enabled = false,
                    "独立 observability Redis 连接超时；降级为 PostgreSQL/进程内观测，不回落到业务 Redis"
                );
                None
            }
        }
    } else {
        tracing::info!(
            observability_redis_enabled = false,
            "未配置独立 observability Redis；usage/statistics/Admin cache 使用 PostgreSQL/进程内状态，业务 Redis 不承载观测流量"
        );
        None
    };

    let usage_postgres_store = Arc::new(
        retry_startup_dependency(
            "PgSQL usage pool",
            STARTUP_DEPENDENCY_MAX_WAIT,
            || PostgresStore::connect_usage(&config),
            postgres_startup_error_is_retryable,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::error!("连接 usage PgSQL 独立池失败: {:#}", e);
            std::process::exit(1);
        }),
    );
    tracing::info!(
        usage_postgres_max_connections = config.postgres.usage_max_connections.max(1),
        "usage/dashboard PgSQL 已使用独立连接池，避免占用主业务 PgSQL pool"
    );
    StorageStage {
        postgres_store,
        usage_runtime_guard,
        redis_store,
        config,
        observability_redis_store,
        usage_postgres_store,
    }
}

pub(super) struct ServicesStage {
    pub(super) request_api_key_store: Arc<RequestApiKeyStore>,
    pub(super) request_admission: Arc<crate::gateway::admission::RequestAdmissionController>,
    pub(super) usage_recorder: Arc<crate::usage::UsageRecorder>,
    pub(super) prompt_cache: Arc<crate::shaping::tracker::PromptCacheTracker>,
    pub(super) prompt_cache_creation_controller:
        Arc<crate::shaping::creation_control::PromptCacheCreationController>,
    pub(super) pricing_catalog: Arc<crate::billing::catalog::PricingCatalog>,
    pub(super) model_capabilities: Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
}

/// 启动阶段 `services`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn services(
    postgres_store: &Arc<PostgresStore>,
    redis_store: &Arc<RedisStore>,
    config: &Config,
    observability_redis_store: &Option<Arc<RedisStore>>,
    usage_postgres_store: &Arc<PostgresStore>,
) -> ServicesStage {
    // 获取客户端请求 API Key。历史配置使用 apiKey；新配置可额外使用 apiKeys。
    let request_api_keys = config.request_api_keys();
    if request_api_keys.is_empty() {
        tracing::error!("运行配置中未设置 apiKey/apiKeys");
        std::process::exit(1);
    }
    let request_api_key_store = Arc::new(RequestApiKeyStore::new(request_api_keys.clone()));
    let request_admission = Arc::new(
        crate::gateway::admission::RequestAdmissionController::new(config.request_admission)
            .with_usage_limit_store(Some(redis_store.clone())),
    );
    apply_request_api_key_runtime(config, &request_api_key_store, &request_admission);
    if request_api_key_store.len() == 0 {
        tracing::error!("运行配置中没有启用的客户端请求 API Key");
        std::process::exit(1);
    }

    if config.proxy_url.is_some() {
        tracing::info!("已配置 HTTP 代理");
    }

    let usage_recorder = Arc::new(
        crate::usage::UsageRecorder::with_postgres_and_observability_redis(
            config.usage_record_limit,
            Arc::new(PostgresUsageStore::new(usage_postgres_store.clone())),
            observability_redis_store
                .clone()
                .map(|store| store as Arc<dyn crate::usage::ports::UsageObservability>),
            observe_usage_record,
        ),
    );
    usage_recorder.set_key_limits(request_admission.usage_limits().clone());
    // Windows without history yet (new deploy, Redis flushed) start from the usage rollups.
    crate::usage::key_limits::spawn_seed_from_history(
        request_admission.usage_limits().clone(),
        postgres_store.clone(),
        crate::usage::key_limits::limited_periods(&config.request_api_key_policies()),
    );
    tracing::info!(
        usage_redis_cache_enabled = observability_redis_store.is_some(),
        usage_store_authority = "postgres",
        "usage 写入与查询以 PostgreSQL 为权威；可选 Redis materialization 仅使用独立 observability fault domain"
    );
    let prompt_cache = Arc::new(crate::shaping::tracker::PromptCacheTracker::default());
    let prompt_cache_creation_controller =
        Arc::new(crate::shaping::creation_control::PromptCacheCreationController::default());
    let pricing_catalog = Arc::new(crate::billing::catalog::PricingCatalog::new());
    match postgres_store.load_pricing_status().await {
        Ok(Some(status)) => {
            pricing_catalog.load_persisted_status(status);
            tracing::info!("已从 PgSQL 加载模型价格");
        }
        Ok(None) => {}
        Err(err) => tracing::warn!("从 PgSQL 加载模型价格状态失败，使用内置价格继续: {}", err),
    }
    match postgres_store
        .load_pricing_status_for_platform(crate::platform::Platform::Gemini)
        .await
    {
        Ok(Some(status)) => pricing_catalog
            .load_persisted_status_for_platform(crate::platform::Platform::Gemini, status),
        Ok(None) => {}
        Err(err) => tracing::warn!("从PgSQL加载Gemini模型价格失败: {}", err),
    }
    let model_capabilities = Arc::new(crate::models::catalog::ModelCapabilitiesCatalog::new());
    match postgres_store.load_model_capabilities_status().await {
        Ok(Some(status)) => {
            if status.should_refresh_from_seed() {
                tracing::info!(
                    source = %status.source,
                    model_count = status.model_count,
                    "PgSQL 模型能力目录为旧内置目录，使用Anthropic seed 刷新"
                );
                let status = crate::models::catalog::ModelCapabilitiesCatalog::seed_status();
                model_capabilities.load_persisted_status(status.clone());
                if let Err(err) = postgres_store.save_model_capabilities_status(&status).await {
                    tracing::warn!(
                        "刷新 上游 模型 seed 到 PgSQL 失败，继续使用内存 seed: {}",
                        err
                    );
                }
            } else {
                let mut status = status;
                let (added, removed) = status.merge_missing_seed_models();
                if !added.is_empty() || !removed.is_empty() {
                    tracing::info!(added = ?added, removed = ?removed, "按当前内置种子对齐模型目录");
                    if let Err(err) = postgres_store
                        .replace_seed_model_capabilities(&status, &removed)
                        .await
                    {
                        tracing::warn!("把对齐后的目录写回 PgSQL 失败，仅内存生效: {}", err);
                    }
                }
                model_capabilities.load_persisted_status(status);
                tracing::info!("已从 PgSQL 加载模型能力目录");
            }
        }
        Ok(None) => {
            let status = crate::models::catalog::ModelCapabilitiesCatalog::seed_status();
            model_capabilities.load_persisted_status(status.clone());
            if let Err(err) = postgres_store.save_model_capabilities_status(&status).await {
                tracing::warn!(
                    "保存 上游 模型 seed 到 PgSQL 失败，继续使用内存 seed: {}",
                    err
                );
            } else {
                tracing::info!(
                    source = %status.source,
                    model_count = status.model_count,
                    "已使用Anthropic 模型 seed 初始化 PgSQL"
                );
            }
        }
        Err(err) => tracing::warn!(
            "从 PgSQL 加载模型能力状态失败，使用内置模型目录继续: {}",
            err
        ),
    }
    match postgres_store
        .load_model_capabilities_status_for_platform(crate::platform::Platform::Gemini)
        .await
    {
        Ok(Some(mut status)) => {
            // 没有持久化行时直接用内存里的内置种子；一旦库里有了行（比如改过某个模型的 listed），
            // 就要把种子里的其余模型补进去，否则重启后目录只剩库里那几行，升级带来的新内置模型也进不来。
            let added = crate::models::catalog::ModelCapabilitiesCatalog::merge_missing_seed_models_for_platform(
                crate::platform::Platform::Gemini,
                &mut status,
            );
            if !added.is_empty() {
                tracing::info!(added = ?added, "按当前内置种子补齐 Gemini 模型目录");
                if let Err(err) = postgres_store
                    .replace_seed_model_capabilities_for_platform(
                        crate::platform::Platform::Gemini,
                        &status,
                        &[],
                    )
                    .await
                {
                    tracing::warn!("把补齐后的 Gemini 目录写回 PgSQL 失败，仅内存生效: {}", err);
                }
            }
            model_capabilities
                .load_persisted_status_for_platform(crate::platform::Platform::Gemini, status)
        }
        Ok(None) => {}
        Err(err) => tracing::warn!("从PgSQL加载Gemini模型目录失败: {}", err),
    }
    ServicesStage {
        request_api_key_store,
        request_admission,
        usage_recorder,
        prompt_cache,
        prompt_cache_creation_controller,
        pricing_catalog,
        model_capabilities,
    }
}

pub(super) struct DispatchStage {
    pub(super) runtime: Arc<config::runtime::RuntimeConfigStore>,
    pub(super) account_manager: Arc<DispatchManager>,
    pub(super) admin_api_key_store: admin::AdminApiKeyStore,
    pub(super) runtime_event_health: Arc<RuntimeEventHealth>,
    pub(super) runtime_event_listener: tokio::task::JoinHandle<()>,
    pub(super) audit_retention_task: tokio::task::JoinHandle<()>,
    pub(super) usage_retention_task: tokio::task::JoinHandle<()>,
    pub(super) quality_sample_retention_task: tokio::task::JoinHandle<()>,
    pub(super) startup_pricing_sync_task: tokio::task::JoinHandle<()>,
}

/// 启动阶段 `dispatch`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn dispatch(
    postgres_store: &Arc<PostgresStore>,
    redis_store: &Arc<RedisStore>,
    config: &Config,
    usage_postgres_store: &Arc<PostgresStore>,
    request_api_key_store: &Arc<RequestApiKeyStore>,
    request_admission: &Arc<crate::gateway::admission::RequestAdmissionController>,
    usage_recorder: &Arc<crate::usage::UsageRecorder>,
    pricing_catalog: &Arc<crate::billing::catalog::PricingCatalog>,
    model_capabilities: &Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
) -> DispatchStage {
    let runtime =
        config::runtime::RuntimeConfigStore::new(config.clone(), Some(postgres_store.clone()));

    common::runtime_lag::spawn_probe();
    let account_manager = Arc::new(DispatchManager::new(
        postgres_store.clone(),
        redis_store.clone(),
    ));
    let weak_account_manager = Arc::downgrade(&account_manager);
    runtime.subscribe(Arc::new(move |previous, current, _reason| {
        if previous.accounts != current.accounts {
            if let Some(manager) = weak_account_manager.upgrade() {
                manager.invalidate_account_policy_state();
            }
        }
    }));
    runtime.subscribe(Arc::new(move |_previous, current, reason| {
        if reason == config::runtime::RuntimeConfigChangeReason::Updated {
            let config = current.clone();
            tokio::spawn(async move {
                admin::service::management::publish_runtime_change(&config).await;
            });
        }
    }));
    let admin_api_key_store =
        admin::AdminApiKeyStore::new(config.admin_api_key.clone().unwrap_or_default());
    let admin_key_updates = admin_api_key_store.clone();
    runtime.subscribe(Arc::new(move |_previous, current, _reason| {
        admin_key_updates.replace(current.admin_api_key.clone().unwrap_or_default());
    }));
    let runtime_event_health = Arc::new(RuntimeEventHealth::default());
    let runtime_event_listener = spawn_redis_runtime_event_listener(
        runtime.clone(),
        redis_store.clone(),
        usage_recorder.clone(),
        account_manager.clone(),
        admin_api_key_store.clone(),
        request_api_key_store.clone(),
        request_admission.clone(),
        runtime_event_health.clone(),
    );
    let audit_retention_task = {
        let runtime = runtime.clone();
        storage::account_events::spawn_audit_retention_worker(postgres_store.clone(), move || {
            let config = runtime.config();
            config
                .audit_log_retention_enabled
                .then_some(config.audit_log_retention_days)
        })
    };
    // 用量明细保留走 usage 独立连接池，不和调度抢主业务池；默认关闭。
    let usage_retention_task = {
        let runtime = runtime.clone();
        storage::account_events::spawn_usage_retention_worker(
            usage_postgres_store.clone(),
            move || {
                let config = runtime.config();
                config
                    .usage_record_retention_enabled
                    .then_some(config.usage_record_retention_days)
            },
        )
    };
    // 账号质量采样快照是派生数据，固定保留 7 天，不受用量保留开关控制。
    let quality_sample_retention_task =
        storage::account_events::spawn_account_quality_sample_retention_worker(
            postgres_store.clone(),
        );
    let startup_pricing_sync_task = {
        let postgres_store = postgres_store.clone();
        let pricing_catalog = pricing_catalog.clone();
        let status = model_capabilities.status();
        tokio::spawn(async move {
            let capability_models = status.models.into_iter().map(|item| item.model);
            let pricing_status = pricing_catalog.sync_for_models(capability_models).await;
            if let Err(err) = postgres_store.save_pricing_status(&pricing_status).await {
                tracing::warn!("保存模型价格到 PgSQL 失败，不影响调度: {}", err);
            }
            if pricing_status.last_error.is_some() {
                tracing::warn!(
                    source = %pricing_status.source,
                    model_count = pricing_status.model_count,
                    "模型价格启动同步失败，使用当前价格目录继续运行"
                );
            } else {
                tracing::info!(
                    source = %pricing_status.source,
                    model_count = pricing_status.model_count,
                    "模型价格已按当前模型能力目录初始化"
                );
            }
        })
    };
    DispatchStage {
        runtime,
        account_manager,
        admin_api_key_store,
        runtime_event_health,
        runtime_event_listener,
        audit_retention_task,
        usage_retention_task,
        quality_sample_retention_task,
        startup_pricing_sync_task,
    }
}

pub(super) struct RouterStage {
    pub(super) app: Router,
}

/// 启动阶段 `router`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn router(
    postgres_store: &Arc<PostgresStore>,
    redis_store: &Arc<RedisStore>,
    config: &Config,
    observability_redis_store: &Option<Arc<RedisStore>>,
    request_api_key_store: &Arc<RequestApiKeyStore>,
    request_admission: &Arc<crate::gateway::admission::RequestAdmissionController>,
    usage_recorder: &Arc<crate::usage::UsageRecorder>,
    prompt_cache: &Arc<crate::shaping::tracker::PromptCacheTracker>,
    prompt_cache_creation_controller: &Arc<
        crate::shaping::creation_control::PromptCacheCreationController,
    >,
    pricing_catalog: &Arc<crate::billing::catalog::PricingCatalog>,
    model_capabilities: &Arc<crate::models::catalog::ModelCapabilitiesCatalog>,
    runtime: &Arc<config::runtime::RuntimeConfigStore>,
    account_manager: &Arc<DispatchManager>,
    admin_api_key_store: &admin::AdminApiKeyStore,
    runtime_event_health: &Arc<RuntimeEventHealth>,
) -> RouterStage {
    // 初始化 LLM 明文采集（默认空闲，仅在 Admin API 显式启动后写盘）
    let capture_dir = std::env::var("CLAUDE_POOL_CAPTURE_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| diagnostics::capture::DEFAULT_CAPTURE_DIR.to_string());
    diagnostics::capture::init_global(capture_dir);

    // 构建 Anthropic API 路由
    let anthropic_app = crate::gateway::router::create_router(
        crate::gateway::router::AnthropicRouterDependencies {
            runtime: runtime.clone(),
            request_api_keys: request_api_key_store.clone(),
            request_admission: request_admission.clone(),

            usage_recorder: usage_recorder.clone(),
            prompt_cache: prompt_cache.clone(),
            prompt_cache_creation_controller: prompt_cache_creation_controller.clone(),
            pricing_catalog: pricing_catalog.clone(),
            model_capabilities: model_capabilities.clone(),
            account_manager: Some(account_manager.clone()),
        },
    );

    // 构建 Admin API 路由（如果配置了非空的 admin_api_key）
    // 安全检查：空字符串被视为未配置，防止空 key 绕过认证

    let app = if let Some(admin_key) = &config.admin_api_key {
        if admin_key.trim().is_empty() {
            tracing::warn!("admin_api_key 配置为空，Admin API 未启用");
            anthropic_app
        } else {
            let admin_service = admin::AdminService::new(admin::AdminServiceDependencies {
                runtime: runtime.clone(),

                usage_recorder: usage_recorder.clone(),
                pricing_catalog: pricing_catalog.clone(),
                model_capabilities: model_capabilities.clone(),

                postgres_store: postgres_store.clone(),
                observability_redis_store: observability_redis_store.clone(),
                request_api_key_store: request_api_key_store.clone(),
                request_admission: request_admission.clone(),
                account_manager: account_manager.clone(),
            });
            let admin_state =
                admin::AdminState::with_key_store(admin_api_key_store.clone(), admin_service);
            // 只读号池视图免登录，默认关闭；它只借用 AdminService 的快照，不挂 Admin 中间件。
            let admin_app = admin::create_admin_router(admin_state);

            tracing::info!("Admin API 已启用");
            tracing::info!("管理后台 UI 已启用: /ui");
            anthropic_app
                .nest("/api/admin", admin_app)
                .merge(ui::create_ui_router())
        }
    } else {
        anthropic_app
    };
    let health_state = Arc::new(AppHealthState {
        postgres_store: postgres_store.clone(),
        redis_store: redis_store.clone(),
        runtime_events: runtime_event_health.clone(),
        account_manager: Some(account_manager.clone()),

        postgres_health: DependencyHealth::new(),
        redis_health: DependencyHealth::new(),
    });
    let app = app.merge(create_health_router(health_state));
    RouterStage { app }
}

/// 启动阶段 `serve`：原 `async_main` 的对应分段，代码与顺序不变。
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve(
    usage_runtime_guard: PostgresUsageLifecycleGuard,
    config: &Config,
    request_api_key_store: &Arc<RequestApiKeyStore>,
    usage_recorder: &Arc<crate::usage::UsageRecorder>,
    account_manager: &Arc<DispatchManager>,
    runtime_event_health: &Arc<RuntimeEventHealth>,
    runtime_event_listener: tokio::task::JoinHandle<()>,
    audit_retention_task: tokio::task::JoinHandle<()>,
    usage_retention_task: tokio::task::JoinHandle<()>,
    quality_sample_retention_task: tokio::task::JoinHandle<()>,
    startup_pricing_sync_task: tokio::task::JoinHandle<()>,
    app: Router,
) {
    // 启动服务器
    let addr = format!("{}:{}", config.host, config.port);
    tracing::info!("启动 Anthropic API 端点: {}", addr);
    tracing::info!(
        count = request_api_key_store.len(),
        "已加载客户端请求 API Key"
    );
    tracing::info!("可用 API:");
    tracing::info!("  GET  /claude/v1/models");
    tracing::info!("  POST /claude/v1/messages");
    tracing::info!("  POST /claude/v1/messages/count_tokens");
    tracing::info!("  GET  /claude/na/v1/models");
    tracing::info!("  POST /claude/na/v1/messages");
    tracing::info!("  POST /claude/na/v1/messages/count_tokens");
    tracing::info!("  GET  /claude/ha/v1/models");
    tracing::info!("  POST /claude/ha/v1/messages");
    tracing::info!("  POST /claude/ha/v1/messages/count_tokens");
    tracing::info!("  GET  /claude/cc/v1/models");
    tracing::info!("  POST /claude/cc/v1/messages");
    tracing::info!("  POST /claude/cc/v1/messages/count_tokens");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap()
        .tap_io(enable_client_tcp_keepalive);
    let server_result = serve_until_shutdown(listener, app, || async {}).await;
    let shutdown_started_at = Instant::now();
    let shutdown_deadline = shutdown_started_at + BACKGROUND_SHUTDOWN_TOTAL_TIMEOUT;
    runtime_event_health.mark_disconnected();
    tokio::join!(
        abort_task_with_timeout("Redis runtime event listener", runtime_event_listener),
        abort_task_with_timeout("audit log retention", audit_retention_task),
        abort_task_with_timeout("usage record retention", usage_retention_task),
        abort_task_with_timeout(
            "account quality sample retention",
            quality_sample_retention_task
        ),
        abort_task_with_timeout("startup pricing sync", startup_pricing_sync_task),
    );

    // The stages below are independent; run them together so the usage drain gets the whole
    // budget instead of what is left after the others (the budget fits docker's 10 s window).
    let storage_stats = common::storage_task::best_effort_storage_task_stats();
    let drain_timeout = remaining_shutdown_budget(shutdown_deadline, BACKGROUND_DRAIN_TIMEOUT);
    let (usage_drain, storage_drain, external_release_drain) = tokio::join!(
        usage_recorder.drain(drain_timeout),
        common::storage_task::drain_best_effort_storage_tasks(drain_timeout),
        account_manager.drain_release_intents(drain_timeout),
    );
    tracing::info!(
        timed_out = usage_drain.timed_out,
        postgres_target = usage_drain.postgres.target,
        postgres_finished = usage_drain.postgres.finished,
        redis_target = usage_drain.redis.target,
        redis_finished = usage_drain.redis.finished,
        "Usage writer 排空阶段已结束"
    );
    tracing::info!(
        accepting = storage_stats.accepting,
        queued = storage_stats
            .queue_capacity
            .saturating_sub(storage_stats.queue_available),
        target = storage_drain.target,
        finished = storage_drain.finished,
        timed_out = storage_drain.timed_out,
        "后台存储任务排空阶段已结束"
    );
    tracing::info!(
        drained = external_release_drain.drained,
        pending = external_release_drain.pending,
        enqueued = external_release_drain.enqueued,
        completed = external_release_drain.completed,
        retries = external_release_drain.retries,
        worker_starts = external_release_drain.worker_starts,
        spawn_failures = external_release_drain.spawn_failures,
        "账号 Redis release intent 排空阶段已结束"
    );
    let usage_shutdown_timeout =
        remaining_shutdown_budget(shutdown_deadline, BACKGROUND_SHUTDOWN_TIMEOUT);
    let storage_shutdown_timeout =
        remaining_shutdown_budget(shutdown_deadline, BACKGROUND_SHUTDOWN_TIMEOUT);
    let (usage_report, storage_report) = tokio::join!(
        usage_recorder.shutdown(usage_shutdown_timeout),
        common::storage_task::shutdown_best_effort_storage_tasks(storage_shutdown_timeout),
    );
    tracing::info!(
        already_started = usage_report.already_started,
        drained = usage_report.drained,
        timed_out = usage_report.timed_out,
        postgres_abandoned = usage_report.postgres_abandoned,
        redis_abandoned = usage_report.redis_abandoned,
        postgres_accepted = usage_report.stats.writer_accepted,
        postgres_finished = usage_report.stats.writer_finished,
        redis_accepted = usage_report.stats.redis_writer_accepted,
        redis_finished = usage_report.stats.redis_writer_finished,
        "Usage writer 已停止"
    );
    tracing::info!(
        already_started = storage_report.already_started,
        drained = storage_report.drained,
        timed_out = storage_report.timed_out,
        abandoned = storage_report.abandoned,
        accepted = storage_report.stats.accepted,
        finished = storage_report.stats.finished,
        rejected_full = storage_report.stats.rejected_full,
        "后台存储任务执行器已停止"
    );
    tracing::info!(
        elapsed_ms = shutdown_started_at.elapsed().as_millis() as u64,
        total_budget_ms = BACKGROUND_SHUTDOWN_TOTAL_TIMEOUT.as_millis() as u64,
        deadline_exhausted = Instant::now() >= shutdown_deadline,
        "后台生命周期关闭完成"
    );

    if let Err(err) = usage_runtime_guard.release().await {
        panic!("释放 PgSQL usage runtime fence 失败: {err:#}");
    }

    if let Err(err) = server_result {
        panic!("HTTP 服务异常退出: {err}");
    }
}

fn observe_usage_record(record: &crate::usage::UsageRecord) {
    crate::diagnostics::capture::record("request_summary", Some(&record.id), || {
        serde_json::to_value(record).unwrap_or(serde_json::Value::Null)
    });
}
