//! P2-4 ksk_ key 管道：自动铸造 / 绑定账本 / 轮换 / 撤销前置检查。
//!
//! 复用现有官方 Key 管理能力（`KiroProvider::create_kiro_api_key_for_credential` +
//! `credential_kiro_api_keys` 表），补齐设计稿里的缺口：
//! - G-1 自动铸造：OAuth/JSON 导入成功后自动调 CreateApiKey 并落表（由编排器/导入钩子触发）；
//! - G-2 绑定账本：`slot_key_bindings` 记录槽位当前注入的 key，多 key 时有明确 active；
//! - G-4 轮换：新 key 铸造 → 绑定 active → 旧 key 撤销并退休；
//! - G-5 撤销前置：仍被槽位 active 绑定的 key 不允许直接撤销。

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

use crate::kiro::provider::KiroProvider;
use crate::storage::kiro_api_keys::{self, StoredKiroApiKey};

use super::storage;

/// 生成槽位自动铸造用的 key 名称（官方限制 1–64 字符）。
pub fn slot_key_label(prefix: &str, credential_id: u64) -> String {
    let prefix = prefix.trim();
    let prefix = if prefix.is_empty() {
        "kiro-slot"
    } else {
        prefix
    };
    let suffix = format!("-{credential_id}");
    let max_prefix_chars = 64usize.saturating_sub(suffix.chars().count()).max(1);
    let trimmed: String = prefix.chars().take(max_prefix_chars).collect();
    format!("{trimmed}{suffix}")
}

/// 槽位当前可用的 ksk_ key 选择结果。
#[derive(Debug, Clone)]
pub enum SlotKeySelection {
    Bound { key: StoredKiroApiKey },
    Missing,
}

