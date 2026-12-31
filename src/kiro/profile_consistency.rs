//! 凭据级客户端画像自洽校验（`profileSelfConsistencyEnabled`，默认关闭）。
//!
//! 打开开关后，凭据级 `kiroVersion` / `systemVersion` 覆盖在进入请求组装前先通过这里的
//! 规则校验；未通过的覆盖项回退全局值，并对同一凭据同一字段只记录一次警告日志（留痕）。
//! 校验只约束凭据级覆盖：全局配置本身（含历史值）不参与校验，保证默认关闭时行为逐字节不变。

use std::collections::HashSet;
use std::sync::OnceLock;

use parking_lot::Mutex;

use crate::kiro::kiro_version;

/// 真实 Node 客户端 `process.platform` 会报告的 OS 串集合。
///
/// IDE UA 的 `os/<systemVersion>` 值来自 Node 进程，因此凭据级 `systemVersion` 覆盖里的
/// OS 串必须属于这个集合，才可能是一台真实客户端机器。
const KNOWN_OS_TOKENS: &[&str] = &[
    "aix", "android", "cygwin", "darwin", "freebsd", "haiku", "linux", "netbsd", "openbsd",
    "sunos", "win32",
];

/// 校验凭据级 `kiroVersion` 覆盖：必须是格式合法的版本号，且在已核实的
/// IDE ↔ streaming SDK 配对表（`VERIFIED_STREAMING_SDK_PAIRS`）里。不在表里的版本
/// 会让 UA 同时出现 `KiroIDE-<覆盖版本>` 与 legacy SDK 常量，属于不自洽画像。
pub(crate) fn check_kiro_version_override(version: &str) -> Result<(), String> {
    if kiro_version::verified_streaming_sdk_version_for_ide(version).is_none() {
        return Err(format!(
            "kiroVersion {version} 不在已核实的 streaming SDK 配对表（VERIFIED_STREAMING_SDK_PAIRS）里"
        ));
    }
    Ok(())
}

/// 校验凭据级 `systemVersion` 覆盖：必须能拆成 `<OS 串>#<OS 版本>`，OS 串属于真实
/// 客户端平台集合，OS 版本非空且不含空白/控制字符。
pub(crate) fn check_system_version_override(system_version: &str) -> Result<(), String> {
    let Some((os_token, os_build)) = system_version.split_once('#') else {
        return Err(
            "systemVersion 缺少 `#` 分隔的 OS 串（应为 `<OS>#<OS 版本>`，如 win32#10.0.22631）"
                .to_string(),
        );
    };
    let os_token = os_token.trim();
    if !KNOWN_OS_TOKENS.contains(&os_token) {
        return Err(format!(
            "systemVersion 的 OS 串 \"{os_token}\" 不是真实客户端会报告的平台名"
        ));
    }
    let os_build = os_build.trim();
    if os_build.is_empty()
        || os_build
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("systemVersion 的 OS 版本为空或包含空白/控制字符".to_string());
    }
    Ok(())
}

/// 同一凭据同一字段的回退在进程内只告警一次，避免逐请求刷日志。
fn reported_fallbacks() -> &'static Mutex<HashSet<String>> {
    static REPORTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    REPORTED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 记录一次"覆盖未通过自洽校验、已回退全局"的留痕。重复命中不再写日志。
pub(crate) fn report_rejected_override(
    credential_id: Option<u64>,
    field: &str,
    value: &str,
    reason: &str,
) {
    let key = format!("{credential_id:?}|{field}");
    if reported_fallbacks().lock().insert(key) {
        tracing::warn!(
            credential_id = ?credential_id,
            field = field,
            value = %value,
            reason = %reason,
            "凭据级客户端画像覆盖未通过自洽校验，本进程内该字段回退全局值"
        );
    }
}

#[cfg(test)]
pub(crate) fn reported_fallback_keys() -> Vec<String> {
    reported_fallbacks().lock().iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_kiro_version_overrides_pass_the_pairing_table() {
        for version in ["1.4.154", "1.4.121", " 1.4.121 "] {
            assert!(
                check_kiro_version_override(version).is_ok(),
                "{version} should be a verified IDE release"
            );
        }
    }

    #[test]
    fn unverified_or_malformed_kiro_version_overrides_are_rejected() {
        for version in [
            "2.0.555",
            "1.4.155",
            "0.11.107",
            "1.4.121-beta",
            "1.4",
            "",
            "1.4.62\r\nX-Evil: 1",
        ] {
            assert!(
                check_kiro_version_override(version).is_err(),
                "{version:?} has no verified SDK pairing"
            );
        }
    }

    #[test]
    fn system_version_overrides_with_known_os_tokens_pass() {
        for system_version in [
            "win32#10.0.22631",
            "darwin#24.6.0",
            "linux#6.1.0-13-amd64",
            " freebsd # 14.0 ",
        ] {
            assert!(
                check_system_version_override(system_version).is_ok(),
                "{system_version:?} should parse as <OS>#<build>"
            );
        }
    }

    #[test]
    fn malformed_system_version_overrides_are_rejected() {
        for system_version in [
            "",
            "10.0.22631",
            "wind32#10.0.1",
            "win32#",
            "win32#10.0 build x",
            "win32#10.0\r\nX-Evil: 1",
            "#22631",
        ] {
            assert!(
                check_system_version_override(system_version).is_err(),
                "{system_version:?} should be rejected"
            );
        }
    }

    #[test]
    fn rejected_override_trace_is_recorded_once_per_credential_and_field() {
        reported_fallback_keys().iter().for_each(|key| {
            assert!(
                !key.starts_with("None|kiroVersion|trace-test") && !key.contains("trace-test"),
                "unexpected pre-existing trace key"
            );
        });

        report_rejected_override(Some(9_001), "kiroVersion", "2.0.555", "trace-test-reason");
        let first = reported_fallback_keys();
        let key = format!("{:?}|kiroVersion", Some(9_001u64));
        assert!(first.contains(&key), "trace should be recorded once");

        report_rejected_override(Some(9_001), "kiroVersion", "2.0.555", "trace-test-reason");
        assert_eq!(
            reported_fallback_keys()
                .iter()
                .filter(|entry| **entry == key)
                .count(),
            1,
            "repeat hits must not duplicate the trace"
        );

        report_rejected_override(Some(9_002), "kiroVersion", "2.0.555", "trace-test-reason");
        assert!(
            reported_fallback_keys().contains(&format!("{:?}|kiroVersion", Some(9_002u64))),
            "different credentials get their own trace"
        );
    }
}
