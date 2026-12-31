//! P2-3 槽位调度状态机（纯函数重派生）。
//!
//! 四态主轴 + 固定优先级 `off > unschedulable > restricted > on`，与 vm2api 的
//! `schedule_state` 语义对齐并本地化到 kiro.rs 语境：
//! - 状态不是被事件直接改写的，而是每次由观测输入重派生（`derive_slot_state`），
//!   同输入必同输出，避免事件乱序造成状态漂移；
//! - unschedulable 原因是封闭枚举（`SlotUnschedulableReason`），admin 快照与日志
//!   只允许出现这些字符串；
//! - 槽位/容器故障不写凭据冷却（凭据冷却只表达上游对凭据的态度），这里只产出
//!   槽位态，由选择器过滤。

use serde::{Deserialize, Serialize};

/// 槽位调度四态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotScheduleStateKind {
    On,
    Restricted,
    Unschedulable,
    Off,
}

impl SlotScheduleStateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Restricted => "restricted",
            Self::Unschedulable => "unschedulable",
            Self::Off => "off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "on" => Some(Self::On),
            "restricted" => Some(Self::Restricted),
            "unschedulable" => Some(Self::Unschedulable),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// 新会话只允许完全可调度的槽位。
    pub fn allows_new_session(self) -> bool {
        matches!(self, Self::On)
    }

    /// 已有粘性会话允许 `restricted`（只接粘性流量）。
    pub fn allows_sticky_session(self) -> bool {
        matches!(self, Self::On | Self::Restricted)
    }
}

/// 确定性不可调度原因（封闭清单，新增必须同时更新本枚举与文档表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotUnschedulableReason {
    // 容器维
    ContainerAbsent,
    ContainerStarting,
    ContainerRestarting,
    ContainerExited,
    DaemonUnreachable,
    StartFailed,
    ImageMismatch,
    SlotMismatch,
    CliCrashLoop,
    // 凭据维（联动现有凭据状态，不自持冷却）
    CredentialCooldown,
    CredentialRateLimited,
    CredentialAuthDegraded,
    KeyMissing,
    KeyRotationFailed,
    KeyRevoked,
    QuotaBlocked,
    // 用量维
    UsageExhausted,
    // 出口维（fail-closed）
    EgressUnbound,
    EgressDesynced,
    EgressFailed,
}

impl SlotUnschedulableReason {
    pub const ALL: [Self; 20] = [
        Self::ContainerAbsent,
        Self::ContainerStarting,
        Self::ContainerRestarting,
        Self::ContainerExited,
        Self::DaemonUnreachable,
        Self::StartFailed,
        Self::ImageMismatch,
        Self::SlotMismatch,
        Self::CliCrashLoop,
        Self::CredentialCooldown,
        Self::CredentialRateLimited,
        Self::CredentialAuthDegraded,
        Self::KeyMissing,
        Self::KeyRotationFailed,
        Self::KeyRevoked,
        Self::QuotaBlocked,
        Self::UsageExhausted,
        Self::EgressUnbound,
        Self::EgressDesynced,
        Self::EgressFailed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContainerAbsent => "container_absent",
            Self::ContainerStarting => "container_starting",
            Self::ContainerRestarting => "container_restarting",
            Self::ContainerExited => "container_exited",
            Self::DaemonUnreachable => "daemon_unreachable",
            Self::StartFailed => "start_failed",
            Self::ImageMismatch => "image_mismatch",
            Self::SlotMismatch => "slot_mismatch",
            Self::CliCrashLoop => "cli_crash_loop",
            Self::CredentialCooldown => "credential_cooldown",
            Self::CredentialRateLimited => "credential_rate_limited",
            Self::CredentialAuthDegraded => "credential_auth_degraded",
            Self::KeyMissing => "key_missing",
            Self::KeyRotationFailed => "key_rotation_failed",
            Self::KeyRevoked => "key_revoked",
            Self::QuotaBlocked => "quota_blocked",
            Self::UsageExhausted => "usage_exhausted",
            Self::EgressUnbound => "egress_unbound",
            Self::EgressDesynced => "egress_desynced",
            Self::EgressFailed => "egress_failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.as_str() == value)
    }
}