impl SlotKeySelection {
    pub fn key(&self) -> Option<&StoredKiroApiKey> {
        match self {
            Self::Bound { key, .. } => Some(key),
            Self::Missing => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct KeyRotationOutcome {
    pub new_key: StoredKiroApiKey,
    pub retired_key_id: Option<String>,
    pub revoke_error: Option<String>,
}

/// 调用官方控制面为来源账号铸造一个 ksk_ key 并写入 `credential_kiro_api_keys`。
pub async fn mint_key_for_credential(
    provider: &KiroProvider,
    pool: &PgPool,
    credential_id: u64,
    label: &str,
) -> Result<StoredKiroApiKey> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 64 {
        bail!("密钥名称须为 1–64 个字符");
    }
    let created = provider
        .create_kiro_api_key_for_credential(credential_id, label)
        .await
        .with_context(|| format!("为凭据 {credential_id} 铸造官方 ksk_ key 失败"))?;
    if created.key_id.trim().is_empty() {
        bail!("上游创建成功但缺少 Key ID，无法落表管理（请检查官方控制台）");
    }
    if !created.api_key.starts_with("ksk_") || created.api_key.len() <= 4 {
        bail!("上游返回的 API Key 形态异常（缺少 ksk_ 前缀）");
    }
    let stored = StoredKiroApiKey {
        credential_id,
        key_id: created.key_id,
        api_key: created.api_key,
        label: created.label,
        key_prefix: created.key_prefix,
        region: created.region,
        profile_arn: created.profile_arn,
        created_at: created.created_at,
    };
    kiro_api_keys::save(pool, &stored)
        .await
        .with_context(|| format!("保存凭据 {credential_id} 的官方 ksk_ key 失败"))?;
    Ok(stored)
}

/// 该凭据最近创建并保存的 ksk_ key。
pub async fn latest_key_for_credential(
    pool: &PgPool,
    credential_id: u64,
) -> Result<Option<StoredKiroApiKey>> {
    let mut keys = kiro_api_keys::list(pool, &[credential_id], 0).await?;
    Ok(keys.drain(..).next())
}

/// 确保槽位有 active 绑定的 key：已有绑定且记录仍在 → 复用；否则取最近一条并绑定。
/// 返回 `Missing` 表示该凭据还没有任何 ksk_ key（需要铸造或回退 OAuth 客户端注入）。
pub async fn ensure_slot_key(
    pool: &PgPool,
    slot_id: u64,
    credential_id: u64,
) -> Result<SlotKeySelection> {
    if let Some(binding) = storage::active_key_binding(pool, slot_id).await?
        && let Some(key) = kiro_api_keys::get(pool, credential_id, &binding.key_id).await?
    {
        return Ok(SlotKeySelection::Bound { key });
    }
    let Some(key) = latest_key_for_credential(pool, credential_id).await? else {
        return Ok(SlotKeySelection::Missing);
    };
    storage::bind_key(pool, slot_id, credential_id, &key.key_id, "active").await?;
    Ok(SlotKeySelection::Bound { key })
}

/// 撤销前置检查（G-5）：仍被槽位 active 绑定的 key 不能直接撤销。
pub async fn revoke_key_precheck(
    pool: &PgPool,
    slot_id: u64,
    key_id: &str,
) -> std::result::Result<(), String> {
    match storage::active_key_binding(pool, slot_id).await {
        Ok(Some(binding)) if binding.key_id == key_id => Err(format!(
            "Key {key_id} 仍是槽位 {slot_id} 的 active 注入 key，请先轮换或停槽再撤销"
        )),
        Ok(_) => Ok(()),
        Err(error) => Err(format!("检查槽位 key 绑定失败: {error}")),
    }
}

/// 撤销一个官方 ksk_ key：先做槽位 active 绑定前置检查，再调官方 DeleteApiKey，
/// 官方不存在视为完成，最后删除本地记录。
pub async fn delete_key_checked(
    pool: &PgPool,
    slot_id: u64,
    credential_id: u64,
    key_id: &str,
    provider: &KiroProvider,
) -> Result<()> {
    revoke_key_precheck(pool, slot_id, key_id)
        .await
        .map_err(anyhow::Error::msg)?;
    let Some(stored) = kiro_api_keys::get(pool, credential_id, key_id).await? else {
        storage::update_key_binding_state(pool, slot_id, key_id, "retired").await?;
        return Ok(());
    };
    provider
        .delete_kiro_api_key_for_credential(
            credential_id,
            &stored.key_id,
            &stored.region,
            &stored.profile_arn,
        )
        .await
        .with_context(|| format!("官方撤销 Key {key_id} 失败"))?;
    kiro_api_keys::remove(pool, credential_id, key_id).await?;
    storage::update_key_binding_state(pool, slot_id, key_id, "retired").await?;
    Ok(())
}

/// 轮换槽位 key（G-4）：先铸造新 key 并绑定 active，再撤销旧 key 并退休。
/// 旧 key 撤销失败不阻断新 key 生效，错误放进返回值供 admin 展示/重试。
pub async fn rotate_slot_key(
    pool: &PgPool,
    slot_id: u64,
    credential_id: u64,
    provider: &KiroProvider,
    label: &str,
) -> Result<KeyRotationOutcome> {
    let previous = storage::active_key_binding(pool, slot_id).await?;
    let new_key = mint_key_for_credential(provider, pool, credential_id, label).await?;
    storage::bind_key(pool, slot_id, credential_id, &new_key.key_id, "active").await?;

    let mut retired_key_id = None;
    let mut revoke_error = None;
    if let Some(previous) = previous
        && previous.key_id != new_key.key_id
    {
        retired_key_id = Some(previous.key_id.clone());
        if let Err(error) =
            delete_key_checked(pool, slot_id, credential_id, &previous.key_id, provider).await
        {
            storage::update_key_binding_state(pool, slot_id, &previous.key_id, "retired").await?;
            revoke_error = Some(format!("旧 key 官方撤销失败（本地标记 retired）: {error}"));
        }
    }

    Ok(KeyRotationOutcome {
        new_key,
        retired_key_id,
        revoke_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_label_is_bounded_and_identifies_credential() {
        assert_eq!(slot_key_label("kiro-slot", 42), "kiro-slot-42");
        assert_eq!(slot_key_label("  ", 7), "kiro-slot-7");
        let long = slot_key_label(&"x".repeat(100), 123456);
        assert!(long.chars().count() <= 64);
        assert!(long.ends_with("-123456"));
    }

    #[test]
    fn selection_exposes_bound_key_only_when_present() {
        assert!(SlotKeySelection::Missing.key().is_none());
        let key = StoredKiroApiKey {
            credential_id: 1,
            key_id: "kid".to_string(),
            api_key: "ksk_test".to_string(),
            label: "l".to_string(),
            key_prefix: "ksk_t".to_string(),
            region: "us-east-1".to_string(),
            profile_arn: String::new(),
            created_at: 0,
        };
        let selection = SlotKeySelection::Bound { key: key.clone() };
        assert_eq!(
            selection.key().map(|item| item.key_id.as_str()),
            Some("kid")
        );
    }
}
