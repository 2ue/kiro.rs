use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use crate::kiro::model::credentials::{KiroCredentials, NO_CLAUDE_MODELS};
use crate::storage::postgres::ProxyResourceRow;
use crate::storage::redis_cache::SchedulerHealthState;

use super::types::InFlightKind;

#[derive(Debug, Clone)]
pub(super) struct ProxyResourceRuntime {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) proxy_url: String,
    pub(super) proxy_username: Option<String>,
    pub(super) proxy_password: Option<String>,
    pub(super) enabled: bool,
}

#[derive(Debug, Clone)]
pub(super) enum ProxyResourceAvailability {
    Available(ProxyResourceRuntime),
    Missing(u64),
    Disabled(ProxyResourceRuntime),
}

impl From<ProxyResourceRow> for ProxyResourceRuntime {
    fn from(row: ProxyResourceRow) -> Self {
        Self {
            id: row.id,
            name: row.name,
            proxy_url: row.proxy_url,
            proxy_username: row.proxy_username,
            proxy_password: row.proxy_password,
            enabled: row.enabled,
        }
    }
}

/// 单个凭据条目的状态
pub(super) struct CredentialEntry {
    /// 凭据唯一 ID
    pub(super) id: u64,
    /// 凭据信息
    pub(super) credentials: KiroCredentials,
    /// API 调用连续失败次数
    pub(super) failure_count: u32,
    /// Token 刷新连续失败次数
    pub(super) refresh_failure_count: u32,
    /// Last authoritative PgSQL runtime-state revision applied by this process.
    pub(super) runtime_revision: u64,
    /// Reset generation used to fence runtime mutations created before an Admin reset/update.
    pub(super) runtime_generation: u64,
    /// A PgSQL mutation is waiting to be replayed in operation/generation order.
    pub(super) runtime_persistence_degraded: bool,
    /// Pending persistence includes an explicit state transition that is unsafe to dispatch
    /// before PgSQL confirms it (for example Disable or an Admin runtime patch).
    pub(super) runtime_persistence_quarantined: bool,
    /// An Admin deletion/move is reserving the latest credential; no new local leases.
    pub(super) removal_in_progress: bool,
    /// 是否已禁用
    pub(super) disabled: bool,
    /// 禁用原因（用于区分手动禁用 vs 自动禁用，便于自愈）
    pub(super) disabled_reason: Option<DisabledReason>,
    /// Derived, freshness-bounded account quota guard. This never replaces an explicit
    /// persisted disable and is recomputed on startup/reload from credential_account_info.
    pub(super) account_quota_block_until: Option<chrono::DateTime<chrono::Utc>>,
    /// API 调用成功次数
    pub(super) success_count: u64,
    /// 调度器实际选中该凭据的总次数。
    pub(super) total_selection_count: u64,
    /// 最后一次 API 调用时间（RFC3339 格式）
    pub(super) last_used_at: Option<String>,
    /// 临时冷却到期时间（上游 Retry-After/瞬态错误触发），不持久化。
    pub(super) cooldown_until: Option<Instant>,
    /// Mirror the OAuth failure wave separately from the Redis scheduler cooldown.
    /// A replacement credential or a successful refresh invalidates it immediately.
    pub(super) refresh_block: Option<(u64, Instant)>,
    /// 临时冷却原因，便于诊断。
    pub(super) cooldown_reason: Option<String>,
    /// 按真实上游模型维度同步的 Redis 冷却镜像。
    pub(super) model_cooldowns: HashMap<String, CredentialModelCooldown>,
    /// 下一次本地限流允许发送请求的时间，不持久化。
    pub(super) rate_limit_available_at: Option<Instant>,
    /// 当前正在使用该凭据的请求数，不持久化。
    pub(super) in_flight_requests: u32,
    /// 当前正在使用该凭据的请求 lease，不持久化。
    pub(super) in_flight_leases: Vec<InFlightLease>,
    /// 预热剩余请求数。仅影响 balanced 选择，不伪造 success_count。
    pub(super) warmup_remaining: u32,
    /// 近期上游健康状态；Redis 部署下在调度前同步。
    pub(super) health: SchedulerHealthState,
    /// 按真实上游模型维度同步的 Redis 健康状态镜像。
    pub(super) model_health: HashMap<String, SchedulerHealthState>,
    /// 本进程内的近期调度选中事件；无 Redis 时用于计算短窗口调度压力。
    pub(super) selection_events: VecDeque<Instant>,
    /// 最近一次自愈的时间，用于自愈最小间隔。
    pub(super) last_auto_heal_at: Option<Instant>,
    /// 自愈后还没成功过就又被禁用的连续轮数；成功一次或管理员启用/重置后清零。
    pub(super) auto_heal_consecutive_rounds: u32,
    /// 连续几次上游故障（5xx、错误事件、读取失败等）之间没有一次成功。偶发故障不冷却账号，
    /// 同一个账号连续出故障说明问题多半在它身上，达到阈值后按原规则冷却。成功一次清零。
    pub(super) upstream_fault_streak: u32,
    /// Pool-wide sequence number of this credential's last upstream fault.
    pub(super) upstream_fault_seq: u64,
    /// Redis answered "full" for this credential at this moment although the local view had
    /// room (releases of finished requests not yet applied in Redis, or another instance's
    /// leases not yet synced). Until it expires or a slot of this credential is released, local
    /// selection treats the credential as full instead of trying it again on every request; see
    /// [`REDIS_FULL_HINT_TTL`](super::capacity::REDIS_FULL_HINT_TTL).
    pub(super) redis_full_until: Option<Instant>,
    /// Set by `note_upstream_fault`: the last upstream fault was not shared by most active
    /// accounts.
    pub(super) last_upstream_fault_concentrated: bool,
    /// 按模型累积的劣化分（空轮次、流截断等「不冷却但指向账号」的失败）。
    ///
    /// 只存在本进程：不写 Redis、不写 PgSQL，因此不增加调度热路径的存储往返。
    /// 达到阈值后该账号在调度中暂时摘除，实际调度仍按档位与优先级进行，
    /// 流量自然溢出到其他账号。详见 [`degrade`](super::degrade)。
    pub(super) degrade_scores: HashMap<String, super::degrade::DegradeScore>,
}

