#[allow(unused_imports)]
use super::*;

pub(crate) fn refresh_admin_api_key_from_runtime_config(
    config: &Config,
    admin_api_key_store: &admin::AdminApiKeyStore,
) {
    admin_api_key_store.replace(config.admin_api_key.clone().unwrap_or_default());
}

pub(crate) fn apply_request_api_key_runtime(
    config: &Config,
    request_api_key_store: &RequestApiKeyStore,
    request_admission: &anthropic::request_admission::RequestAdmissionController,
) {
    let policies = config.request_api_key_policies();
    let disabled = policies
        .iter()
        .filter(|policy| !policy.enabled)
        .map(|policy| policy.api_key.as_str())
        .collect::<Vec<_>>();
    request_api_key_store.replace_keys_with_disabled(config.request_api_keys(), disabled);

    let overrides = policies
        .iter()
        .filter_map(|policy| {
            let admission = policy.request_admission?;
            let identity = request_api_key_store.authenticate(&policy.api_key)?;
            Some((identity, admission))
        })
        .collect::<Vec<_>>();
    request_admission.update_policies(config.request_admission, overrides);
    request_admission.usage_limits().update_limits(
        policies
            .iter()
            .filter(|policy| policy.enabled)
            .map(|policy| {
                (
                    common::auth::request_api_key_id(&policy.api_key),
                    policy.usage_limits.clone(),
                )
            }),
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_redis_runtime_event_listener(
    runtime: Arc<model::runtime::RuntimeConfigStore>,
    redis_store: Arc<RedisStore>,
    usage_recorder: Arc<anthropic::usage::UsageRecorder>,

    account_manager: Arc<AccountManager>,
    admin_api_key_store: admin::AdminApiKeyStore,
    request_api_key_store: Arc<RequestApiKeyStore>,
    request_admission: Arc<anthropic::request_admission::RequestAdmissionController>,
    health: Arc<RuntimeEventHealth>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let config_channel = redis_store.runtime_config_changed_channel();
            let account_data_channel = redis_store.account_data_changed_channel();
            let mut pubsub = match redis_store.subscribe_runtime_events().await {
                Ok(pubsub) => pubsub,
                Err(err) => {
                    health.mark_subscribe_error();
                    tracing::warn!("订阅 Redis 运行时事件失败，5 秒后重试: {}", err);
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    continue;
                }
            };
            health.mark_connected();
            tracing::info!("已订阅 Redis 运行时事件");
            let mut stream = pubsub.on_message();
            let mut periodic_reload = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tokio::select! {
                    message = stream.next() => {
                        let Some(message) = message else {
                            break;
                        };
                        let channel = message.get_channel_name().to_string();
                        let payload = message
                            .get_payload::<String>()
                            .unwrap_or_else(|_| String::new());
                        health.mark_event();
                        if channel == config_channel {
                            match runtime.reload_from_postgres() {
                                Ok(true) => {
                                    let config = runtime.config();
                                    apply_request_api_key_runtime(
                                        &config,
                                        &request_api_key_store,
                                        &request_admission,
                                    );
                                    refresh_admin_api_key_from_runtime_config(
                                        &config,
                                        &admin_api_key_store,
                                    );
                                    usage_recorder.set_limit(config.usage_record_limit);
                                    tracing::info!(payload, "已根据 Redis 通知热加载运行配置");
                                }
                                Ok(false) => tracing::debug!(payload, "收到运行配置通知，但未执行热加载"),
                                Err(err) => tracing::warn!(payload, "热加载运行配置失败: {}", err),
                            }
                        } else if channel == account_data_channel {
                            if account_manager.observe_account_data_event(&payload) {
                                tracing::debug!(payload, "已失效跨实例账号数据快照");
                            } else {
                                tracing::debug!(payload, "忽略已观察或无效的账号数据通知");
                            }
                        }
                    }
                    _ = periodic_reload.tick() => {
                        match runtime.reload_from_postgres() {
                            Ok(true) => {
                                let config = runtime.config();
                                apply_request_api_key_runtime(
                                    &config,
                                    &request_api_key_store,
                                    &request_admission,
                                );
                                refresh_admin_api_key_from_runtime_config(
                                    &config,
                                    &admin_api_key_store,
                                );
                                usage_recorder.set_limit(config.usage_record_limit);
                            }
                            Ok(false) => {}
                            Err(err) => tracing::warn!("定时热加载运行配置失败: {}", err),
                        }
                    }
                }
            }
            health.mark_disconnected();
            tracing::warn!("Redis 运行时事件订阅已断开，准备重新订阅");
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    })
}
