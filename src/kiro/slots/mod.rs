//! vm 二期：真 kiro-cli 进程槽位（容器槽位 + 进程总线 + 槽位状态机 + ksk_ key 管道）。
//!
//! 总开关是配置里的 `slots.enabled`（默认 false）：关闭时不启动编排器、不写槽位表、
//! 请求管线不经过槽位分支，现有直连域行为逐字节不变。设计与边界见
//! `docs/vm-phase2-blueprint.md`、`docs/vm-phase2-bus-and-state.md` 与
//! `docs/vm-phase2-implementation.md`。

pub mod bridge;
pub mod bus;
pub mod daemon;
pub mod docker;
pub mod http1;
pub mod keys;
pub mod orchestrator;
pub mod profile;
pub mod state;
pub mod storage;

pub use orchestrator::SlotPool;

#[cfg(test)]
mod tests {
    use crate::model::config::SlotsConfig;

    #[test]
    fn slots_config_defaults_are_disabled_and_serde_stable() {
        let config = SlotsConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.daemon_engine, "acp");
        assert!(config.require_egress_proxy);
        assert!(config.auto_mint_api_key);
        assert_eq!(config.network_pool, "10.64.0.0/10");
        assert_eq!(
            config.effective_image(),
            "ghcr.io/2ue/kiro-slot-base:3.14.0"
        );
        assert!(config.validate().is_ok());

        let parsed: SlotsConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, config);

        let custom: SlotsConfig = serde_json::from_str(
            r#"{"enabled":true,"daemonEngine":"chat","requireEgressProxy":false}"#,
        )
        .unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.daemon_engine, "chat");
        assert!(!custom.require_egress_proxy);
        assert_eq!(custom.max_slots, 64);
        assert_eq!(custom.reconcile_interval_secs, 15);

        let bad = SlotsConfig {
            daemon_engine: "unknown".to_string(),
            ..SlotsConfig::default()
        };
        assert!(bad.validate().is_err());

        let bad_pool = SlotsConfig {
            network_pool: "10.64.0.0/25".to_string(),
            ..SlotsConfig::default()
        };
        assert!(bad_pool.validate().is_err());
        let bad_pool = SlotsConfig {
            network_pool: "not-a-cidr".to_string(),
            ..SlotsConfig::default()
        };
        assert!(bad_pool.validate().is_err());
    }
}