impl CredentialEntry {
    pub(super) fn account_quota_blocked(&self) -> bool {
        self.account_quota_block_until
            .is_some_and(|until| until > chrono::Utc::now())
    }
}

#[derive(Debug, Clone)]
pub(super) struct CredentialModelCooldown {
    pub(super) model: String,
    pub(super) until: Instant,
    pub(super) reason: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct InFlightLease {
    pub(super) id: u64,
    pub(super) acquired_at: Instant,
    pub(super) last_seen_at: Instant,
    pub(super) kind: InFlightKind,
    pub(super) weight_units: u32,
    /// `true` when this process owns the guard that created the lease. Redis
    /// snapshots also contain leases owned by other instances; those mirrors
    /// must disappear locally as soon as Redis no longer reports them.
    pub(super) locally_owned: bool,
}

/// 会话到凭据的粘性绑定。
pub(super) struct SessionBinding {
    pub(super) credential_id: u64,
    pub(super) last_used_at: DateTime<Utc>,
    pub(super) soft_failure_count: u32,
}

/// 禁用原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisabledReason {
    /// Admin API 手动禁用
    Manual,
    /// 连续失败达到阈值后自动禁用
    TooManyFailures,
    /// Token 刷新连续失败达到阈值后自动禁用
    TooManyRefreshFailures,
    /// 额度已用尽（如 MONTHLY_REQUEST_COUNT / OVERAGE_REQUEST_LIMIT_EXCEEDED）
    QuotaExceeded,
    /// Refresh Token 永久失效（服务端返回 invalid_grant）
    InvalidRefreshToken,
    /// 凭据配置无效（如 authMethod=api_key 但缺少 kiroApiKey）
    InvalidConfig,
    /// 上游明确返回临时风控/暂停
    TemporarilySuspended,
    /// 上游明确返回账号已暂停/封禁
    AccountSuspended,
    /// 上游明确返回账号锁定
    AccountLocked,
    /// 完整成功目录确认账号已无 Claude 模型。
    NoClaudeModels,
    /// Operator policy: a selected-model conversation refusal quarantines this account.
    SelectedModelRefusal,
    /// Operator quarantine after an explicit upstream model permission restriction.
    ModelAccessRestricted,
}

