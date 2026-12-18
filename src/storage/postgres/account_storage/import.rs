//! 配置包按账号名称匹配本地目标，来源 ID 仅用于重映射包内引用。
use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};

use super::super::accounts::normalize_new_account;
use super::super::{Account, CreateAccountRequest};
use super::{clear_legacy_account_columns, persist_normalized_account};

pub enum ImportFormat {
    Legacy,
    Current,
}

struct ImportedAccount {
    source_id: Option<u64>,
    request: CreateAccountRequest,
    normalize_model_version_dots: bool,
}

pub struct AccountBatch(Vec<ImportedAccount>);

impl AccountBatch {
    pub fn decode(values: &[Value], format: ImportFormat) -> anyhow::Result<Self> {
        let mut names = HashSet::new();
        let mut source_ids = HashSet::new();
        let mut accounts = Vec::with_capacity(values.len());
        for value in values {
            let fields = value
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("账号必须为对象"))?;
            let source_id = match fields.get("id") {
                Some(value) => {
                    let id = value
                        .as_u64()
                        .ok_or_else(|| anyhow::anyhow!("账号 id 必须为无符号整数"))?;
                    anyhow::ensure!(source_ids.insert(id), "账号 id 重复：{id}");
                    Some(id)
                }
                None if matches!(format, ImportFormat::Legacy) => None,
                None => anyhow::bail!("账号缺少用于路由引用的 id"),
            };
            let fields = fields
                .iter()
                .map(|(key, value)| (camel_case(key), value.clone()))
                .collect();
            let fields = Value::Object(fields);
            let normalize_model_version_dots = fields["normalizeModelVersionDots"]
                .as_bool()
                .unwrap_or(false);
            let request = normalize_new_account(serde_json::from_value(fields)?)?;
            anyhow::ensure!(
                names.insert(request.name.clone()),
                "账号自然键 name 重复：{}",
                request.name
            );
            accounts.push(ImportedAccount {
                source_id,
                request,
                normalize_model_version_dots,
            });
        }
        Ok(Self(accounts))
    }

    /// 调用方持有 accounts 的排他表锁，整批导入期间名称与主键的映射保持稳定。
    pub async fn replace_in_tx(
        self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> anyhow::Result<BTreeMap<u64, u64>> {
        let existing = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT id, name, platform FROM accounts ORDER BY (deleted_at IS NULL) DESC, id",
        )
        .fetch_all(&mut **tx)
        .await?;
        let mut targets = HashMap::with_capacity(existing.len());
        for (id, name, platform) in existing {
            targets
                .entry(name.trim().to_owned())
                .or_insert((id, platform));
        }

        let mut id_map = BTreeMap::new();
        let mut retained = Vec::with_capacity(self.0.len());
        for account in self.0 {
            let existing_id = match targets.remove(&account.request.name) {
                Some((id, platform)) => {
                    anyhow::ensure!(
                        platform == account.request.platform.as_str(),
                        "账号 {} 的平台创建后不可修改",
                        account.request.name
                    );
                    Some(id)
                }
                None => None,
            };
            let source_id = account.source_id;
            let id = account.persist(tx, existing_id).await?;
            if let Some(old) = source_id {
                id_map.insert(old, u64::try_from(id)?);
            }
            retained.push(id);
        }
        sqlx::query("DELETE FROM accounts WHERE id <> ALL($1::bigint[])")
            .bind(&retained)
            .execute(&mut **tx)
            .await?;
        Ok(id_map)
    }
}

impl ImportedAccount {
    async fn persist(
        self,
        tx: &mut Transaction<'_, Postgres>,
        existing_id: Option<i64>,
    ) -> anyhow::Result<i64> {
        let request = self.request;
        let statement = match existing_id {
            Some(_) => {
                r#"
                UPDATE accounts SET
                    name=$1, base_url=$2, api_key='', auth_type=$3, platform=$4,
                    normalize_model_version_dots=$5, storage_version=1,
                    revision=GREATEST(revision, (SELECT t.revision FROM upstream_targets t
                                                 WHERE t.target_id=accounts.id))+1,
                    updated_at=now(), deleted_at=NULL
                WHERE id=$6
                RETURNING id, revision, created_at, updated_at
            "#
            }
            None => {
                r#"
                INSERT INTO accounts (name, base_url, api_key, auth_type, platform,
                                      normalize_model_version_dots, storage_version)
                VALUES ($1, $2, '', $3, $4, $5, 1)
                RETURNING id, revision, created_at, updated_at
            "#
            }
        };
        let mut query = sqlx::query(statement)
            .bind(&request.name)
            .bind(&request.base_url)
            .bind(request.auth_type.as_str())
            .bind(request.platform.as_str())
            .bind(self.normalize_model_version_dots);
        if let Some(id) = existing_id {
            query = query.bind(id);
        }
        let row = query.fetch_one(&mut **tx).await?;
        let id: i64 = row.try_get("id")?;
        let mut account =
            Account::from_create(request, u64::try_from(id)?, row.try_get("created_at")?);
        account.revision = u64::try_from(row.try_get::<i64, _>("revision")?)?;
        account.updated_at = row.try_get("updated_at")?;
        persist_normalized_account(tx, &account).await?;
        if existing_id.is_some() {
            clear_legacy_account_columns(tx, id).await?;
        }
        Ok(id)
    }
}

fn camel_case(key: &str) -> String {
    let mut parts = key.split('_');
    let mut name = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            name.extend(first.to_uppercase());
            name.extend(chars);
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(name: &str) -> Value {
        json!({
            "name": name,
            "baseUrl": "https://upstream.example/v1",
            "apiKey": "secret"
        })
    }

    #[test]
    fn only_legacy_accounts_may_omit_source_ids() {
        let mut item = account("team");
        let items = std::slice::from_ref(&item);
        assert!(AccountBatch::decode(items, ImportFormat::Current).is_err());
        let legacy = AccountBatch::decode(items, ImportFormat::Legacy).unwrap();
        assert_eq!(legacy.0[0].source_id, None);
        item["id"] = json!(42);
        let current = AccountBatch::decode(&[item], ImportFormat::Current).unwrap();
        assert_eq!(current.0[0].source_id, Some(42));
    }

    #[test]
    fn both_formats_reject_invalid_and_duplicate_source_ids() {
        let mut item = account("team");
        for id in [Value::Null, json!("42"), json!(-1), json!(1.5), json!(true)] {
            item["id"] = id;
            for format in [ImportFormat::Current, ImportFormat::Legacy] {
                assert!(AccountBatch::decode(std::slice::from_ref(&item), format).is_err());
            }
        }
        let mut second = account("other");
        item["id"] = json!(42);
        second["id"] = json!(42);
        let items = [item, second];
        for format in [ImportFormat::Current, ImportFormat::Legacy] {
            assert!(AccountBatch::decode(&items, format).is_err());
        }
    }

    #[test]
    fn import_names_are_trimmed_before_duplicate_detection() {
        let batch = AccountBatch::decode(&[account(" team ")], ImportFormat::Legacy).unwrap();
        assert_eq!(batch.0[0].request.name, "team");
        assert!(
            AccountBatch::decode(&[account("team"), account(" team ")], ImportFormat::Legacy,)
                .is_err()
        );
    }
}
