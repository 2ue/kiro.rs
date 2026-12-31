//! P2-5 槽位环境画像：确定性 HMAC-SHA256 派生树。
//!
//! 借鉴 vm2api `machine_profile.rs` 的核心设计（不照抄字段全集）：整份画像是一棵
//! 确定性派生树，根 = `HMAC(pepper, "<credential_id>|<account_material>|<reseed_nonce>")`，
//! 每个字段独立分支派生，同一账号永远派生同一台"机器"，跨重建/迁移稳定；字段之间
//! 由同一根保证自洽（时区、locale、git 身份、hostname、machine-id 互相不矛盾）。
//!
//! 只物化 kiro-cli 实际能观测到的身份：machine-id、hostname、时区、locale、
//! git 身份。硬件层（SMBIOS/TPM）与内核层（boot_id）明确不做（与调研文一致）。

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::kiro::model::credentials::KiroCredentials;

type HmacSha256 = Hmac<Sha256>;

pub const SLOT_PROFILE_SCHEMA: &str = "kiro-slot-profile/v1";
pub const SLOT_PROFILE_VERSION: &str = "profile-v1";

const FIRST_NAMES: [&str; 16] = [
    "alex", "morgan", "casey", "riley", "jamie", "avery", "quinn", "drew", "cameron", "reese",
    "skyler", "hayden", "rowan", "emerson", "finley", "sawyer",
];

const LAST_NAMES: [&str; 16] = [
    "chen", "patel", "garcia", "kim", "nguyen", "brown", "wilson", "taylor", "martinez",
    "anderson", "thomas", "moore", "jackson", "white", "harris", "clark",
];

/// 美国时区池（与常见 VPS 出口 geo 自洽；校验使用标准 IANA 名称）。
const TIMEZONES: [&str; 7] = [
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Phoenix",
    "America/Anchorage",
    "Pacific/Honolulu",
];

const LOCALES: [&str; 2] = ["en_US.UTF-8", "C.UTF-8"];

/// 一个槽位的完整环境画像（可序列化进 slots.profile 与 profile.json）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotProfile {
    pub schema: String,
    pub profile_version: String,
    pub slot_id: u64,
    pub machine_id: String,
    pub hostname: String,
    pub tz: String,
    pub locale: String,
    pub username: String,
    pub git_name: String,
    pub git_email: String,
    pub kiro_cli_version: String,
    /// 画像根摘要（不可逆，用于排障时判断两个槽是否同源，不暴露原始种子）。
    pub profile_digest: String,
}

/// 账号派生材料：对凭据密钥做 SHA-256，避免把原始 token/key 拼进派生消息。
pub fn account_material_for_credentials(credentials: &KiroCredentials) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"kiro-slot-account-material-v1");
    hasher.update([0]);
    if let Some(api_key) = credentials
        .kiro_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        hasher.update(b"api_key");
        hasher.update(api_key.as_bytes());
    } else if let Some(refresh_token) = credentials
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        hasher.update(b"refresh_token");
        hasher.update(refresh_token.as_bytes());
    } else if let Some(id) = credentials.id {
        hasher.update(b"credential_id");
        hasher.update(id.to_be_bytes());
    } else {
        hasher.update(b"email");
        hasher.update(credentials.email.as_deref().unwrap_or("").as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度的密钥");
    mac.update(message);
    let output = mac.finalize().into_bytes();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&output);
    bytes
}

fn branch(root: &[u8; 32], label: &str) -> [u8; 32] {
    hmac_sha256(root, label.as_bytes())
}

fn branch_u64(root: &[u8; 32], label: &str) -> u64 {
    let digest = branch(root, label);
    u64::from_be_bytes(digest[..8].try_into().expect("8 字节切片"))
}

/// 从 32 字节摘要生成 32 位小写 hex machine-id，并拒绝全零值。
fn machine_id_from_digest(digest: &[u8; 32]) -> String {
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    if bytes.iter().all(|byte| *byte == 0) {
        bytes[15] = 1;
    }
    hex::encode(bytes)
}