impl DisabledReason {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            DisabledReason::Manual => "Manual",
            DisabledReason::TooManyFailures => "TooManyFailures",
            DisabledReason::TooManyRefreshFailures => "TooManyRefreshFailures",
            DisabledReason::QuotaExceeded => "QuotaExceeded",
            DisabledReason::InvalidRefreshToken => "InvalidRefreshToken",
            DisabledReason::InvalidConfig => "InvalidConfig",
            DisabledReason::TemporarilySuspended => "TemporarilySuspended",
            DisabledReason::AccountSuspended => "AccountSuspended",
            DisabledReason::AccountLocked => "AccountLocked",
            DisabledReason::NoClaudeModels => NO_CLAUDE_MODELS,
            DisabledReason::SelectedModelRefusal => "SelectedModelRefusal",
            DisabledReason::ModelAccessRestricted => "ModelAccessRestricted",
        }
    }

    pub(super) fn from_str(value: &str) -> Option<Self> {
        match value {
            "Manual" => Some(DisabledReason::Manual),
            "TooManyFailures" => Some(DisabledReason::TooManyFailures),
            "TooManyRefreshFailures" => Some(DisabledReason::TooManyRefreshFailures),
            "QuotaExceeded" => Some(DisabledReason::QuotaExceeded),
            "InvalidRefreshToken" => Some(DisabledReason::InvalidRefreshToken),
            "InvalidConfig" => Some(DisabledReason::InvalidConfig),
            "TemporarilySuspended" => Some(DisabledReason::TemporarilySuspended),
            "AccountSuspended" => Some(DisabledReason::AccountSuspended),
            "AccountLocked" => Some(DisabledReason::AccountLocked),
            NO_CLAUDE_MODELS => Some(DisabledReason::NoClaudeModels),
            "SelectedModelRefusal" => Some(DisabledReason::SelectedModelRefusal),
            "ModelAccessRestricted" => Some(DisabledReason::ModelAccessRestricted),
            _ => None,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            DisabledReason::Manual => "手动禁用",
            DisabledReason::TooManyFailures => "连续 API 调用失败",
            DisabledReason::TooManyRefreshFailures => "连续 Token 刷新失败",
            DisabledReason::QuotaExceeded => "额度耗尽",
            DisabledReason::InvalidRefreshToken => "refreshToken 失效",
            DisabledReason::InvalidConfig => "凭据配置无效",
            DisabledReason::TemporarilySuspended => "临时风控/暂停",
            DisabledReason::AccountSuspended => "账号暂停/封禁",
            DisabledReason::AccountLocked => "账号锁定",
            DisabledReason::NoClaudeModels => "无可用 Claude 模型",
            DisabledReason::SelectedModelRefusal => "selected-model拒答，按策略禁用",
            DisabledReason::ModelAccessRestricted => "上游模型访问受限，按策略禁用",
        }
    }
}

/// 上游账号状态，以及由明确拒答信号触发的运营隔离策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialRiskControlReason {
    TemporarilySuspended,
    AccountSuspended,
    AccountLocked,
    SelectedModelRefusal,
    ModelAccessRestricted,
}

impl CredentialRiskControlReason {
    pub(super) fn disabled_reason(self) -> DisabledReason {
        match self {
            CredentialRiskControlReason::TemporarilySuspended => {
                DisabledReason::TemporarilySuspended
            }
            CredentialRiskControlReason::AccountSuspended => DisabledReason::AccountSuspended,
            CredentialRiskControlReason::AccountLocked => DisabledReason::AccountLocked,
            CredentialRiskControlReason::SelectedModelRefusal => {
                DisabledReason::SelectedModelRefusal
            }
            CredentialRiskControlReason::ModelAccessRestricted => {
                DisabledReason::ModelAccessRestricted
            }
        }
    }

    pub(super) fn event_reason(self) -> &'static str {
        self.disabled_reason().as_str()
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            CredentialRiskControlReason::TemporarilySuspended => "临时风控/暂停",
            CredentialRiskControlReason::AccountSuspended => "账号暂停/封禁",
            CredentialRiskControlReason::AccountLocked => "账号锁定",
            CredentialRiskControlReason::SelectedModelRefusal => {
                "selected-model拒答（运营策略禁用）"
            }
            CredentialRiskControlReason::ModelAccessRestricted => "模型访问受限（运营策略禁用）",
        }
    }
}
