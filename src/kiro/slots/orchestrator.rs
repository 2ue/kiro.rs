//! P2-1 槽位编排器 + P2-3 状态机运行时 + P2-2 总线客户端调度（网关侧）。
//!
//! `SlotPool` 是网关进程内嵌的 supervisor（对齐 vm2api `CodexKernelSupervisor` 同进程
//! 形态）：管理全部槽位容器的生命周期、健康探测、状态派生、认证材料下发与会话粘性。
//! `slots.enabled=false`（默认）时整个模块不启动、不写任何槽位表行，直连域行为不变。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::kiro::model::credentials::KiroCredentials;
use crate::kiro::provider::KiroProvider;
use crate::kiro::token_manager::MultiTokenManager;
use crate::model::config::SlotsConfig;
use crate::storage::kiro_api_keys::StoredKiroApiKey;
use crate::storage::postgres::{PostgresStore, ProxyResourceRow};

use super::bus::{SlotBusClient, SlotChatRequest, SlotChatStream, SlotHealth};
use super::daemon::SlotAuthFile;
use super::docker::{ContainerSpec, DockerApi, DockerClient};
use super::keys::{self, KeyRotationOutcome, SlotKeySelection};
use super::profile::{self, SlotProfile};
use super::state::{
    ContainerObservation, CredentialObservation, EgressObservation, FleetObservation,
    KeyObservation, SlotDesiredState, SlotObservations, SlotScheduleStateKind, SlotStateDecision,
    UsageWindowObservation, derive_slot_state,
};
use super::storage::{self, SlotEventRecord, SlotRecord};

pub const SLOT_LIFECYCLE_CREATING: &str = "creating";
pub const SLOT_LIFECYCLE_RUNNING: &str = "running";
pub const SLOT_LIFECYCLE_DEGRADED: &str = "degraded";
pub const SLOT_LIFECYCLE_STOPPED: &str = "stopped";

/// 槽位选择结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotSelectionOutcome {
    /// 池里没有任何槽位（slots 关闭或未开槽）：请求继续走直连域。
    NoSlots,
    /// 选中某个槽位（credential_id）。
    Selected(u64),
    /// 有槽位但当前都不可调度：返回 503，不静默回落直连域。
    Unavailable { reason: String },
}