fn username_from(root: &[u8; 32]) -> String {
    let first = FIRST_NAMES[(branch_u64(root, "persona-first-v1") as usize) % FIRST_NAMES.len()];
    let last = LAST_NAMES[(branch_u64(root, "persona-last-v1") as usize) % LAST_NAMES.len()];
    format!("{first}{last}")
}

fn hostname_from(root: &[u8; 32], username: &str) -> String {
    let suffix = branch(root, "hostname-tag-v1");
    let tag = hex::encode(&suffix[..2]);
    let base: String = username
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .take(12)
        .collect();
    format!("{}-{}", if base.is_empty() { "dev" } else { &base }, tag)
}

/// 派生一个槽位的确定性环境画像。
pub fn derive_slot_profile(
    pepper: &[u8],
    credential_id: u64,
    account_material: &str,
    proxy_resource_id: Option<u64>,
    reseed_nonce: Option<&str>,
) -> SlotProfile {
    let mut message = format!(
        "{credential_id}|{account_material}|{}",
        reseed_nonce.unwrap_or("")
    );
    if let Some(proxy_id) = proxy_resource_id {
        message.push_str(&format!("|proxy:{proxy_id}"));
    }
    let root = hmac_sha256(pepper, message.as_bytes());

    let machine_id = machine_id_from_digest(&branch(&root, "machine-id-v1"));
    let username = username_from(&root);
    let hostname = hostname_from(&root, &username);
    let tz = TIMEZONES[(branch_u64(&root, "runtime-tz-v1") as usize) % TIMEZONES.len()].to_string();
    let locale =
        LOCALES[(branch_u64(&root, "runtime-locale-v1") as usize) % LOCALES.len()].to_string();
    let first = FIRST_NAMES[(branch_u64(&root, "persona-first-v1") as usize) % FIRST_NAMES.len()];
    let last = LAST_NAMES[(branch_u64(&root, "persona-last-v1") as usize) % LAST_NAMES.len()];
    let git_name = format!("{} {}", capitalize(first), capitalize(last));
    let git_email = format!("{username}@users.noreply.github.com");
    let digest = branch(&root, "profile-digest-v1");

    SlotProfile {
        schema: SLOT_PROFILE_SCHEMA.to_string(),
        profile_version: SLOT_PROFILE_VERSION.to_string(),
        slot_id: credential_id,
        machine_id,
        hostname,
        tz,
        locale,
        username,
        git_name,
        git_email,
        kiro_cli_version: String::new(),
        profile_digest: hex::encode(&digest[..16]),
    }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

impl SlotProfile {
    /// 写入 slots.profile 与容器 `profile.json` 的 JSON 形态（含 CLI 版本）。
    pub fn to_json(&self, kiro_cli_version: &str) -> serde_json::Value {
        let mut profile = self.clone();
        profile.kiro_cli_version = kiro_cli_version.to_string();
        serde_json::to_value(profile).unwrap_or_else(|_| serde_json::json!({}))
    }

    /// 容器启动 env（供 materialize-env.sh 物化）。
    pub fn container_env(&self, egress_proxy: Option<&str>) -> Vec<(String, String)> {
        let mut env = vec![
            ("SLOT_ID".to_string(), self.slot_id.to_string()),
            ("SLOT_MACHINE_ID".to_string(), self.machine_id.clone()),
            ("SLOT_HOSTNAME".to_string(), self.hostname.clone()),
            ("SLOT_TZ".to_string(), self.tz.clone()),
            ("SLOT_LOCALE".to_string(), self.locale.clone()),
            ("SLOT_USERNAME".to_string(), self.username.clone()),
            ("SLOT_GIT_NAME".to_string(), self.git_name.clone()),
            ("SLOT_GIT_EMAIL".to_string(), self.git_email.clone()),
            (
                "SLOT_KIRO_CLI_VERSION".to_string(),
                self.kiro_cli_version.clone(),
            ),
        ];
        if let Some(proxy) = egress_proxy {
            env.push(("SLOT_EGRESS_SOCKS5".to_string(), proxy.to_string()));
            env.push(("SLOT_EGRESS_PROBE".to_string(), "1".to_string()));
        }
        env
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_is_deterministic_and_stable_across_calls() {
        let pepper = b"installation-pepper";
        let first = derive_slot_profile(pepper, 42, "material-a", Some(7), None);
        let second = derive_slot_profile(pepper, 42, "material-a", Some(7), None);
        assert_eq!(first, second);
    }

    #[test]
    fn different_credentials_or_proxy_or_pepper_produce_different_machines() {
        let base = derive_slot_profile(b"p", 1, "material-a", Some(7), None);
        let other_id = derive_slot_profile(b"p", 2, "material-a", Some(7), None);
        let other_material = derive_slot_profile(b"p", 1, "material-b", Some(7), None);
        let other_proxy = derive_slot_profile(b"p", 1, "material-a", Some(8), None);
        let other_pepper = derive_slot_profile(b"q", 1, "material-a", Some(7), None);
        assert_ne!(base.machine_id, other_id.machine_id);
        assert_ne!(base.machine_id, other_material.machine_id);
        assert_ne!(base.machine_id, other_proxy.machine_id);
        assert_ne!(base.machine_id, other_pepper.machine_id);
        assert_ne!(base.profile_digest, other_id.profile_digest);
    }

    #[test]
    fn machine_id_is_32_lowercase_hex_and_nonzero() {
        for credential_id in 0..64 {
            let profile = derive_slot_profile(b"p", credential_id, "m", None, None);
            assert_eq!(profile.machine_id.len(), 32);
            assert!(
                profile
                    .machine_id
                    .chars()
                    .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
            );
            assert!(profile.machine_id.chars().any(|ch| ch != '0'));
        }
    }

    #[test]
    fn hostname_is_rfc1123_compatible_and_timezone_is_iana() {
        for credential_id in 0..32 {
            let profile = derive_slot_profile(b"p", credential_id, "m", None, None);
            assert!(profile.hostname.len() <= 63);
            assert!(
                profile
                    .hostname
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
            );
            assert!(!profile.hostname.starts_with('-'));
            assert!(!profile.hostname.ends_with('-'));
            assert!(TIMEZONES.contains(&profile.tz.as_str()));
            assert!(LOCALES.contains(&profile.locale.as_str()));
            assert!(profile.git_email.ends_with("@users.noreply.github.com"));
        }
    }

    #[test]
    fn account_material_hashes_secrets_instead_of_embedding_them() {
        let credentials = KiroCredentials {
            id: Some(5),
            refresh_token: Some("refresh-secret-value".to_string()),
            ..Default::default()
        };
        let material = account_material_for_credentials(&credentials);
        assert_eq!(material.len(), 64);
        assert!(!material.contains("refresh-secret-value"));

        let mut api_key_credentials = credentials.clone();
        api_key_credentials.kiro_api_key = Some("ksk_secret".to_string());
        let api_material = account_material_for_credentials(&api_key_credentials);
        assert_ne!(material, api_material);
        assert!(!api_material.contains("ksk_secret"));
    }

    #[test]
    fn profile_json_carries_cli_version_and_env_projection() {
        let mut profile = derive_slot_profile(b"p", 9, "m", None, None);
        let json = profile.to_json("3.14.0");
        assert_eq!(json["schema"], SLOT_PROFILE_SCHEMA);
        assert_eq!(json["kiroCliVersion"], "3.14.0");
        assert_eq!(json["slotId"], 9);
        profile.kiro_cli_version = "3.14.0".to_string();
        let env = profile.container_env(Some("socks5h://proxy:1080"));
        assert!(
            env.iter()
                .any(|(k, v)| k == "SLOT_MACHINE_ID" && v == &profile.machine_id)
        );
        assert!(
            env.iter()
                .any(|(k, v)| k == "SLOT_EGRESS_SOCKS5" && v == "socks5h://proxy:1080")
        );
    }
}