/// `restricted` 态的原因（仅接粘性会话，不接新会话）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotRestrictedReason {
    UsageWarning,
    Maintenance,
    FleetBreaker,
    EgressCooldown,
    KeyRotation,
    StartupWarmup,
}

impl SlotRestrictedReason {
    pub const ALL: [Self; 6] = [
        Self::UsageWarning,
        Self::Maintenance,
        Self::FleetBreaker,
        Self::EgressCooldown,
        Self::KeyRotation,
        Self::StartupWarmup,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::UsageWarning => "usage_warning",
            Self::Maintenance => "maintenance",
            Self::FleetBreaker => "fleet_breaker",
            Self::EgressCooldown => "egress_cooldown",
            Self::KeyRotation => "key_rotation",
            Self::StartupWarmup => "startup_warmup",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.as_str() == value)
    }
}

/// 槽位期望态（管理语义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotDesiredState {
    On,
    Off,
    Destroyed,
}

impl SlotDesiredState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Destroyed => "destroyed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            "destroyed" => Some(Self::Destroyed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContainerObservation {
    Absent,
    Creating,
    Running { daemon_ok: bool },
    DaemonUnreachable,
    ContainerExited,
    RestartBackoff,
    StartFailed,
    ImageMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialObservation {
    Ok,
    Disabled,
    Cooldown,
    RateLimited,
    QuotaBlocked,
    RefreshFailing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageWindowObservation {
    Ok,
    Warning,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressObservation {
    Bound,
    Unbound,
    Desynced,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyObservation {
    Ready,
    Missing,
    RotationFailed,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FleetObservation {
    Closed,
    Open,
}

/// 判定输入（全部来自 supervisor/健康检查/凭据快照，不含计时器与随机数）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotObservations {
    #[serde(default = "default_desired_state")]
    pub desired_state: SlotDesiredState,
    pub container: ContainerObservation,
    #[serde(default = "default_credential_observation")]
    pub credential: CredentialObservation,
    #[serde(default = "default_usage_window")]
    pub usage_window: UsageWindowObservation,
    #[serde(default = "default_egress_observation")]
    pub egress: EgressObservation,
    #[serde(default = "default_key_observation")]
    pub key: KeyObservation,
    #[serde(default = "default_fleet_observation")]
    pub fleet_breaker: FleetObservation,
    #[serde(default)]
    pub maintenance: bool,
    #[serde(default)]
    pub cli_crash_loop: bool,
    #[serde(default)]
    pub slot_mismatch: bool,
    #[serde(default)]
    pub egress_cooldown: bool,
    #[serde(default)]
    pub key_rotation: bool,
    #[serde(default)]
    pub startup_warmup: bool,
}

fn default_desired_state() -> SlotDesiredState {
    SlotDesiredState::On
}
fn default_credential_observation() -> CredentialObservation {
    CredentialObservation::Ok
}
fn default_usage_window() -> UsageWindowObservation {
    UsageWindowObservation::Ok
}
fn default_egress_observation() -> EgressObservation {
    EgressObservation::Bound
}
fn default_key_observation() -> KeyObservation {
    KeyObservation::Ready
}
fn default_fleet_observation() -> FleetObservation {
    FleetObservation::Closed
}

impl SlotObservations {
    /// 只提供容器观测的便捷构造（其余维度取健康默认值）。
    #[cfg(test)]
    pub fn with_container(container: ContainerObservation) -> Self {
        Self {
            desired_state: SlotDesiredState::On,
            container,
            credential: CredentialObservation::Ok,
            usage_window: UsageWindowObservation::Ok,
            egress: EgressObservation::Bound,
            key: KeyObservation::Ready,
            fleet_breaker: FleetObservation::Closed,
            maintenance: false,
            cli_crash_loop: false,
            slot_mismatch: false,
            egress_cooldown: false,
            key_rotation: false,
            startup_warmup: false,
        }
    }
}

/// 一次状态派生结果（可直接写入 slots 表与 admin 快照）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotStateDecision {
    pub state: SlotScheduleStateKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unschedulable_reason: Option<SlotUnschedulableReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restricted_reason: Option<SlotRestrictedReason>,
}

impl SlotStateDecision {
    pub fn on() -> Self {
        Self {
            state: SlotScheduleStateKind::On,
            unschedulable_reason: None,
            restricted_reason: None,
        }
    }

    pub fn off() -> Self {
        Self {
            state: SlotScheduleStateKind::Off,
            unschedulable_reason: None,
            restricted_reason: None,
        }
    }

    pub fn unschedulable(reason: SlotUnschedulableReason) -> Self {
        Self {
            state: SlotScheduleStateKind::Unschedulable,
            unschedulable_reason: Some(reason),
            restricted_reason: None,
        }
    }

    pub fn restricted(reason: SlotRestrictedReason) -> Self {
        Self {
            state: SlotScheduleStateKind::Restricted,
            unschedulable_reason: None,
            restricted_reason: Some(reason),
        }
    }

    /// 写入 slots 表的 `schedule_reason` 字符串（unschedulable 原因优先）。
    pub fn reason_string(&self) -> Option<&'static str> {
        self.unschedulable_reason
            .map(SlotUnschedulableReason::as_str)
            .or_else(|| self.restricted_reason.map(SlotRestrictedReason::as_str))
    }

    pub fn allows_new_session(&self) -> bool {
        self.state.allows_new_session()
    }

    pub fn allows_sticky_session(&self) -> bool {
        self.state.allows_sticky_session()
    }
}

/// 确定性 unschedulable 候选优先级（自上而下取第一个命中）。
///
/// 顺序与设计稿 D3-2 一致：容器/基础设施故障优先于凭据维，凭据维优先于用量维，
/// 出口 fail-closed 项排在容器之后、凭据之前（避免出口未绑时误报凭据问题）。
const UNSCHEDULABLE_PRIORITY: [SlotUnschedulableReason; 20] = [
    SlotUnschedulableReason::StartFailed,
    SlotUnschedulableReason::ImageMismatch,
    SlotUnschedulableReason::ContainerExited,
    SlotUnschedulableReason::DaemonUnreachable,
    SlotUnschedulableReason::ContainerRestarting,
    SlotUnschedulableReason::ContainerAbsent,
    SlotUnschedulableReason::ContainerStarting,
    SlotUnschedulableReason::CredentialAuthDegraded,
    SlotUnschedulableReason::QuotaBlocked,
    SlotUnschedulableReason::UsageExhausted,
    SlotUnschedulableReason::CredentialRateLimited,
    SlotUnschedulableReason::CredentialCooldown,
    SlotUnschedulableReason::CliCrashLoop,
    SlotUnschedulableReason::SlotMismatch,
    SlotUnschedulableReason::EgressUnbound,
    SlotUnschedulableReason::EgressDesynced,
    SlotUnschedulableReason::EgressFailed,
    SlotUnschedulableReason::KeyMissing,
    SlotUnschedulableReason::KeyRotationFailed,
    SlotUnschedulableReason::KeyRevoked,
];

/// 确定性 restricted 候选优先级（自上而下取第一个命中）。
const RESTRICTED_PRIORITY: [SlotRestrictedReason; 6] = [
    SlotRestrictedReason::Maintenance,
    SlotRestrictedReason::FleetBreaker,
    SlotRestrictedReason::UsageWarning,
    SlotRestrictedReason::KeyRotation,
    SlotRestrictedReason::EgressCooldown,
    SlotRestrictedReason::StartupWarmup,
];

/// 纯函数状态派生：同输入必同输出。
pub fn derive_slot_state(observations: &SlotObservations) -> SlotStateDecision {
    // 1. off：管理关闭 / 槽位销毁 / 凭据禁用联动。
    if !matches!(observations.desired_state, SlotDesiredState::On)
        || matches!(observations.credential, CredentialObservation::Disabled)
    {
        return SlotStateDecision::off();
    }

    // 2. 收集各维产出的 unschedulable 候选，按固定优先级取第一个。
    let mut candidates: Vec<SlotUnschedulableReason> = Vec::new();
    match observations.container {
        ContainerObservation::Absent => {
            candidates.push(SlotUnschedulableReason::ContainerAbsent);
        }
        ContainerObservation::Creating => {
            candidates.push(SlotUnschedulableReason::ContainerStarting);
        }
        ContainerObservation::Running { daemon_ok: true } => {}
        ContainerObservation::Running { daemon_ok: false }
        | ContainerObservation::DaemonUnreachable => {
            candidates.push(SlotUnschedulableReason::DaemonUnreachable);
        }
        ContainerObservation::ContainerExited => {
            candidates.push(SlotUnschedulableReason::ContainerExited);
        }
        ContainerObservation::RestartBackoff => {
            candidates.push(SlotUnschedulableReason::ContainerRestarting);
        }
        ContainerObservation::StartFailed => {
            candidates.push(SlotUnschedulableReason::StartFailed);
        }
        ContainerObservation::ImageMismatch => {
            candidates.push(SlotUnschedulableReason::ImageMismatch);
        }
    }
    match observations.credential {
        CredentialObservation::Ok | CredentialObservation::Disabled => {}
        CredentialObservation::Cooldown => {
            candidates.push(SlotUnschedulableReason::CredentialCooldown);
        }
        CredentialObservation::RateLimited => {
            candidates.push(SlotUnschedulableReason::CredentialRateLimited);
        }
        CredentialObservation::QuotaBlocked => {
            candidates.push(SlotUnschedulableReason::QuotaBlocked);
        }
        CredentialObservation::RefreshFailing => {
            candidates.push(SlotUnschedulableReason::CredentialAuthDegraded);
        }
    }
    match observations.usage_window {
        UsageWindowObservation::Ok | UsageWindowObservation::Warning => {}
        UsageWindowObservation::Exhausted => {
            candidates.push(SlotUnschedulableReason::UsageExhausted);
        }
    }
    match observations.egress {
        EgressObservation::Bound => {}
        EgressObservation::Unbound => {
            candidates.push(SlotUnschedulableReason::EgressUnbound);
        }
        EgressObservation::Desynced => {
            candidates.push(SlotUnschedulableReason::EgressDesynced);
        }
        EgressObservation::Failed => {
            candidates.push(SlotUnschedulableReason::EgressFailed);
        }
    }
    match observations.key {
        KeyObservation::Ready => {}
        KeyObservation::Missing => {
            candidates.push(SlotUnschedulableReason::KeyMissing);
        }
        KeyObservation::RotationFailed => {
            candidates.push(SlotUnschedulableReason::KeyRotationFailed);
        }
        KeyObservation::Revoked => {
            candidates.push(SlotUnschedulableReason::KeyRevoked);
        }
    }
    if observations.cli_crash_loop {
        candidates.push(SlotUnschedulableReason::CliCrashLoop);
    }
    if observations.slot_mismatch {
        candidates.push(SlotUnschedulableReason::SlotMismatch);
    }
    if let Some(reason) = UNSCHEDULABLE_PRIORITY
        .into_iter()
        .find(|reason| candidates.contains(reason))
    {
        return SlotStateDecision::unschedulable(reason);
    }

    // 3. restricted：hold / 水位告警 / 灰度节奏。
    let mut restricted: Vec<SlotRestrictedReason> = Vec::new();
    if observations.maintenance {
        restricted.push(SlotRestrictedReason::Maintenance);
    }
    if matches!(observations.fleet_breaker, FleetObservation::Open) {
        restricted.push(SlotRestrictedReason::FleetBreaker);
    }
    if matches!(observations.usage_window, UsageWindowObservation::Warning) {
        restricted.push(SlotRestrictedReason::UsageWarning);
    }
    if observations.key_rotation {
        restricted.push(SlotRestrictedReason::KeyRotation);
    }
    if observations.egress_cooldown {
        restricted.push(SlotRestrictedReason::EgressCooldown);
    }
    if observations.startup_warmup {
        restricted.push(SlotRestrictedReason::StartupWarmup);
    }
    if let Some(reason) = RESTRICTED_PRIORITY
        .into_iter()
        .find(|reason| restricted.contains(reason))
    {
        return SlotStateDecision::restricted(reason);
    }

    SlotStateDecision::on()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> SlotObservations {
        SlotObservations::with_container(ContainerObservation::Running { daemon_ok: true })
    }

    #[test]
    fn running_and_healthy_is_on() {
        let decision = derive_slot_state(&base());
        assert_eq!(decision.state, SlotScheduleStateKind::On);
        assert!(decision.allows_new_session());
        assert!(decision.allows_sticky_session());
        assert_eq!(decision.reason_string(), None);
    }

    #[test]
    fn desired_off_and_disabled_credential_are_off() {
        let mut obs = base();
        obs.desired_state = SlotDesiredState::Off;
        assert_eq!(derive_slot_state(&obs).state, SlotScheduleStateKind::Off);

        let mut obs = base();
        obs.desired_state = SlotDesiredState::Destroyed;
        assert_eq!(derive_slot_state(&obs).state, SlotScheduleStateKind::Off);

        let mut obs = base();
        obs.credential = CredentialObservation::Disabled;
        let decision = derive_slot_state(&obs);
        assert_eq!(decision.state, SlotScheduleStateKind::Off);
        assert!(!decision.allows_new_session());
        assert!(!decision.allows_sticky_session());
    }

    #[test]
    fn container_observations_map_to_closed_reasons() {
        let cases = [
            (
                ContainerObservation::Absent,
                SlotUnschedulableReason::ContainerAbsent,
            ),
            (
                ContainerObservation::Creating,
                SlotUnschedulableReason::ContainerStarting,
            ),
            (
                ContainerObservation::Running { daemon_ok: false },
                SlotUnschedulableReason::DaemonUnreachable,
            ),
            (
                ContainerObservation::DaemonUnreachable,
                SlotUnschedulableReason::DaemonUnreachable,
            ),
            (
                ContainerObservation::ContainerExited,
                SlotUnschedulableReason::ContainerExited,
            ),
            (
                ContainerObservation::RestartBackoff,
                SlotUnschedulableReason::ContainerRestarting,
            ),
            (
                ContainerObservation::StartFailed,
                SlotUnschedulableReason::StartFailed,
            ),
            (
                ContainerObservation::ImageMismatch,
                SlotUnschedulableReason::ImageMismatch,
            ),
        ];
        for (container, expected) in cases {
            let decision = derive_slot_state(&SlotObservations::with_container(container));
            assert_eq!(
                decision.state,
                SlotScheduleStateKind::Unschedulable,
                "{expected:?}"
            );
            assert_eq!(decision.unschedulable_reason, Some(expected));
            assert!(!decision.allows_sticky_session());
        }
    }

    #[test]
    fn credential_usage_egress_key_dimensions_map_to_expected_reasons() {
        let mut obs = base();
        obs.credential = CredentialObservation::Cooldown;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::CredentialCooldown)
        );

        let mut obs = base();
        obs.credential = CredentialObservation::RateLimited;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::CredentialRateLimited)
        );

        let mut obs = base();
        obs.credential = CredentialObservation::QuotaBlocked;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::QuotaBlocked)
        );

        let mut obs = base();
        obs.credential = CredentialObservation::RefreshFailing;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::CredentialAuthDegraded)
        );

        let mut obs = base();
        obs.usage_window = UsageWindowObservation::Exhausted;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::UsageExhausted)
        );

        let mut obs = base();
        obs.egress = EgressObservation::Unbound;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::EgressUnbound)
        );

        let mut obs = base();
        obs.egress = EgressObservation::Desynced;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::EgressDesynced)
        );

        let mut obs = base();
        obs.key = KeyObservation::Missing;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::KeyMissing)
        );

        let mut obs = base();
        obs.key = KeyObservation::RotationFailed;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::KeyRotationFailed)
        );

        let mut obs = base();
        obs.key = KeyObservation::Revoked;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::KeyRevoked)
        );
    }

    #[test]
    fn unschedulable_priority_is_deterministic() {
        let mut obs = base();
        obs.container = ContainerObservation::StartFailed;
        obs.credential = CredentialObservation::Cooldown;
        obs.usage_window = UsageWindowObservation::Exhausted;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::StartFailed)
        );

        let mut obs = base();
        obs.container = ContainerObservation::Running { daemon_ok: false };
        obs.credential = CredentialObservation::Cooldown;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::DaemonUnreachable)
        );

        let mut obs = base();
        obs.container = ContainerObservation::Creating;
        obs.key = KeyObservation::Missing;
        obs.egress = EgressObservation::Unbound;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::ContainerStarting)
        );

        let mut obs = base();
        obs.credential = CredentialObservation::RefreshFailing;
        // CredentialAuthDegraded 优先于用量维。
        obs.usage_window = UsageWindowObservation::Exhausted;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::CredentialAuthDegraded)
        );
    }

    #[test]
    fn restricted_states_only_allow_sticky_sessions() {
        let mut obs = base();
        obs.usage_window = UsageWindowObservation::Warning;
        let decision = derive_slot_state(&obs);
        assert_eq!(decision.state, SlotScheduleStateKind::Restricted);
        assert_eq!(
            decision.restricted_reason,
            Some(SlotRestrictedReason::UsageWarning)
        );
        assert!(!decision.allows_new_session());
        assert!(decision.allows_sticky_session());

        let mut obs = base();
        obs.maintenance = true;
        let decision = derive_slot_state(&obs);
        assert_eq!(decision.state, SlotScheduleStateKind::Restricted);
        assert_eq!(
            decision.restricted_reason,
            Some(SlotRestrictedReason::Maintenance)
        );

        let mut obs = base();
        obs.fleet_breaker = FleetObservation::Open;
        assert_eq!(
            derive_slot_state(&obs).restricted_reason,
            Some(SlotRestrictedReason::FleetBreaker)
        );
    }

    #[test]
    fn unschedulable_outranks_restricted() {
        let mut obs = base();
        obs.maintenance = true;
        obs.fleet_breaker = FleetObservation::Open;
        obs.credential = CredentialObservation::Cooldown;
        let decision = derive_slot_state(&obs);
        assert_eq!(decision.state, SlotScheduleStateKind::Unschedulable);
        assert_eq!(
            decision.unschedulable_reason,
            Some(SlotUnschedulableReason::CredentialCooldown)
        );
        assert_eq!(decision.restricted_reason, None);
    }

    #[test]
    fn off_outranks_every_other_dimension() {
        let mut obs = base();
        obs.desired_state = SlotDesiredState::Off;
        obs.container = ContainerObservation::StartFailed;
        obs.credential = CredentialObservation::Disabled;
        obs.usage_window = UsageWindowObservation::Exhausted;
        obs.maintenance = true;
        assert_eq!(derive_slot_state(&obs).state, SlotScheduleStateKind::Off);
    }

    #[test]
    fn crash_loop_and_slot_mismatch_are_unschedulable() {
        let mut obs = base();
        obs.cli_crash_loop = true;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::CliCrashLoop)
        );
        let mut obs = base();
        obs.slot_mismatch = true;
        assert_eq!(
            derive_slot_state(&obs).unschedulable_reason,
            Some(SlotUnschedulableReason::SlotMismatch)
        );
    }

    #[test]
    fn closed_reason_enums_round_trip() {
        for reason in SlotUnschedulableReason::ALL {
            assert_eq!(
                SlotUnschedulableReason::parse(reason.as_str()),
                Some(reason)
            );
            let json = serde_json::to_string(&reason).unwrap();
            let parsed: SlotUnschedulableReason = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, reason);
        }
        for reason in SlotRestrictedReason::ALL {
            assert_eq!(SlotRestrictedReason::parse(reason.as_str()), Some(reason));
        }
        assert_eq!(SlotUnschedulableReason::parse("made_up_reason"), None);
        assert_eq!(SlotRestrictedReason::parse("made_up_reason"), None);
    }

    #[test]
    fn decision_serializes_reason_string() {
        let decision = SlotStateDecision::unschedulable(SlotUnschedulableReason::EgressUnbound);
        assert_eq!(decision.reason_string(), Some("egress_unbound"));
        let json = serde_json::to_value(&decision).unwrap();
        assert_eq!(json["state"], "unschedulable");
        assert_eq!(json["unschedulableReason"], "egress_unbound");
        assert!(json.get("restrictedReason").is_none());
    }
}