#[derive(Debug, Clone)]
pub struct SlotRuntimeState {
    pub credential_id: u64,
    pub name: String,
    pub desired_state: SlotDesiredState,
    pub container: ContainerObservation,
    pub daemon_boot_id: Option<String>,
    pub health_failures: u32,
    pub last_health_at: Option<DateTime<Utc>>,
    pub health: Option<serde_json::Value>,
    pub lifecycle_state: String,
    pub decision: SlotStateDecision,
    pub in_flight: u32,
    pub key_state: KeyObservation,
    pub egress_proxy_resource_id: Option<u64>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct SlotSessionBinding {
    credential_id: u64,
    cli_session: Option<String>,
    soft_failures: u32,
    last_used_at: DateTime<Utc>,
}

/// 槽位列表视图（admin API）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotView {
    pub credential_id: u64,
    pub name: String,
    pub desired_state: String,
    pub lifecycle_state: String,
    pub schedule_state: String,
    pub schedule_reason: Option<String>,
    pub container_state: String,
    pub daemon_boot_id: Option<String>,
    pub in_flight: u32,
    pub egress_proxy_resource_id: Option<u64>,
    pub key_state: String,
    pub last_health_at: Option<DateTime<Utc>>,
    pub image_tag: String,
    pub cli_version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotSummary {
    pub total: usize,
    pub by_schedule_state: HashMap<String, usize>,
    pub by_reason: HashMap<String, usize>,
    pub in_flight: u32,
}

pub struct SlotPool {
    token_manager: Arc<MultiTokenManager>,
    postgres_store: Arc<PostgresStore>,
    kiro_provider: Arc<KiroProvider>,
    docker: Arc<dyn DockerApi>,
    states: RwLock<HashMap<u64, SlotRuntimeState>>,
    sessions: parking_lot::Mutex<HashMap<String, SlotSessionBinding>>,
    has_slots: AtomicBool,
    schema_ready: AtomicBool,
    reconcile_lock: tokio::sync::Mutex<()>,
}

impl SlotPool {
    pub fn new(
        token_manager: Arc<MultiTokenManager>,
        postgres_store: Arc<PostgresStore>,
        kiro_provider: Arc<KiroProvider>,
        config: &SlotsConfig,
    ) -> Self {
        Self {
            token_manager,
            postgres_store,
            kiro_provider,
            docker: Arc::new(DockerClient::new(config.docker_socket.clone())),
            states: RwLock::new(HashMap::new()),
            sessions: parking_lot::Mutex::new(HashMap::new()),
            has_slots: AtomicBool::new(false),
            schema_ready: AtomicBool::new(false),
            reconcile_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn config(&self) -> SlotsConfig {
        self.token_manager.runtime_config().slots
    }

    pub fn is_enabled(&self) -> bool {
        self.config().enabled
    }

    pub fn has_any_slot(&self) -> bool {
        self.has_slots.load(Ordering::Relaxed)
    }

    fn credential_vm_enabled(&self, credential_id: u64) -> bool {
        self.token_manager.credential_is_vm_enabled(credential_id)
    }

    fn pool(&self) -> &sqlx::PgPool {
        self.postgres_store.pool()
    }

    async fn ensure_schema(&self) -> Result<()> {
        if self.schema_ready.load(Ordering::Relaxed) {
            return Ok(());
        }
        storage::ensure_schema(self.pool()).await?;
        self.schema_ready.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn state_dir_for(&self, config: &SlotsConfig, credential_id: u64) -> PathBuf {
        PathBuf::from(&config.state_dir).join(credential_id.to_string())
    }

    fn socket_path_for(&self, config: &SlotsConfig, credential_id: u64) -> PathBuf {
        PathBuf::from(&config.socket_dir).join(format!("slot-{credential_id}.sock"))
    }

    fn token_path_for(&self, config: &SlotsConfig, credential_id: u64) -> PathBuf {
        self.state_dir_for(config, credential_id)
            .join("internal.token")
    }

    fn network_name(config: &SlotsConfig, credential_id: u64) -> String {
        format!("{}-{}", config.network_prefix.trim(), credential_id)
    }

    fn remove_slot_files(&self, config: &SlotsConfig, credential_id: u64) {
        let socket_path = self.socket_path_for(config, credential_id);
        if let Err(error) = std::fs::remove_file(&socket_path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(
                credential_id,
                path = %socket_path.display(),
                error = %error,
                "删除槽位 socket 失败"
            );
        }
        let state_dir = self.state_dir_for(config, credential_id);
        if let Err(error) = std::fs::remove_dir_all(&state_dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                credential_id,
                path = %state_dir.display(),
                error = %error,
                "删除槽位状态目录失败"
            );
        }
    }

    /// 回收槽位容器和网络（保留槽位记录与状态卷，供再次开启时原环境重建）。
    async fn cleanup_slot_runtime(
        &self,
        config: &SlotsConfig,
        slot: &SlotRecord,
        container_present: bool,
    ) -> Result<()> {
        if container_present || slot.container_id.is_some() {
            let _ = self.docker.stop_container(&slot.name, 10).await;
        }
        if let Err(error) = self.docker.remove_container(&slot.name, true).await {
            tracing::warn!(
                credential_id = slot.credential_id,
                container = %slot.name,
                error = %error,
                "回收槽位容器失败"
            );
        }
        let network = Self::network_name(config, slot.credential_id);
        if let Err(error) = self.docker.remove_network(&network).await {
            tracing::warn!(
                credential_id = slot.credential_id,
                network = %network,
                error = %error,
                "回收槽位网络失败"
            );
        }
        if slot.container_id.is_some() {
            storage::set_container_id(self.pool(), slot.credential_id, None).await?;
        }
        self.sessions
            .lock()
            .retain(|_, binding| binding.credential_id != slot.credential_id);
        Ok(())
    }

    fn slot_id_from_name(name: &str, prefix: &str) -> Option<u64> {
        let prefix = prefix.trim().trim_end_matches('-');
        if prefix.is_empty() {
            return None;
        }
        let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
        if rest.is_empty() || !rest.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        rest.parse::<u64>().ok()
    }

    /// 清理已删除/销毁槽位留下的孤儿容器、网络、状态目录、socket 和内存态。
    async fn cleanup_orphan_slot_resources(&self, config: &SlotsConfig, active_ids: &HashSet<u64>) {
        match self.docker.list_container_names().await {
            Ok(names) => {
                for name in names {
                    let Some(id) = Self::slot_id_from_name(&name, "kiro-slot") else {
                        continue;
                    };
                    if active_ids.contains(&id) {
                        continue;
                    }
                    tracing::warn!(
                        credential_id = id,
                        container = %name,
                        "清理孤儿槽位容器"
                    );
                    if let Err(error) = self.docker.remove_container(&name, true).await {
                        tracing::warn!(container = %name, error = %error, "清理孤儿槽位容器失败");
                    }
                }
            }
            Err(error) => tracing::debug!(error = %error, "列出槽位容器失败，跳过孤儿容器清理"),
        }
        match self.docker.list_network_names().await {
            Ok(names) => {
                for name in names {
                    let Some(id) = Self::slot_id_from_name(&name, &config.network_prefix) else {
                        continue;
                    };
                    if active_ids.contains(&id) {
                        continue;
                    }
                    tracing::warn!(credential_id = id, network = %name, "清理孤儿槽位网络");
                    if let Err(error) = self.docker.remove_network(&name).await {
                        tracing::warn!(network = %name, error = %error, "清理孤儿槽位网络失败");
                    }
                }
            }
            Err(error) => tracing::debug!(error = %error, "列出槽位网络失败，跳过孤儿网络清理"),
        }
        if let Ok(entries) = std::fs::read_dir(&config.state_dir) {
            for entry in entries.flatten() {
                let Some(id) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse::<u64>().ok())
                else {
                    continue;
                };
                if active_ids.contains(&id) {
                    continue;
                }
                let path = entry.path();
                if path.is_dir() {
                    tracing::warn!(credential_id = id, path = %path.display(), "清理孤儿槽位状态目录");
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(&config.socket_dir) {
            for entry in entries.flatten() {
                let Some(id) = entry.file_name().to_str().and_then(|name| {
                    name.strip_prefix("slot-")
                        .and_then(|rest| rest.strip_suffix(".sock"))
                        .and_then(|value| value.parse::<u64>().ok())
                }) else {
                    continue;
                };
                if active_ids.contains(&id) {
                    continue;
                }
                tracing::warn!(credential_id = id, path = %entry.path().display(), "清理孤儿槽位 socket");
                let _ = std::fs::remove_file(entry.path());
            }
        }
        self.states.write().retain(|id, _| active_ids.contains(id));
        self.sessions
            .lock()
            .retain(|_, binding| active_ids.contains(&binding.credential_id));
    }

    fn bus_client(&self, config: &SlotsConfig, credential_id: u64) -> Result<SlotBusClient> {
        let token_path = self.token_path_for(config, credential_id);
        let token = std::fs::read_to_string(&token_path)
            .with_context(|| format!("读取槽位 token 失败: {}", token_path.display()))?
            .trim()
            .to_string();
        if token.is_empty() {
            bail!("槽位 token 为空: {}", token_path.display());
        }
        Ok(SlotBusClient::new(
            self.socket_path_for(config, credential_id),
            token,
        ))
    }

    /// 启动后台 reconcile 循环（由 main 在 slots.enabled 时调用）。
    pub fn start_background(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let pool = self.clone();
        tokio::spawn(async move {
            loop {
                let config = pool.config();
                if config.enabled
                    && let Err(error) = pool.reconcile_once().await
                {
                    tracing::warn!(error = %error, "槽位 reconcile 失败");
                }
                let interval = pool.config().reconcile_interval_secs.max(5);
                tokio::time::sleep(Duration::from_secs(interval)).await;
            }
        })
    }

    fn credential_snapshot(
        &self,
        credential_id: u64,
    ) -> Option<crate::kiro::token_manager::CredentialEntrySnapshot> {
        self.token_manager
            .runtime_snapshot_for_ids(&[credential_id])
            .entries
            .into_iter()
            .next()
    }

    fn credential_observation(&self, credential_id: u64) -> CredentialObservation {
        let Some(entry) = self.credential_snapshot(credential_id) else {
            return CredentialObservation::Disabled;
        };
        if entry.disabled {
            return CredentialObservation::Disabled;
        }
        if entry.cooled_down {
            return CredentialObservation::Cooldown;
        }
        if entry.rate_limited {
            return CredentialObservation::RateLimited;
        }
        CredentialObservation::Ok
    }

    fn credential_by_id(&self, credential_id: u64) -> Option<KiroCredentials> {
        self.token_manager
            .export_credentials()
            .into_iter()
            .find(|credential| credential.id == Some(credential_id))
    }

    fn pepper_bytes(config: &SlotsConfig) -> Vec<u8> {
        config
            .profile_pepper
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var("KIRO_SLOT_PROFILE_PEPPER")
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| "kiro-rs-slot-profile-default-pepper".to_string())
            .into_bytes()
    }

    fn derive_profile(
        &self,
        config: &SlotsConfig,
        credential: &KiroCredentials,
        credential_id: u64,
    ) -> SlotProfile {
        let material = profile::account_material_for_credentials(credential);
        let mut slot_profile = profile::derive_slot_profile(
            &Self::pepper_bytes(config),
            credential_id,
            &material,
            credential.proxy_resource_id,
            None,
        );
        slot_profile.kiro_cli_version = config.kiro_cli_version.clone();
        slot_profile
    }

    async fn egress_proxy_row(
        &self,
        credential: &KiroCredentials,
    ) -> Result<Option<ProxyResourceRow>> {
        match credential.proxy_resource_id {
            Some(id) => self
                .postgres_store
                .get_proxy_resource(id)
                .await
                .with_context(|| format!("查询代理资源 {id} 失败")),
            None => Ok(None),
        }
    }

    fn egress_proxy_url(row: &ProxyResourceRow) -> String {
        if let (Some(username), Some(password)) =
            (row.proxy_username.as_deref(), row.proxy_password.as_deref())
            && !username.is_empty()
            && let Ok(mut url) = url::Url::parse(&row.proxy_url)
        {
            let _ = url.set_username(username);
            let _ = url.set_password(Some(password));
            return url.to_string();
        }
        row.proxy_url.clone()
    }

    /// 确保凭据有可注入槽位的认证材料：优先 ksk_ key（已有或自动铸造），否则回退 OAuth。
    async fn resolve_auth_file(
        &self,
        config: &SlotsConfig,
        credential_id: u64,
        credential: &KiroCredentials,
    ) -> Result<SlotAuthFile> {
        if credential.is_api_key_credential() {
            let raw = credential
                .kiro_api_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("API Key 凭据缺少 kiroApiKey"))?;
            let api_key = raw.split('|').next().unwrap_or(raw).trim().to_string();
            return Ok(SlotAuthFile {
                mode: "api_key".to_string(),
                api_key: Some(api_key),
                region: credential.region.clone(),
                ..Default::default()
            });
        }
        let selection = keys::ensure_slot_key(self.pool(), credential_id, credential_id).await?;
        let stored_key = selection.key().cloned();
        let stored_key = match stored_key {
            Some(key) => Some(key),
            None if config.auto_mint_api_key => {
                match keys::mint_key_for_credential(
                    &self.kiro_provider,
                    self.pool(),
                    credential_id,
                    &keys::slot_key_label(&config.key_label, credential_id),
                )
                .await
                {
                    Ok(key) => {
                        let _ = storage::bind_key(
                            self.pool(),
                            credential_id,
                            credential_id,
                            &key.key_id,
                            "active",
                        )
                        .await;
                        Some(key)
                    }
                    Err(error) => {
                        tracing::warn!(
                            credential_id,
                            error = %error,
                            "自动铸造 ksk_ key 失败，槽位回退 OAuth 客户端注入"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        if let Some(key) = stored_key {
            return Ok(SlotAuthFile {
                mode: "api_key".to_string(),
                api_key: Some(key.api_key),
                region: Some(key.region),
                profile_arn: Some(key.profile_arn),
                ..Default::default()
            });
        }
        // 回退：OAuth access token 由 daemon 在 ACP `--auth-method client` 下应答
        // `_kiro/auth/getAccessToken` 注入，不需要 ksk_ key。
        let context = self
            .token_manager
            .acquire_context_for_credential(credential_id)
            .await
            .with_context(|| format!("获取凭据 {credential_id} 的 OAuth 上下文失败"))?;
        let current = context.credentials;
        let access_token = current
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("凭据 {credential_id} 缺少 OAuth access token"))?
            .to_string();
        Ok(SlotAuthFile {
            mode: "oauth".to_string(),
            access_token: Some(access_token),
            expires_at: current.expires_at.clone(),
            profile_arn: current.profile_arn.clone(),
            auth_method: current.auth_method.clone(),
            provider: current.provider.clone(),
            region: current.region.clone(),
            ..Default::default()
        })
    }

    fn write_auth_file(
        &self,
        config: &SlotsConfig,
        credential_id: u64,
        auth: &SlotAuthFile,
    ) -> Result<()> {
        let dir = self.state_dir_for(config, credential_id);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("创建槽位状态目录失败: {}", dir.display()))?;
        let path = dir.join("auth.json");
        let temp = dir.join("auth.json.tmp");
        let bytes = serde_json::to_vec_pretty(auth)?;
        std::fs::write(&temp, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&temp, &path)?;
        Ok(())
    }

    /// 把最新认证材料推到槽位状态卷（OAuth token 刷新后由 reconcile / 请求前调用）。
    pub async fn push_auth(&self, credential_id: u64) -> Result<()> {
        let config = self.config();
        let Some(credential) = self.credential_by_id(credential_id) else {
            bail!("凭据不存在: {credential_id}");
        };
        let auth = self
            .resolve_auth_file(&config, credential_id, &credential)
            .await?;
        self.write_auth_file(&config, credential_id, &auth)?;
        Ok(())
    }

    /// 开通槽位：派生画像、准备认证材料、写入 slots 表、创建并启动容器（出口绑定 fail-closed）。
    async fn provision_slot_locked(&self, credential_id: u64) -> Result<SlotRecord> {
        let config = self.config();
        if !config.enabled {
            bail!("slots.enabled=false，槽位功能未启用");
        }
        self.ensure_schema().await?;
        let Some(credential) = self.credential_by_id(credential_id) else {
            bail!("凭据不存在: {credential_id}");
        };
        if !credential.is_vm_enabled() {
            bail!("账号 #{credential_id} 未开启 VM（vmEnabled=false）");
        }
        if let Some(existing) = storage::get_slot(self.pool(), credential_id).await?
            && existing.deleted_at.is_none()
        {
            return Ok(existing);
        }
        let slots = storage::list_slots(self.pool()).await?;
        if config.max_slots > 0 && slots.len() >= config.max_slots {
            bail!("槽位数量已达上限 maxSlots={}", config.max_slots);
        }

        let slot_profile = self.derive_profile(&config, &credential, credential_id);
        let image = format!("{}:{}", config.image_repo.trim(), config.image_tag.trim());
        let proxy_row = self.egress_proxy_row(&credential).await?;
        let egress_bound = if config.require_egress_proxy {
            proxy_row
                .as_ref()
                .is_some_and(|row| row.enabled && !row.proxy_url.trim().is_empty())
        } else {
            true
        };
        let disabled =
            self.credential_observation(credential_id) == CredentialObservation::Disabled;

        let state_dir = self.state_dir_for(&config, credential_id);
        std::fs::create_dir_all(&state_dir)?;
        let token_path = self.token_path_for(&config, credential_id);
        if !token_path.exists() {
            let token = format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            std::fs::write(&token_path, token.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600));
            }
        }

        let initial_decision = if !egress_bound {
            SlotStateDecision::unschedulable(super::state::SlotUnschedulableReason::EgressUnbound)
        } else if disabled {
            SlotStateDecision::off()
        } else {
            SlotStateDecision::unschedulable(super::state::SlotUnschedulableReason::ContainerAbsent)
        };
        let record = storage::upsert_slot(
            self.pool(),
            credential_id,
            &format!("kiro-slot-{credential_id}"),
            &image,
            &config.kiro_cli_version,
            credential.proxy_resource_id,
            &slot_profile.to_json(&config.kiro_cli_version),
            profile::SLOT_PROFILE_VERSION,
            SLOT_LIFECYCLE_CREATING,
            initial_decision.state.as_str(),
            initial_decision.reason_string(),
        )
        .await?;
        storage::record_event(
            self.pool(),
            credential_id,
            None,
            "created",
            Some("slot_created"),
            Some(&json!({
                "image": image,
                "egressBound": egress_bound,
                "profileDigest": slot_profile.profile_digest,
            })),
        )
        .await?;
        self.has_slots.store(true, Ordering::Relaxed);

        // 认证材料先落盘（0600 状态卷），容器启动后 daemon 读取。
        match self
            .resolve_auth_file(&config, credential_id, &credential)
            .await
        {
            Ok(auth) => {
                self.write_auth_file(&config, credential_id, &auth)?;
            }
            Err(error) => {
                tracing::warn!(credential_id, error = %error, "准备槽位认证材料失败");
                storage::record_event(
                    self.pool(),
                    credential_id,
                    None,
                    "auth_prepare_failed",
                    Some("key_injection_failed"),
                    Some(&json!({"error": error.to_string()})),
                )
                .await?;
            }
        }

        if !egress_bound {
            self.refresh_states_from_db().await?;
            return Ok(storage::get_slot(self.pool(), credential_id)
                .await?
                .unwrap_or(record));
        }

        let spec = self.build_container_spec(
            &config,
            credential_id,
            &slot_profile,
            &image,
            proxy_row.as_ref(),
        );
        let network = Self::network_name(&config, credential_id);
        if let Err(error) = self
            .docker
            .ensure_network(&network, &config.network_pool)
            .await
        {
            tracing::warn!(credential_id, network = %network, error = %error, "创建槽位网络失败");
            storage::record_event(
                self.pool(),
                credential_id,
                Some("creating"),
                "container_create_failed",
                Some("network_failed"),
                Some(&json!({"error": error.to_string()})),
            )
            .await?;
            self.refresh_states_from_db().await?;
            return storage::get_slot(self.pool(), credential_id)
                .await?
                .ok_or_else(|| anyhow!("槽位记录写入后读取失败"));
        }
        let _ = self
            .docker
            .remove_container(&format!("kiro-slot-{credential_id}"), true)
            .await;
        match self
            .docker
            .create_container(&ContainerSpec {
                network: Some(network),
                ..spec
            })
            .await
        {
            Ok(container_id) => {
                storage::set_container_id(self.pool(), credential_id, Some(&container_id)).await?;
                if let Err(error) = self
                    .docker
                    .start_container(&format!("kiro-slot-{credential_id}"))
                    .await
                {
                    tracing::warn!(credential_id, error = %error, "启动槽位容器失败");
                    storage::record_event(
                        self.pool(),
                        credential_id,
                        Some("creating"),
                        "start_failed",
                        Some("start_failed"),
                        Some(&json!({"error": error.to_string()})),
                    )
                    .await?;
                } else {
                    storage::record_event(
                        self.pool(),
                        credential_id,
                        Some("creating"),
                        "running",
                        Some("container_started"),
                        None,
                    )
                    .await?;
                }
            }
            Err(error) => {
                tracing::warn!(credential_id, error = %error, "创建槽位容器失败");
                storage::record_event(
                    self.pool(),
                    credential_id,
                    Some("creating"),
                    "container_create_failed",
                    Some("start_failed"),
                    Some(&json!({"error": error.to_string()})),
                )
                .await?;
            }
        }
        self.refresh_states_from_db().await?;
        storage::get_slot(self.pool(), credential_id)
            .await?
            .ok_or_else(|| anyhow!("槽位记录写入后读取失败"))
    }

    fn build_container_spec(
        &self,
        config: &SlotsConfig,
        credential_id: u64,
        slot_profile: &SlotProfile,
        image: &str,
        proxy_row: Option<&ProxyResourceRow>,
    ) -> ContainerSpec {
        let egress_proxy = proxy_row
            .filter(|row| row.enabled)
            .map(Self::egress_proxy_url);
        let mut env: Vec<(String, String)> = slot_profile
            .container_env(egress_proxy.as_deref())
            .into_iter()
            .collect();
        env.push((
            "SLOT_DAEMON_ENGINE".to_string(),
            config.daemon_engine.clone(),
        ));
        env.push((
            "SLOT_DAEMON_MAX_CONCURRENT".to_string(),
            config.max_concurrent_per_slot.max(1).to_string(),
        ));
        env.push((
            "SLOT_DAEMON_REQUEST_TIMEOUT_SECS".to_string(),
            config.request_timeout_secs.max(30).to_string(),
        ));
        let socket_dir = config.socket_dir.clone();
        let state_dir = self
            .state_dir_for(config, credential_id)
            .to_string_lossy()
            .to_string();
        let state_dir_in_container = "/var/lib/kiro-slot".to_string();
        ContainerSpec {
            name: format!("kiro-slot-{credential_id}"),
            image: image.to_string(),
            hostname: slot_profile.hostname.clone(),
            env,
            labels: vec![
                (
                    "kiro.slot.credential_id".to_string(),
                    credential_id.to_string(),
                ),
                (
                    "kiro.slot.profile_version".to_string(),
                    profile::SLOT_PROFILE_VERSION.to_string(),
                ),
            ],
            binds: vec![
                format!("{socket_dir}:/run/kiro-slot"),
                format!("{state_dir}:{state_dir_in_container}"),
            ],
            network: None,
            memory_bytes: config
                .slot_memory_mb
                .map(|mb| (mb as i64).saturating_mul(1024 * 1024)),
            restart_policy: "unless-stopped".to_string(),
            cmd: vec![
                "kiro-rs".to_string(),
                "slot-daemon".to_string(),
                "--slot-id".to_string(),
                credential_id.to_string(),
                "--socket".to_string(),
                format!("/run/kiro-slot/slot-{credential_id}.sock"),
                "--auth-file".to_string(),
                format!("{state_dir_in_container}/auth.json"),
                "--state-dir".to_string(),
                state_dir_in_container.to_string(),
                "--engine".to_string(),
                config.daemon_engine.clone(),
                "--max-concurrent".to_string(),
                config.max_concurrent_per_slot.max(1).to_string(),
                "--request-timeout-secs".to_string(),
                config.request_timeout_secs.max(30).to_string(),
            ],
            working_dir: Some("/home/kiro".to_string()),
            user: None,
        }
    }

    async fn refresh_states_from_db(&self) -> Result<()> {
        let slots = storage::list_slots(self.pool()).await?;
        self.has_slots.store(!slots.is_empty(), Ordering::Relaxed);
        let mut states = self.states.write();
        for slot in slots {
            let decision = SlotStateDecision {
                state: SlotScheduleStateKind::parse(&slot.schedule_state)
                    .unwrap_or(SlotScheduleStateKind::Unschedulable),
                unschedulable_reason: slot
                    .schedule_reason
                    .as_deref()
                    .and_then(super::state::SlotUnschedulableReason::parse),
                restricted_reason: slot
                    .schedule_reason
                    .as_deref()
                    .and_then(super::state::SlotRestrictedReason::parse),
            };
            let entry = states
                .entry(slot.credential_id)
                .or_insert_with(|| SlotRuntimeState {
                    credential_id: slot.credential_id,
                    name: slot.name.clone(),
                    desired_state: SlotDesiredState::parse(&slot.desired_state)
                        .unwrap_or(SlotDesiredState::On),
                    container: ContainerObservation::Absent,
                    daemon_boot_id: None,
                    health_failures: 0,
                    last_health_at: slot.last_health_at,
                    health: slot.health.clone(),
                    lifecycle_state: slot.lifecycle_state.clone(),
                    decision: decision.clone(),
                    in_flight: 0,
                    key_state: KeyObservation::Ready,
                    egress_proxy_resource_id: slot.egress_proxy_resource_id,
                    updated_at: Utc::now(),
                });
            entry.name = slot.name;
            entry.desired_state =
                SlotDesiredState::parse(&slot.desired_state).unwrap_or(SlotDesiredState::On);
            entry.lifecycle_state = slot.lifecycle_state;
            entry.decision = decision;
            entry.egress_proxy_resource_id = slot.egress_proxy_resource_id;
            entry.last_health_at = slot.last_health_at;
            entry.health = slot.health;
        }
        Ok(())
    }

    /// 一次 reconcile：观测 → 状态派生 → 落库/事件 → 生命周期动作。
    pub async fn reconcile_once(&self) -> Result<()> {
        let _guard = self.reconcile_lock.lock().await;
        self.reconcile_once_locked().await
    }

    /// 立即对单个凭据槽位执行一次 reconcile（禁用/启用/VM 开关联动使用）。
    pub async fn reconcile_credential(&self, credential_id: u64) -> Result<()> {
        let _guard = self.reconcile_lock.lock().await;
        self.reconcile_credential_locked(credential_id).await
    }

    async fn reconcile_credential_locked(&self, credential_id: u64) -> Result<()> {
        self.ensure_schema().await?;
        let Some(slot) = storage::get_slot(self.pool(), credential_id).await? else {
            return Ok(());
        };
        if slot.deleted_at.is_some() {
            return Ok(());
        }
        let config = self.config();
        self.reconcile_slot(&config, &slot).await
    }

    async fn reconcile_once_locked(&self) -> Result<()> {
        if !self.is_enabled() {
            return Ok(());
        }
        self.ensure_schema().await?;
        let config = self.config();
        let mut slots = storage::list_slots(self.pool()).await?;
        self.has_slots.store(!slots.is_empty(), Ordering::Relaxed);
        if slots.is_empty() && config.auto_provision_existing {
            let _ = self.provision_missing_locked().await;
        }
        let existing_ids: Vec<u64> = slots.iter().map(|slot| slot.credential_id).collect();
        for slot in &mut slots {
            if self.credential_by_id(slot.credential_id).is_none() {
                if let Err(error) = self.destroy_slot_locked(slot.credential_id).await {
                    tracing::warn!(
                        credential_id = slot.credential_id,
                        error = %error,
                        "凭据已删除，销毁残留槽位失败"
                    );
                }
                continue;
            }
            if !self.credential_vm_enabled(slot.credential_id) && slot.desired_state != "off" {
                let _ = storage::set_desired_state(self.pool(), slot.credential_id, "off").await;
                let _ = storage::record_event(
                    self.pool(),
                    slot.credential_id,
                    None,
                    "off",
                    Some("vm_disabled"),
                    None,
                )
                .await;
                slot.desired_state = "off".to_string();
            }
            if let Err(error) = self.reconcile_slot(&config, slot).await {
                tracing::warn!(credential_id = slot.credential_id, error = %error, "槽位 reconcile 单槽失败");
            }
        }
        if config.auto_provision_existing {
            let credentials = self.token_manager.export_credentials();
            for credential in credentials {
                let Some(id) = credential.id else { continue };
                if existing_ids.contains(&id) {
                    continue;
                }
                if !credential.is_vm_enabled() {
                    continue;
                }
                if self.credential_observation(id) == CredentialObservation::Disabled {
                    continue;
                }
                if let Err(error) = self.provision_slot_locked(id).await {
                    tracing::debug!(credential_id = id, error = %error, "自动开槽跳过");
                }
                let current = storage::list_slots(self.pool()).await?;
                if config.max_slots > 0 && current.len() >= config.max_slots {
                    break;
                }
            }
        }
        let active_slots = storage::list_slots(self.pool()).await?;
        self.has_slots
            .store(!active_slots.is_empty(), Ordering::Relaxed);
        let active_ids: HashSet<u64> = active_slots.iter().map(|slot| slot.credential_id).collect();
        self.cleanup_orphan_slot_resources(&config, &active_ids)
            .await;
        Ok(())
    }

    async fn observe_container(
        &self,
        config: &SlotsConfig,
        slot: &SlotRecord,
        expected_image: &str,
    ) -> ContainerObservation {
        let info = match self.docker.inspect_container(&slot.name).await {
            Ok(info) => info,
            Err(error) => {
                tracing::debug!(credential_id = slot.credential_id, error = %error, "inspect 槽位容器失败");
                None
            }
        };
        let Some(info) = info else {
            return ContainerObservation::Absent;
        };
        if info.state == "restarting" {
            return ContainerObservation::RestartBackoff;
        }
        if !info.running {
            if info.state == "exited" || info.state == "dead" {
                return ContainerObservation::ContainerExited;
            }
            return ContainerObservation::Absent;
        }
        if !expected_image.is_empty() && !info.image.is_empty() && info.image != expected_image {
            return ContainerObservation::ImageMismatch;
        }
        match self.bus_client(config, slot.credential_id) {
            Ok(client) => match tokio::time::timeout(Duration::from_secs(2), client.health()).await
            {
                Ok(Ok(health)) if health.slot_id == slot.credential_id => {
                    ContainerObservation::Running { daemon_ok: true }
                }
                _ => ContainerObservation::Running { daemon_ok: false },
            },
            Err(_) => ContainerObservation::Running { daemon_ok: false },
        }
    }

    async fn reconcile_slot(&self, config: &SlotsConfig, slot: &SlotRecord) -> Result<()> {
        let expected_image = format!("{}:{}", config.image_repo.trim(), config.image_tag.trim());
        let mut container = self.observe_container(config, slot, &expected_image).await;
        let credential = self.credential_observation(slot.credential_id);
        let egress = match (slot.egress_proxy_resource_id, config.require_egress_proxy) {
            (None, true) => EgressObservation::Unbound,
            (Some(id), _) => match self.postgres_store.get_proxy_resource(id).await? {
                Some(row) if row.enabled && !row.proxy_url.trim().is_empty() => {
                    EgressObservation::Bound
                }
                _ => EgressObservation::Unbound,
            },
            (None, false) => EgressObservation::Bound,
        };
        let key = match self.credential_by_id(slot.credential_id) {
            Some(credential_data) if credential_data.is_api_key_credential() => {
                KeyObservation::Ready
            }
            Some(_) => {
                match keys::ensure_slot_key(self.pool(), slot.credential_id, slot.credential_id)
                    .await
                {
                    Ok(SlotKeySelection::Bound { .. }) => KeyObservation::Ready,
                    Ok(SlotKeySelection::Missing) => {
                        if config.auto_mint_api_key {
                            // 无 key 时槽位走 OAuth ACP 客户端注入，不视为不可调度。
                            KeyObservation::Ready
                        } else {
                            KeyObservation::Ready
                        }
                    }
                    Err(error) => {
                        tracing::debug!(credential_id = slot.credential_id, error = %error, "读取槽位 key 绑定失败");
                        KeyObservation::Ready
                    }
                }
            }
            None => KeyObservation::Ready,
        };
        let desired_state =
            SlotDesiredState::parse(&slot.desired_state).unwrap_or(SlotDesiredState::On);
        let observations = SlotObservations {
            desired_state,
            container: container.clone(),
            credential,
            usage_window: UsageWindowObservation::Ok,
            egress,
            key,
            fleet_breaker: FleetObservation::Closed,
            maintenance: false,
            cli_crash_loop: false,
            slot_mismatch: false,
            egress_cooldown: false,
            key_rotation: false,
            startup_warmup: false,
        };
        let decision = derive_slot_state(&observations);
        let lifecycle_state = match decision.state {
            SlotScheduleStateKind::On | SlotScheduleStateKind::Restricted => {
                SLOT_LIFECYCLE_RUNNING.to_string()
            }
            SlotScheduleStateKind::Off => SLOT_LIFECYCLE_STOPPED.to_string(),
            SlotScheduleStateKind::Unschedulable => {
                if matches!(container, ContainerObservation::Running { .. }) {
                    SLOT_LIFECYCLE_DEGRADED.to_string()
                } else {
                    SLOT_LIFECYCLE_CREATING.to_string()
                }
            }
        };
        let health = match &container {
            ContainerObservation::Running { daemon_ok } => Some(json!({
                "container": "running",
                "daemonOk": daemon_ok,
            })),
            other => Some(json!({"container": format!("{other:?}")})),
        };
        let previous_state = slot.schedule_state.clone();
        let previous_reason = slot.schedule_reason.clone();
        let changed = storage::update_observed_state(
            self.pool(),
            slot.credential_id,
            &lifecycle_state,
            decision.state.as_str(),
            decision.reason_string(),
            Some(&json!({
                "unschedulable": decision.unschedulable_reason.map(|r| r.as_str()),
                "restricted": decision.restricted_reason.map(|r| r.as_str()),
            })),
            health.as_ref(),
            Some(Utc::now()),
        )
        .await?;
        if changed
            || previous_state != decision.state.as_str()
            || previous_reason.as_deref() != decision.reason_string()
        {
            let _ = storage::record_event(
                self.pool(),
                slot.credential_id,
                Some(&previous_state),
                decision.state.as_str(),
                decision.reason_string(),
                Some(&json!({"previousReason": previous_reason})),
            )
            .await;
        }

        // 生命周期动作（受期望态约束）：不参与调度的槽位回收容器与网络，恢复条件满足时自动复建。
        let should_run = matches!(desired_state, SlotDesiredState::On)
            && matches!(egress, EgressObservation::Bound)
            && !matches!(credential, CredentialObservation::Disabled)
            && self.credential_vm_enabled(slot.credential_id);
        let mut next_container: Option<ContainerObservation> = None;
        if should_run {
            match &container {
                ContainerObservation::Absent | ContainerObservation::Creating => {
                    // 容器丢失但槽位记录存在：按现有画像重建（保状态卷）。
                    if let Some(credential_data) = self.credential_by_id(slot.credential_id) {
                        let _ = self.docker.remove_container(&slot.name, true).await;
                        let slot_profile =
                            self.derive_profile(config, &credential_data, slot.credential_id);
                        if !credential_data.is_api_key_credential()
                            && let Err(error) = self.push_auth(slot.credential_id).await
                        {
                            tracing::debug!(credential_id = slot.credential_id, error = %error, "复建前刷新槽位认证材料失败");
                        }
                        let proxy_row = self
                            .egress_proxy_row(&credential_data)
                            .await
                            .unwrap_or(None);
                        let spec = self.build_container_spec(
                            config,
                            slot.credential_id,
                            &slot_profile,
                            &expected_image,
                            proxy_row.as_ref(),
                        );
                        let network = Self::network_name(config, slot.credential_id);
                        match self
                            .docker
                            .ensure_network(&network, &config.network_pool)
                            .await
                        {
                            Ok(()) => match self
                                .docker
                                .create_container(&ContainerSpec {
                                    network: Some(network),
                                    ..spec
                                })
                                .await
                            {
                                Ok(container_id) => {
                                    let _ = storage::set_container_id(
                                        self.pool(),
                                        slot.credential_id,
                                        Some(&container_id),
                                    )
                                    .await;
                                    match self.docker.start_container(&slot.name).await {
                                        Ok(()) => {
                                            let _ = storage::record_event(
                                                self.pool(),
                                                slot.credential_id,
                                                None,
                                                "running",
                                                Some("container_started"),
                                                None,
                                            )
                                            .await;
                                            next_container = Some(ContainerObservation::Running {
                                                daemon_ok: false,
                                            });
                                        }
                                        Err(error) => {
                                            tracing::warn!(credential_id = slot.credential_id, error = %error, "启动槽位容器失败");
                                        }
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(credential_id = slot.credential_id, error = %error, "重建槽位容器失败");
                                }
                            },
                            Err(error) => {
                                tracing::warn!(credential_id = slot.credential_id, error = %error, "创建槽位网络失败");
                            }
                        }
                    }
                }
                ContainerObservation::ContainerExited => {
                    if let Err(error) = self.docker.start_container(&slot.name).await {
                        tracing::warn!(credential_id = slot.credential_id, error = %error, "重启已退出槽位容器失败");
                    }
                }
                ContainerObservation::ImageMismatch | ContainerObservation::StartFailed => {
                    let _ = self.docker.remove_container(&slot.name, true).await;
                    let _ = storage::set_container_id(self.pool(), slot.credential_id, None).await;
                    next_container = Some(ContainerObservation::Absent);
                }
                ContainerObservation::Running { daemon_ok: true } => {
                    // 健康时顺带刷新 OAuth 认证材料（token 可能已刷新）。
                    if let Some(credential_data) = self.credential_by_id(slot.credential_id)
                        && !credential_data.is_api_key_credential()
                        && let Err(error) = self.push_auth(slot.credential_id).await
                    {
                        tracing::debug!(credential_id = slot.credential_id, error = %error, "刷新槽位认证材料失败");
                    }
                }
                _ => {}
            }
        } else {
            let cleanup_reason = if !matches!(desired_state, SlotDesiredState::On) {
                "desired_off"
            } else if matches!(credential, CredentialObservation::Disabled) {
                "credential_disabled"
            } else if !self.credential_vm_enabled(slot.credential_id) {
                "vm_disabled"
            } else {
                "egress_unbound"
            };
            let container_present = !matches!(
                container,
                ContainerObservation::Absent | ContainerObservation::Creating
            );
            let had_runtime = slot.container_id.is_some() || container_present;
            let in_flight = self
                .states
                .read()
                .get(&slot.credential_id)
                .map(|state| state.in_flight)
                .unwrap_or(0);
            if in_flight > 0 {
                tracing::debug!(
                    credential_id = slot.credential_id,
                    in_flight,
                    reason = cleanup_reason,
                    "槽位仍有在途请求，延后回收运行资源"
                );
            } else {
                if let Err(error) = self
                    .cleanup_slot_runtime(config, slot, container_present)
                    .await
                {
                    tracing::warn!(credential_id = slot.credential_id, error = %error, "回收槽位运行资源失败");
                }
                if had_runtime {
                    let _ = storage::record_event(
                        self.pool(),
                        slot.credential_id,
                        None,
                        "stopped",
                        Some("runtime_cleaned"),
                        Some(&json!({ "reason": cleanup_reason })),
                    )
                    .await;
                }
                next_container = Some(ContainerObservation::Absent);
            }
        }
        if let Some(observation) = next_container {
            container = observation;
        }

        // 更新内存态。
        {
            let mut states = self.states.write();
            let health_failures =
                if matches!(container, ContainerObservation::Running { daemon_ok: true }) {
                    0
                } else {
                    states
                        .get(&slot.credential_id)
                        .map(|state| state.health_failures.saturating_add(1))
                        .unwrap_or(1)
                };
            let daemon_boot_id = states
                .get(&slot.credential_id)
                .and_then(|state| state.daemon_boot_id.clone());
            let in_flight = states
                .get(&slot.credential_id)
                .map(|state| state.in_flight)
                .unwrap_or(0);
            let entry = states
                .entry(slot.credential_id)
                .or_insert_with(|| SlotRuntimeState {
                    credential_id: slot.credential_id,
                    name: slot.name.clone(),
                    desired_state,
                    container: container.clone(),
                    daemon_boot_id: None,
                    health_failures: 0,
                    last_health_at: None,
                    health: None,
                    lifecycle_state: lifecycle_state.clone(),
                    decision: decision.clone(),
                    in_flight: 0,
                    key_state: KeyObservation::Ready,
                    egress_proxy_resource_id: slot.egress_proxy_resource_id,
                    updated_at: Utc::now(),
                });
            entry.desired_state = desired_state;
            entry.container = container;
            entry.daemon_boot_id = daemon_boot_id;
            entry.health_failures = health_failures;
            entry.last_health_at = Some(Utc::now());
            entry.health = health;
            entry.lifecycle_state = lifecycle_state;
            entry.decision = decision;
            entry.in_flight = in_flight;
            entry.key_state = key;
            entry.egress_proxy_resource_id = slot.egress_proxy_resource_id;
            entry.updated_at = Utc::now();
        }
        Ok(())
    }

    /// 选中一个可调度的槽位（新会话只允许 On；粘性会话允许 Restricted）。
    pub fn select_slot(&self, session_key: Option<&str>) -> SlotSelectionOutcome {
        let config = self.config();
        let states = self.states.read();
        if states.is_empty() {
            return SlotSelectionOutcome::NoSlots;
        }
        let ttl_secs = config.session_ttl_secs.max(60) as i64;
        let now = Utc::now();
        {
            let mut sessions = self.sessions.lock();
            sessions.retain(|_, binding| (now - binding.last_used_at).num_seconds() < ttl_secs);
            if let Some(key) = session_key
                && let Some(binding) = sessions.get_mut(key)
                && let Some(state) = states.get(&binding.credential_id)
                && state.decision.allows_sticky_session()
                && self.credential_vm_enabled(binding.credential_id)
            {
                binding.last_used_at = now;
                return SlotSelectionOutcome::Selected(binding.credential_id);
            }
        }
        let mut candidates: Vec<&SlotRuntimeState> = states
            .values()
            .filter(|state| {
                state.decision.allows_new_session()
                    && self.credential_vm_enabled(state.credential_id)
            })
            .collect();
        if candidates.is_empty() {
            let reason = states
                .values()
                .next()
                .and_then(|state| state.decision.reason_string().map(str::to_string))
                .unwrap_or_else(|| "no_schedulable_slot".to_string());
            return SlotSelectionOutcome::Unavailable { reason };
        }
        candidates.sort_by_key(|state| (state.in_flight, state.credential_id));
        SlotSelectionOutcome::Selected(candidates[0].credential_id)
    }

    pub fn cli_session_for(&self, credential_id: u64, session_key: Option<&str>) -> Option<String> {
        let key = session_key?;
        let sessions = self.sessions.lock();
        let binding = sessions.get(key)?;
        (binding.credential_id == credential_id)
            .then(|| binding.cli_session.clone())
            .flatten()
    }

    /// 打开一次槽位对话（经 UDS 总线 `/internal/v1/chat`）。
    pub async fn open_chat(
        &self,
        credential_id: u64,
        request: SlotChatRequest,
        session_key: Option<&str>,
    ) -> Result<SlotChatStream> {
        let config = self.config();
        if !config.enabled {
            bail!("slots.enabled=false");
        }
        self.ensure_schema().await?;
        let slot = storage::get_slot(self.pool(), credential_id)
            .await?
            .filter(|slot| slot.deleted_at.is_none())
            .ok_or_else(|| anyhow!("槽位不存在: {credential_id}"))?;
        // 请求前推送最新认证材料（OAuth token 可能刚刷新过）。
        self.push_auth(credential_id).await?;
        let client = self.bus_client(&config, credential_id)?;
        let deadline_ms = config.request_timeout_secs.max(30) * 1000;
        let request_id = uuid::Uuid::new_v4().to_string();
        {
            let mut states = self.states.write();
            if let Some(state) = states.get_mut(&credential_id) {
                state.in_flight = state.in_flight.saturating_add(1);
                state.updated_at = Utc::now();
            }
        }
        match client
            .chat(&request_id, session_key, &request, deadline_ms)
            .await
        {
            Ok(stream) => {
                if let Some(key) = session_key {
                    let mut sessions = self.sessions.lock();
                    let binding = sessions
                        .entry(key.to_string())
                        .or_insert(SlotSessionBinding {
                            credential_id,
                            cli_session: request.cli_session.clone(),
                            soft_failures: 0,
                            last_used_at: Utc::now(),
                        });
                    binding.credential_id = credential_id;
                    if request.cli_session.is_some() {
                        binding.cli_session = request.cli_session.clone();
                    }
                    binding.last_used_at = Utc::now();
                }
                Ok(stream)
            }
            Err(error) => {
                self.note_chat_outcome(
                    credential_id,
                    session_key,
                    None,
                    false,
                    Some("bus_connect_failed".to_string()),
                );
                Err(error).with_context(|| format!("槽位 {} 总线请求失败", slot.name))
            }
        }
    }

    /// 记录一次对话结果：更新会话粘性绑定与软失败计数。
    pub fn note_chat_outcome(
        &self,
        credential_id: u64,
        session_key: Option<&str>,
        cli_session: Option<String>,
        success: bool,
        _error_kind: Option<String>,
    ) {
        {
            let mut states = self.states.write();
            if let Some(state) = states.get_mut(&credential_id) {
                state.in_flight = state.in_flight.saturating_sub(1);
                state.updated_at = Utc::now();
            }
        }
        let Some(key) = session_key else { return };
        let mut sessions = self.sessions.lock();
        if success {
            let binding = sessions
                .entry(key.to_string())
                .or_insert(SlotSessionBinding {
                    credential_id,
                    cli_session: None,
                    soft_failures: 0,
                    last_used_at: Utc::now(),
                });
            binding.credential_id = credential_id;
            if let Some(session) = cli_session {
                binding.cli_session = Some(session);
            }
            binding.soft_failures = 0;
            binding.last_used_at = Utc::now();
        } else if let Some(binding) = sessions.get_mut(key) {
            binding.soft_failures = binding.soft_failures.saturating_add(1);
            binding.last_used_at = Utc::now();
            if binding.soft_failures >= 2 {
                sessions.remove(key);
            }
        }
        // 清理过期绑定，防止无限增长。
        let ttl_secs = self.config().session_ttl_secs.max(60) as i64;
        let now = Utc::now();
        sessions.retain(|_, binding| (now - binding.last_used_at).num_seconds() < ttl_secs);
    }

    /// 列出槽位视图（含内存运行态）。
    pub async fn list_slot_views(&self) -> Result<Vec<SlotView>> {
        self.ensure_schema().await?;
        let slots = storage::list_slots(self.pool()).await?;
        let states = self.states.read();
        Ok(slots
            .into_iter()
            .map(|slot| {
                let state = states.get(&slot.credential_id);
                SlotView {
                    credential_id: slot.credential_id,
                    name: slot.name,
                    desired_state: slot.desired_state,
                    lifecycle_state: slot.lifecycle_state,
                    schedule_state: slot.schedule_state,
                    schedule_reason: slot.schedule_reason,
                    container_state: state
                        .map(|state| format!("{:?}", state.container))
                        .unwrap_or_else(|| "unknown".to_string()),
                    daemon_boot_id: state.and_then(|state| state.daemon_boot_id.clone()),
                    in_flight: state.map(|state| state.in_flight).unwrap_or(0),
                    egress_proxy_resource_id: slot.egress_proxy_resource_id,
                    key_state: state
                        .map(|state| format!("{:?}", state.key_state))
                        .unwrap_or_else(|| "Unknown".to_string()),
                    last_health_at: slot.last_health_at,
                    image_tag: slot.image_tag,
                    cli_version: slot.cli_version,
                }
            })
            .collect())
    }

    pub async fn summary(&self) -> Result<SlotSummary> {
        let views = self.list_slot_views().await?;
        let mut by_schedule_state = HashMap::new();
        let mut by_reason = HashMap::new();
        let mut in_flight = 0u32;
        for view in &views {
            *by_schedule_state
                .entry(view.schedule_state.clone())
                .or_insert(0usize) += 1;
            if let Some(reason) = &view.schedule_reason {
                *by_reason.entry(reason.clone()).or_insert(0usize) += 1;
            }
            in_flight = in_flight.saturating_add(view.in_flight);
        }
        Ok(SlotSummary {
            total: views.len(),
            by_schedule_state,
            by_reason,
            in_flight,
        })
    }

    pub async fn slot_record(&self, credential_id: u64) -> Result<Option<SlotRecord>> {
        self.ensure_schema().await?;
        storage::get_slot(self.pool(), credential_id).await
    }

    pub async fn slot_events(
        &self,
        credential_id: u64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<SlotEventRecord>> {
        self.ensure_schema().await?;
        storage::list_events(self.pool(), credential_id, limit, offset).await
    }

    pub async fn slot_key_bindings(
        &self,
        credential_id: u64,
    ) -> Result<Vec<storage::SlotKeyBinding>> {
        self.ensure_schema().await?;
        storage::list_key_bindings(self.pool(), credential_id).await
    }

    pub async fn slot_logs(&self, credential_id: u64, tail: usize) -> Result<String> {
        let name = format!("kiro-slot-{credential_id}");
        self.docker.container_logs(&name, tail.clamp(1, 2000)).await
    }

    /// 管理动作：设置期望态（on/off）。
    pub async fn set_desired_state(&self, credential_id: u64, desired: &str) -> Result<SlotRecord> {
        let _guard = self.reconcile_lock.lock().await;
        self.set_desired_state_locked(credential_id, desired).await
    }

    async fn set_desired_state_locked(
        &self,
        credential_id: u64,
        desired: &str,
    ) -> Result<SlotRecord> {
        self.ensure_schema().await?;
        let parsed =
            SlotDesiredState::parse(desired).ok_or_else(|| anyhow!("无效的期望态: {desired}"))?;
        if parsed == SlotDesiredState::Destroyed {
            self.destroy_slot_locked(credential_id).await?;
            return storage::get_slot(self.pool(), credential_id)
                .await?
                .ok_or_else(|| anyhow!("槽位不存在: {credential_id}"));
        }
        if parsed == SlotDesiredState::On && !self.credential_vm_enabled(credential_id) {
            bail!("账号 #{credential_id} 未开启 VM（vmEnabled=false）");
        }
        let changed =
            storage::set_desired_state(self.pool(), credential_id, parsed.as_str()).await?;
        if changed {
            let _ = storage::record_event(
                self.pool(),
                credential_id,
                None,
                parsed.as_str(),
                Some("desired_state_changed"),
                None,
            )
            .await;
        }
        if parsed == SlotDesiredState::On {
            self.reconcile_once_locked().await?;
        } else if let Some(slot) = storage::get_slot(self.pool(), credential_id).await?
            && slot.deleted_at.is_none()
        {
            let config = self.config();
            self.reconcile_slot(&config, &slot).await?;
        }
        self.sessions
            .lock()
            .retain(|_, binding| binding.credential_id != credential_id);
        storage::get_slot(self.pool(), credential_id)
            .await?
            .ok_or_else(|| anyhow!("槽位不存在: {credential_id}"))
    }

    /// 为单个凭据开启 VM：无槽位则创建，已有槽位则置 on 并 reconcile。
    pub async fn enable_vm_for_credential(&self, credential_id: u64) -> Result<SlotRecord> {
        let _guard = self.reconcile_lock.lock().await;
        self.ensure_schema().await?;
        let Some(credential) = self.credential_by_id(credential_id) else {
            bail!("凭据不存在: {credential_id}");
        };
        if !credential.is_vm_enabled() {
            bail!("账号 #{credential_id} 未开启 VM（vmEnabled=false）");
        }
        match storage::get_slot(self.pool(), credential_id).await? {
            Some(existing) if existing.deleted_at.is_none() => {
                self.set_desired_state_locked(credential_id, "on").await
            }
            _ => self.provision_slot_locked(credential_id).await,
        }
    }

    /// 为单个凭据关闭 VM：停止并回收容器/网络，保留槽位记录与状态卷（重新开启可恢复）。
    pub async fn disable_vm_for_credential(&self, credential_id: u64) -> Result<()> {
        let _guard = self.reconcile_lock.lock().await;
        self.ensure_schema().await?;
        let has_slot = storage::get_slot(self.pool(), credential_id)
            .await?
            .is_some_and(|slot| slot.deleted_at.is_none());
        if has_slot {
            self.set_desired_state_locked(credential_id, "off").await?;
        } else {
            let config = self.config();
            let name = format!("kiro-slot-{credential_id}");
            let _ = self.docker.stop_container(&name, 10).await;
            let _ = self.docker.remove_container(&name, true).await;
            let _ = self
                .docker
                .remove_network(&Self::network_name(&config, credential_id))
                .await;
            storage::set_container_id(self.pool(), credential_id, None).await?;
        }
        self.sessions
            .lock()
            .retain(|_, binding| binding.credential_id != credential_id);
        Ok(())
    }

    /// 管理动作：重建容器（保状态卷）。
    pub async fn recreate_slot(&self, credential_id: u64) -> Result<SlotRecord> {
        let _guard = self.reconcile_lock.lock().await;
        self.ensure_schema().await?;
        let config = self.config();
        let name = format!("kiro-slot-{credential_id}");
        let _ = self.docker.stop_container(&name, 10).await;
        let _ = self.docker.remove_container(&name, true).await;
        let _ = self
            .docker
            .remove_network(&Self::network_name(&config, credential_id))
            .await;
        storage::set_container_id(self.pool(), credential_id, None).await?;
        let _ = storage::record_event(
            self.pool(),
            credential_id,
            None,
            "recreate",
            Some("recreate_requested"),
            None,
        )
        .await;
        self.reconcile_once_locked().await?;
        storage::get_slot(self.pool(), credential_id)
            .await?
            .ok_or_else(|| anyhow!("槽位不存在: {credential_id}"))
    }

    /// 管理动作：销毁槽位（删容器/网络/状态卷 + 标记 destroyed；凭据本身保留）。
    pub async fn destroy_slot(&self, credential_id: u64) -> Result<()> {
        let _guard = self.reconcile_lock.lock().await;
        self.destroy_slot_locked(credential_id).await
    }

    async fn destroy_slot_locked(&self, credential_id: u64) -> Result<()> {
        self.ensure_schema().await?;
        let config = self.config();
        let name = format!("kiro-slot-{credential_id}");
        let _ = self.docker.stop_container(&name, 10).await;
        if let Err(error) = self.docker.remove_container(&name, true).await {
            tracing::warn!(credential_id, container = %name, error = %error, "销毁槽位容器失败");
        }
        if let Err(error) = self
            .docker
            .remove_network(&Self::network_name(&config, credential_id))
            .await
        {
            tracing::warn!(credential_id, error = %error, "销毁槽位网络失败");
        }
        self.remove_slot_files(&config, credential_id);
        let had_active_slot = storage::get_slot(self.pool(), credential_id)
            .await?
            .is_some_and(|slot| slot.deleted_at.is_none());
        if had_active_slot {
            storage::mark_destroyed(self.pool(), credential_id).await?;
            storage::record_event(
                self.pool(),
                credential_id,
                None,
                "destroyed",
                Some("destroyed"),
                None,
            )
            .await?;
        }
        self.sessions
            .lock()
            .retain(|_, binding| binding.credential_id != credential_id);
        self.states.write().remove(&credential_id);
        let remaining = storage::list_slots(self.pool()).await?;
        self.has_slots
            .store(!remaining.is_empty(), Ordering::Relaxed);
        Ok(())
    }

    /// 管理动作：立即健康检查。
    pub async fn health_check_slot(&self, credential_id: u64) -> Result<SlotHealth> {
        let config = self.config();
        let client = self.bus_client(&config, credential_id)?;
        let health = tokio::time::timeout(Duration::from_secs(5), client.health())
            .await
            .map_err(|_| anyhow!("槽位健康检查超时"))??;
        if let Some(state) = self.states.write().get_mut(&credential_id) {
            state.last_health_at = Some(Utc::now());
            state.health = Some(serde_json::to_value(&health).unwrap_or(serde_json::Value::Null));
            if state.daemon_boot_id.as_deref() != Some(health.daemon_boot_id.as_str()) {
                state.daemon_boot_id = Some(health.daemon_boot_id.clone());
                // daemon 重启：旧 cli_session 作废，清空该槽位粘性会话映射。
                self.sessions
                    .lock()
                    .retain(|_, binding| binding.credential_id != credential_id);
            }
        }
        Ok(health)
    }

    /// 为凭据铸造并绑定一个槽位 ksk_ key。
    pub async fn mint_slot_key(
        &self,
        credential_id: u64,
        label: Option<&str>,
    ) -> Result<StoredKiroApiKey> {
        self.ensure_schema().await?;
        let config = self.config();
        let label = label
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| keys::slot_key_label(&config.key_label, credential_id));
        let key =
            keys::mint_key_for_credential(&self.kiro_provider, self.pool(), credential_id, &label)
                .await?;
        storage::bind_key(
            self.pool(),
            credential_id,
            credential_id,
            &key.key_id,
            "active",
        )
        .await?;
        if let Err(error) = self.push_auth(credential_id).await {
            tracing::warn!(credential_id, error = %error, "铸造 ksk_ key 后刷新 auth.json 失败");
        }
        Ok(key)
    }

    /// 轮换槽位 ksk_ key（新 key 生效后撤销旧 key）。
    pub async fn rotate_slot_key(&self, credential_id: u64) -> Result<KeyRotationOutcome> {
        self.ensure_schema().await?;
        let config = self.config();
        let label = keys::slot_key_label(&config.key_label, credential_id);
        let outcome = keys::rotate_slot_key(
            self.pool(),
            credential_id,
            credential_id,
            &self.kiro_provider,
            &label,
        )
        .await?;
        if let Err(error) = self.push_auth(credential_id).await {
            tracing::warn!(credential_id, error = %error, "轮换 key 后刷新 auth.json 失败");
        }
        Ok(outcome)
    }

    /// 为所有尚无槽位的凭据批量开槽（管理端显式触发或 auto_provision_existing）。
    pub async fn provision_missing(&self) -> Result<Vec<u64>> {
        let _guard = self.reconcile_lock.lock().await;
        self.provision_missing_locked().await
    }

    async fn provision_missing_locked(&self) -> Result<Vec<u64>> {
        self.ensure_schema().await?;
        let config = self.config();
        if !config.enabled {
            bail!("slots.enabled=false，槽位功能未启用");
        }
        let existing: Vec<u64> = storage::list_slots(self.pool())
            .await?
            .into_iter()
            .map(|slot| slot.credential_id)
            .collect();
        let credentials = self.token_manager.export_credentials();
        let mut created = Vec::new();
        for credential in credentials {
            let Some(id) = credential.id else { continue };
            if existing.contains(&id) {
                continue;
            }
            if !credential.is_vm_enabled() {
                continue;
            }
            if self.credential_observation(id) == CredentialObservation::Disabled {
                continue;
            }
            match self.provision_slot_locked(id).await {
                Ok(_) => created.push(id),
                Err(error) => {
                    tracing::warn!(credential_id = id, error = %error, "批量开槽单条失败");
                }
            }
            if config.max_slots > 0 {
                let count = storage::list_slots(self.pool()).await?.len();
                if count >= config.max_slots {
                    break;
                }
            }
        }
        Ok(created)
    }

    /// 凭据导入后的自动管道（由 AdminService 在导入成功后调用）：
    /// 1) OAuth/JSON 账号自动铸造 ksk_ key（slots.autoMintApiKey）；
    /// 2) 自动开槽（slots.autoProvisionOnImport）。
    ///
    /// 返回需要附带到导入响应里的警告（不阻断导入）。
    pub async fn after_credential_import(&self, credential_id: u64) -> Vec<String> {
        let _guard = self.reconcile_lock.lock().await;
        self.after_credential_import_locked(credential_id).await
    }

    async fn after_credential_import_locked(&self, credential_id: u64) -> Vec<String> {
        let config = self.config();
        if !config.enabled {
            return Vec::new();
        }
        let mut warnings = Vec::new();
        let Some(credential) = self.credential_by_id(credential_id) else {
            return warnings;
        };
        if !credential.is_vm_enabled() {
            return warnings;
        }
        if !credential.is_api_key_credential() && config.auto_mint_api_key {
            match keys::latest_key_for_credential(self.pool(), credential_id).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    let label = keys::slot_key_label(&config.key_label, credential_id);
                    match self.mint_slot_key(credential_id, Some(&label)).await {
                        Ok(_) => tracing::info!(credential_id, "导入后已自动铸造 ksk_ key"),
                        Err(error) => {
                            let message =
                                format!("自动创建 ksk_ key 失败（可稍后在槽位管理重试）: {error}");
                            tracing::warn!(credential_id, error = %error, "导入后自动铸造 ksk_ key 失败");
                            warnings.push(message);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(credential_id, error = %error, "查询已存 ksk_ key 失败");
                }
            }
        }
        if config.auto_provision_on_import
            && let Err(error) = self.provision_slot_locked(credential_id).await
        {
            let message = format!("自动开通槽位失败: {error}");
            tracing::warn!(credential_id, error = %error, "导入后自动开通槽位失败");
            warnings.push(message);
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_selection_outcome_shapes() {
        assert_eq!(SlotSelectionOutcome::NoSlots, SlotSelectionOutcome::NoSlots);
        assert_eq!(
            SlotSelectionOutcome::Selected(3),
            SlotSelectionOutcome::Selected(3)
        );
        assert_ne!(
            SlotSelectionOutcome::Unavailable {
                reason: "a".to_string()
            },
            SlotSelectionOutcome::Unavailable {
                reason: "b".to_string()
            }
        );
    }

    #[test]
    fn slot_resource_names_map_to_credential_ids() {
        assert_eq!(
            SlotPool::slot_id_from_name("kiro-slot-12", "kiro-slot"),
            Some(12)
        );
        assert_eq!(
            SlotPool::slot_id_from_name("kiro-slot-net-12", "kiro-slot-net"),
            Some(12)
        );
        assert_eq!(
            SlotPool::slot_id_from_name("kiro-slot-net-12", "kiro-slot-net-"),
            Some(12)
        );
        assert_eq!(
            SlotPool::slot_id_from_name("kiro-slot-abc", "kiro-slot"),
            None
        );
        assert_eq!(
            SlotPool::slot_id_from_name("other-slot-12", "kiro-slot"),
            None
        );
        assert_eq!(SlotPool::slot_id_from_name("kiro-slot-", "kiro-slot"), None);
    }

    #[test]
    fn egress_proxy_url_embeds_credentials_when_present() {
        let row = ProxyResourceRow {
            id: 1,
            name: "p".to_string(),
            proxy_url: "socks5h://proxy.example.com:1080".to_string(),
            proxy_username: Some("user".to_string()),
            proxy_password: Some("pass".to_string()),
            enabled: true,
            notes: None,
            created_at: String::new(),
            updated_at: String::new(),
            credential_count: 0,
            last_test_at: None,
            last_test_success: None,
            last_test_status: None,
            last_test_duration_ms: None,
            last_test_message: None,
            last_test_url: None,
        };
        let url = SlotPool::egress_proxy_url(&row);
        assert!(url.contains("user"));
        assert!(url.contains("pass"));
        assert!(url.starts_with("socks5h://"));
        let plain = ProxyResourceRow {
            proxy_username: None,
            proxy_password: None,
            ..row
        };
        assert_eq!(
            SlotPool::egress_proxy_url(&plain),
            "socks5h://proxy.example.com:1080"
        );
    }
}
