#[allow(unused_imports)]
use super::*;

pub(super) async fn load_normalized_account_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: u64,
) -> anyhow::Result<Option<Account>> {
    let id = i64::try_from(id).map_err(|_| anyhow::anyhow!("账号 id 超出 BIGINT 范围"))?;
    super::account_storage_read::load(tx, id, false).await
}

impl PostgresStore {
    pub async fn list_accounts(&self, mask_secrets: bool) -> anyhow::Result<Vec<Account>> {
        let mut accounts =
            super::account_storage_read::list(&self.pool, !mask_secrets, false, true).await?;
        if mask_secrets {
            accounts = accounts
                .into_iter()
                .map(|account| account.masked_for_admin_response())
                .collect();
        }
        Ok(accounts)
    }

    pub async fn list_dispatchable_accounts(&self) -> anyhow::Result<Vec<Account>> {
        super::account_storage_read::list(&self.pool, true, true, false).await
    }

    pub async fn list_account_eligibility(&self) -> anyhow::Result<Vec<AccountEligibility>> {
        Ok(
            super::account_storage_read::list(&self.pool, false, true, false)
                .await?
                .iter()
                .map(crate::accounts::account_eligibility_from_pool)
                .collect(),
        )
    }

    pub async fn get_account(
        &self,
        id: u64,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let Some(account) = super::account_storage_read::get(&self.pool, id).await? else {
            return Ok(None);
        };
        Ok(Some(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        }))
    }

    /// Defines the request's dispatch linearization point after request preparation and before
    /// attempt reservation/HTTP send. A mutation committed after this query does not revoke an
    /// already-started dispatch; callers must not hold a PostgreSQL lock across upstream I/O.
    pub async fn account_dispatch_revision_matches(
        &self,
        id: u64,
        expected_revision: u64,
    ) -> anyhow::Result<bool> {
        let matches: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM upstream_targets t
                JOIN target_health_state h USING (target_id)
                WHERE t.target_id = $1
                  AND t.revision = $2
                  AND t.deleted_at IS NULL
                  AND t.enabled = true
                  AND (
                      h.auto_disabled = false
                      OR (h.auto_disabled_until IS NOT NULL AND h.auto_disabled_until <= now())
                  )
            )
            "#,
        )
        .bind(id as i64)
        .bind(
            i64::try_from(expected_revision)
                .map_err(|_| anyhow::anyhow!("账号 revision 超出 PgSQL BIGINT 范围"))?,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(matches)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn create_account(&self, request: CreateAccountRequest) -> anyhow::Result<Account> {
        self.create_account_with_secret_policy(request, true).await
    }

    pub(crate) async fn create_account_unmasked(
        &self,
        request: CreateAccountRequest,
    ) -> anyhow::Result<Account> {
        self.create_account_with_secret_policy(request, false).await
    }

    pub(super) async fn create_account_with_secret_policy(
        &self,
        request: CreateAccountRequest,
        mask_secrets: bool,
    ) -> anyhow::Result<Account> {
        let account = normalize_new_account(request)?;
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "INSERT INTO accounts (name,base_url,api_key,auth_type,platform,storage_version) VALUES ($1,$2,'',$3,$4,1) RETURNING id,created_at"
        ).bind(&account.name).bind(&account.base_url).bind(account.auth_type.as_str())
            .bind(account.platform.as_str()).fetch_one(&mut *tx).await?;
        let id: i64 = row.try_get("id")?;
        let mut account =
            Account::from_create(account, u64::try_from(id)?, row.try_get("created_at")?);
        account.updated_at = account.created_at;
        super::account_storage::persist_normalized_account(&mut tx, &account).await?;
        let account = load_normalized_account_in_tx(&mut tx, account.id).await?;
        tx.commit().await?;
        let account = account.ok_or_else(|| anyhow::anyhow!("账号关系写入后无法读回"))?;
        Ok(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn update_account(
        &self,
        id: u64,
        request: UpdateAccountRequest,
    ) -> anyhow::Result<Option<Account>> {
        self.update_account_with_secret_policy(id, request, true)
            .await
    }

    pub(crate) async fn update_account_unmasked(
        &self,
        id: u64,
        request: UpdateAccountRequest,
    ) -> anyhow::Result<Option<Account>> {
        self.update_account_with_secret_policy(id, request, false)
            .await
    }

    pub(super) async fn update_account_with_secret_policy(
        &self,
        id: u64,
        request: UpdateAccountRequest,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let id_i64 = i64::try_from(id)?;
        let mut tx = self.pool.begin().await?;
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id_i64)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let Some(mut account) = load_normalized_account_in_tx(&mut tx, id).await? else {
            anyhow::bail!("账号关系主记录缺失");
        };
        account.apply_update(request)?;
        account.name = account.name.trim().to_owned();
        account.base_url = account.base_url.trim().trim_end_matches('/').to_owned();
        account.header_overrides = normalize_account_header_overrides(account.header_overrides)?;
        account.model_mapping_rules =
            normalize_account_model_mapping_rules(account.model_mapping_rules);
        account.supported_models = crate::models::support::normalize_supported_models_for_platform(
            account.platform,
            account.supported_models,
        );
        validate_account_input(
            &account.name,
            &account.base_url,
            account.max_concurrent_requests,
        )?;
        crate::accounts::platform_rules::validate(
            account.platform,
            account.auth_type,
            account.header_profile,
            account.append_beta_query,
        )?;
        crate::accounts::validate_account_fields(
            account.proxy_url.as_deref(),
            account.cost_multiplier,
            &account.overrides,
        )?;
        validate_account_route_rules(&account.route_rules)?;
        account.route_rules = normalize_route_rules(&account.route_rules);
        account.revision = account
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("账号 revision 溢出"))?;
        account.updated_at = Utc::now();
        super::account_storage::persist_normalized_account(&mut tx, &account).await?;
        sqlx::query("UPDATE accounts SET name=$2,base_url=$3,auth_type=$4,revision=$5,updated_at=$6 WHERE id=$1")
            .bind(id_i64).bind(&account.name).bind(&account.base_url).bind(account.auth_type.as_str())
            .bind(account.revision as i64).bind(account.updated_at).execute(&mut *tx).await?;
        let account = load_normalized_account_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("账号关系写入后无法读回"))?;
        tx.commit().await?;
        Ok(Some(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        }))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn set_account_enabled(
        &self,
        id: u64,
        enabled: bool,
    ) -> anyhow::Result<Option<Account>> {
        self.set_account_enabled_with_secret_policy(id, enabled, true)
            .await
    }

    pub(crate) async fn set_account_enabled_unmasked(
        &self,
        id: u64,
        enabled: bool,
    ) -> anyhow::Result<Option<Account>> {
        self.set_account_enabled_with_secret_policy(id, enabled, false)
            .await
    }

    pub(super) async fn set_account_enabled_with_secret_policy(
        &self,
        id: u64,
        enabled: bool,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(i64::try_from(id)?)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let revision: Option<i64> = sqlx::query_scalar(
            "UPDATE upstream_targets SET enabled=$2,revision=revision+1,updated_at=now() WHERE target_id=$1 AND deleted_at IS NULL RETURNING revision"
        ).bind(i64::try_from(id)?).bind(enabled).fetch_optional(&mut *tx).await?;
        let Some(revision) = revision else {
            tx.rollback().await?;
            return Ok(None);
        };
        sqlx::query("UPDATE accounts SET enabled=$2,revision=$3,updated_at=now() WHERE id=$1")
            .bind(id as i64)
            .bind(enabled)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
        let account = load_normalized_account_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("账号关系写入后无法读回"))?;
        tx.commit().await?;
        Ok(Some(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        }))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn set_account_supported_models(
        &self,
        id: u64,
        supported_models: Vec<String>,
    ) -> anyhow::Result<Option<Account>> {
        self.set_account_supported_models_with_secret_policy(id, supported_models, true)
            .await
    }

    pub(super) async fn set_account_supported_models_with_secret_policy(
        &self,
        id: u64,
        supported_models: Vec<String>,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let mut tx = self.pool.begin().await?;
        let target: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id as i64)
        .fetch_optional(&mut *tx)
        .await?;
        if target.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let platform: String =
            sqlx::query_scalar("SELECT adapter_id FROM upstream_targets WHERE target_id=$1")
                .bind(id as i64)
                .fetch_one(&mut *tx)
                .await?;
        let platform = decode_account_platform(&platform)?;
        let models = crate::models::support::normalize_supported_models_for_platform(
            platform,
            supported_models,
        );
        let revision: i64 = sqlx::query_scalar("UPDATE upstream_targets SET revision=revision+1,updated_at=now() WHERE target_id=$1 RETURNING revision")
            .bind(id as i64).fetch_one(&mut *tx).await?;
        sqlx::query("DELETE FROM target_model_rules WHERE target_id=$1")
            .bind(id as i64)
            .execute(&mut *tx)
            .await?;
        for (position, model) in models.iter().enumerate() {
            sqlx::query("INSERT INTO target_model_rules(target_id,position,pattern,revision) VALUES($1,$2,$3,$4)")
                .bind(id as i64).bind(i32::try_from(position)?).bind(model).bind(revision).execute(&mut *tx).await?;
        }
        sqlx::query(
            "UPDATE target_model_settings SET revision=$2,updated_at=now() WHERE target_id=$1",
        )
        .bind(id as i64)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE accounts SET revision=$2,updated_at=now() WHERE id=$1")
            .bind(id as i64)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
        let account = load_normalized_account_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("账号关系写入后无法读回"))?;
        tx.commit().await?;
        Ok(Some(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        }))
    }

    pub async fn soft_delete_account(&self, id: u64) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id as i64)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        let revision: Option<i64>=sqlx::query_scalar("UPDATE upstream_targets SET deleted_at=now(),revision=revision+1,updated_at=now() WHERE target_id=$1 AND deleted_at IS NULL RETURNING revision")
            .bind(id as i64).fetch_optional(&mut *tx).await?;
        if let Some(revision) = revision {
            sqlx::query(
                "UPDATE accounts SET deleted_at=now(),revision=$2,updated_at=now() WHERE id=$1",
            )
            .bind(id as i64)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(revision.is_some())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn clear_account_auto_disabled(&self, id: u64) -> anyhow::Result<Option<Account>> {
        self.clear_account_auto_disabled_with_secret_policy(id, true)
            .await
    }

    pub(crate) async fn clear_account_auto_disabled_unmasked(
        &self,
        id: u64,
    ) -> anyhow::Result<Option<Account>> {
        self.clear_account_auto_disabled_with_secret_policy(id, false)
            .await
    }

    pub(super) async fn clear_account_auto_disabled_with_secret_policy(
        &self,
        id: u64,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(id as i64)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        let revision: Option<i64>=sqlx::query_scalar("UPDATE upstream_targets SET revision=revision+1,updated_at=now() WHERE target_id=$1 AND deleted_at IS NULL RETURNING revision")
            .bind(id as i64).fetch_optional(&mut *tx).await?;
        let Some(revision) = revision else {
            tx.rollback().await?;
            return Ok(None);
        };
        sqlx::query("UPDATE target_health_state SET auto_disabled=false,auto_disabled_reason=NULL,auto_disabled_at=NULL,auto_disabled_until=NULL,auto_disabled_last_error=NULL,revision=$2,updated_at=now() WHERE target_id=$1")
            .bind(id as i64).bind(revision).execute(&mut *tx).await?;
        sqlx::query("UPDATE accounts SET revision=$2,updated_at=now() WHERE id=$1")
            .bind(id as i64)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
        let account = load_normalized_account_in_tx(&mut tx, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("账号关系健康状态缺失"))?;
        tx.commit().await?;
        Ok(Some(if mask_secrets {
            account.masked_for_admin_response()
        } else {
            account
        }))
    }

    #[cfg(test)]
    pub async fn auto_disable_account(
        &self,
        id: u64,
        reason: &str,
        last_error: &str,
        duration_secs: u64,
    ) -> anyhow::Result<()> {
        let Some(pool) = self.get_account(id, true).await? else {
            return Ok(());
        };
        let _ = self
            .auto_disable_account_if_unchanged(id, pool.revision, reason, last_error, duration_secs)
            .await?;
        Ok(())
    }

    pub async fn auto_disable_account_if_unchanged(
        &self,
        id: u64,
        expected_revision: u64,
        reason: &str,
        last_error: &str,
        duration_secs: u64,
    ) -> anyhow::Result<bool> {
        let until = if duration_secs == 0 {
            None
        } else {
            Some(
                Utc::now()
                    + chrono::Duration::seconds(i64::try_from(duration_secs).unwrap_or(i64::MAX)),
            )
        };
        let mut tx = self.pool.begin().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE id=$1 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(i64::try_from(id)?)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        let revision: Option<i64>=sqlx::query_scalar(
            "UPDATE upstream_targets SET revision=revision+1,updated_at=now() WHERE target_id=$1 AND revision=$2 AND deleted_at IS NULL AND (NOT EXISTS (SELECT 1 FROM target_health_state h WHERE h.target_id=$1 AND h.auto_disabled=true AND (h.auto_disabled_until IS NULL OR h.auto_disabled_until>now()))) RETURNING revision"
        ).bind(i64::try_from(id)?).bind(i64::try_from(expected_revision)?)
            .fetch_optional(&mut *tx).await?;
        if let Some(revision) = revision {
            let updated=sqlx::query("UPDATE target_health_state SET auto_disabled=true,auto_disabled_reason=$2,auto_disabled_at=now(),auto_disabled_until=$3,auto_disabled_last_error=$4,revision=$5,updated_at=now() WHERE target_id=$1")
                .bind(id as i64).bind(reason).bind(until).bind(last_error).bind(revision)
                .execute(&mut *tx).await?;
            anyhow::ensure!(updated.rows_affected() == 1, "账号关系健康状态缺失");
            sqlx::query("UPDATE accounts SET revision=$2,updated_at=now() WHERE id=$1")
                .bind(id as i64)
                .bind(revision)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(revision.is_some())
    }
}

pub(super) fn normalize_new_account(
    mut request: CreateAccountRequest,
) -> anyhow::Result<CreateAccountRequest> {
    anyhow::ensure!(!request.api_key.trim().is_empty(), "api_key 不能为空");
    request.name = request.name.trim().to_owned();
    request.base_url = request.base_url.trim().trim_end_matches('/').to_owned();
    validate_account_input(
        &request.name,
        &request.base_url,
        request.max_concurrent_requests,
    )?;
    crate::accounts::platform_rules::validate(
        request.platform,
        request.auth_type,
        request.header_profile,
        request.append_beta_query,
    )?;
    crate::accounts::validate_account_fields(
        request.proxy_url.as_deref(),
        request.cost_multiplier,
        &request.overrides,
    )?;
    validate_account_route_rules(&request.route_rules)?;
    request.header_overrides = normalize_account_header_overrides(request.header_overrides)?;
    request.model_mapping_rules =
        normalize_account_model_mapping_rules(request.model_mapping_rules);
    request.supported_models = crate::models::support::normalize_supported_models_for_platform(
        request.platform,
        request.supported_models,
    );
    request.route_rules = normalize_route_rules(&request.route_rules);
    Ok(request)
}

pub(super) fn account_eligibility_from_row(row: &PgRow) -> anyhow::Result<AccountEligibility> {
    let platform = decode_account_platform(&row.try_get::<String, _>("platform")?)?;
    let revision: i64 = row.try_get("revision")?;
    if revision <= 0 {
        anyhow::bail!("revision 必须为正数");
    }
    let base_url: String = row.try_get("base_url")?;
    let parsed_base_url =
        url::Url::parse(base_url.trim()).map_err(|_| anyhow::anyhow!("base_url 不是有效 URL"))?;
    if !matches!(parsed_base_url.scheme(), "http" | "https") {
        anyhow::bail!("base_url scheme 必须是 http 或 https");
    }
    if parsed_base_url.host_str().is_none() {
        anyhow::bail!("base_url 必须包含 host");
    }
    if !row.try_get::<bool, _>("api_key_present")? {
        anyhow::bail!("api_key 不能为空");
    }
    let auth_type: String = row.try_get("auth_type")?;
    AccountAuthType::parse_known(&auth_type).ok_or_else(|| anyhow::anyhow!("auth_type 值无效"))?;
    let max_concurrent_requests: i32 = row.try_get("max_concurrent_requests")?;
    if max_concurrent_requests <= 0 {
        anyhow::bail!("max_concurrent_requests 必须为正数");
    }
    let _raw_usage_source = RawUsageSource::parse(&row.try_get::<String, _>("raw_usage_source")?)?;
    let usage_projection_mode: String = row.try_get("usage_projection_mode")?;
    UsageProjectionMode::parse_known(&usage_projection_mode)
        .ok_or_else(|| anyhow::anyhow!("usage_projection_mode 值无效"))?;
    let stream_response_mode: Option<String> = row.try_get("stream_response_mode")?;
    if stream_response_mode
        .as_deref()
        .is_some_and(|value| StreamResponseMode::parse_known(value).is_none())
    {
        anyhow::bail!("stream_response_mode 值无效");
    }
    let auto_disable_policy: String = row.try_get("auto_disable_policy")?;
    AutoDisablePolicy::parse_known(&auto_disable_policy)
        .ok_or_else(|| anyhow::anyhow!("auto_disable_policy 值无效"))?;
    let pre_output_stream_retry_mode: String = row.try_get("pre_output_stream_retry_mode")?;
    StreamRetryMode::parse_known(&pre_output_stream_retry_mode)
        .ok_or_else(|| anyhow::anyhow!("pre_output_stream_retry_mode 值无效"))?;
    let header_profile: String = row.try_get("header_profile")?;
    AccountHeaderProfile::parse_known(&header_profile)
        .ok_or_else(|| anyhow::anyhow!("header_profile 值无效"))?;
    crate::accounts::platform_rules::validate(
        platform,
        AccountAuthType::parse_known(&auth_type)
            .ok_or_else(|| anyhow::anyhow!("auth_type 值无效"))?,
        AccountHeaderProfile::parse_known(&header_profile)
            .ok_or_else(|| anyhow::anyhow!("header_profile 值无效"))?,
        row.try_get::<bool, _>("append_beta_query")?,
    )?;
    let header_overrides_value: serde_json::Value = row
        .try_get("header_overrides")
        .map_err(|_| anyhow::anyhow!("header_overrides 字段类型无效"))?;
    let header_overrides =
        serde_json::from_value::<HashMap<String, String>>(header_overrides_value)
            .map_err(|_| anyhow::anyhow!("header_overrides 必须是对象"))?;
    normalize_account_header_overrides(header_overrides)?;
    let wire_profile: String = row.try_get("wire_profile")?;
    AccountWireProfile::parse_known(&wire_profile)
        .ok_or_else(|| anyhow::anyhow!("wire_profile 值无效"))?;
    let tls_profile: String = row.try_get("tls_profile")?;
    AccountTlsProfile::parse_known(&tls_profile)
        .ok_or_else(|| anyhow::anyhow!("tls_profile 值无效"))?;
    let route_mode: String = row.try_get("route_mode")?;
    let route_mode = RouteRuleMode::parse_known(&route_mode)
        .ok_or_else(|| anyhow::anyhow!("route_mode 值无效"))?;
    let route_rules_value: serde_json::Value = row
        .try_get("route_rules")
        .map_err(|_| anyhow::anyhow!("route_rules 字段类型无效"))?;
    let route_rules = decode_account_route_rules(route_rules_value, true)?;
    let model_mapping_mode: String = row.try_get("model_mapping_mode")?;
    ModelMappingMode::parse_known(&model_mapping_mode)
        .ok_or_else(|| anyhow::anyhow!("model_mapping_mode 值无效"))?;
    let model_mapping_require_match = row.try_get::<bool, _>("model_mapping_require_match")?;
    let model_mapping_rules_value: serde_json::Value = row.try_get("model_mapping_rules")?;
    let model_mapping_rules =
        serde_json::from_value::<Vec<ModelMappingRule>>(model_mapping_rules_value)
            .map_err(|_| anyhow::anyhow!("model_mapping_rules 必须是有效规则数组"))?;
    if model_mapping_rules
        .iter()
        .any(|rule| rule.source.trim().is_empty() || rule.target.trim().is_empty())
    {
        anyhow::bail!("model_mapping_rules 不能包含空 source/target");
    }
    let supported_models_value: serde_json::Value = row
        .try_get("supported_models")
        .map_err(|_| anyhow::anyhow!("supported_models 字段类型无效"))?;
    let supported_models = serde_json::from_value::<Vec<String>>(supported_models_value)
        .map_err(|_| anyhow::anyhow!("supported_models 必须是字符串数组"))?;
    if supported_models.iter().any(|model| model.trim().is_empty()) {
        anyhow::bail!("supported_models 不能包含空模型名");
    }
    Ok(AccountEligibility {
        platform,
        id: row.try_get::<i64, _>("id")?.max(0) as u64,
        enabled: row.try_get("enabled")?,
        auto_disabled: row.try_get("auto_disabled")?,
        auto_disabled_until: row.try_get("auto_disabled_until")?,
        model_filter_mode: crate::models::support::ModelFilterMode::parse(
            &row.try_get::<String, _>("model_filter_mode")?,
        )?,
        model_mapping_mode: ModelMappingMode::parse_known(
            &row.try_get::<String, _>("model_mapping_mode")?,
        )
        .ok_or_else(|| anyhow::anyhow!("invalid model mapping mode"))?,
        model_mapping_require_match,
        model_mapping_rules: Arc::new(model_mapping_rules),
        supported_models: Arc::new(supported_models),
        route_mode,
        route_rules: Arc::new(route_rules),
    })
}

pub(super) fn decode_account_platform(value: &str) -> anyhow::Result<Platform> {
    Platform::parse(value).ok_or_else(|| anyhow::anyhow!("platform 值无效"))
}

pub(super) fn decode_account_route_rules(
    value: serde_json::Value,
    strict_dispatch: bool,
) -> anyhow::Result<Vec<String>> {
    let rules = if strict_dispatch {
        serde_json::from_value::<Vec<String>>(value)
            .map_err(|_| anyhow::anyhow!("route_rules 必须是字符串数组"))?
    } else {
        serde_json::from_value::<Vec<String>>(value).unwrap_or_default()
    };
    validate_account_route_rules(&rules)?;
    Ok(normalize_route_rules(&rules))
}

pub(super) fn validate_account_route_rules(rules: &[String]) -> anyhow::Result<()> {
    if rules.len() > 200 {
        anyhow::bail!("route_rules 不能超过 200 条");
    }
    if rules.iter().any(|rule| rule.len() > 256) {
        anyhow::bail!("route_rules 单条长度不能超过 256");
    }
    Ok(())
}

pub(super) fn account_from_row(row: PgRow, mask_secrets: bool) -> anyhow::Result<Account> {
    account_from_row_with_policy(row, mask_secrets, false)
}

pub(super) fn account_from_row_with_policy(
    row: PgRow,
    mask_secrets: bool,
    strict_dispatch: bool,
) -> anyhow::Result<Account> {
    let platform = decode_account_platform(&row.try_get::<String, _>("platform")?)?;
    let id: i64 = row.try_get("id")?;
    let revision: i64 = row.try_get("revision")?;
    let api_key: String = row.try_get("api_key")?;
    let auth_type: String = row.try_get("auth_type")?;
    let raw_usage_source = RawUsageSource::parse(&row.try_get::<String, _>("raw_usage_source")?)?;
    let usage_projection_mode: String = row.try_get("usage_projection_mode")?;
    let stream_response_mode: Option<String> = if strict_dispatch {
        row.try_get("stream_response_mode")?
    } else {
        row.try_get("stream_response_mode").unwrap_or(None)
    };
    let auto_disable_policy: String = row.try_get("auto_disable_policy")?;
    let pre_output_stream_retry_mode: String = if strict_dispatch {
        row.try_get("pre_output_stream_retry_mode")?
    } else {
        row.try_get("pre_output_stream_retry_mode")
            .unwrap_or_else(|_| "inherit".to_string())
    };
    let header_profile: String = if strict_dispatch {
        row.try_get("header_profile")?
    } else {
        row.try_get("header_profile")
            .unwrap_or_else(|_| "generic".to_string())
    };
    let append_beta_query: bool = if strict_dispatch {
        row.try_get("append_beta_query")?
    } else {
        row.try_get("append_beta_query").unwrap_or(false)
    };
    let header_overrides_value: serde_json::Value = if strict_dispatch {
        row.try_get("header_overrides")?
    } else {
        row.try_get("header_overrides")
            .unwrap_or_else(|_| serde_json::Value::Object(Default::default()))
    };
    let header_overrides = if strict_dispatch {
        let overrides = serde_json::from_value::<HashMap<String, String>>(header_overrides_value)
            .map_err(|_| anyhow::anyhow!("header_overrides 必须是对象"))?;
        normalize_account_header_overrides(overrides)?
    } else {
        serde_json::from_value::<HashMap<String, String>>(header_overrides_value)
            .ok()
            .and_then(|overrides| normalize_account_header_overrides(overrides).ok())
            .unwrap_or_default()
    };
    let wire_profile: String = if strict_dispatch {
        row.try_get("wire_profile")?
    } else {
        row.try_get("wire_profile")
            .unwrap_or_else(|_| "default".to_string())
    };
    let tls_profile: String = if strict_dispatch {
        row.try_get("tls_profile")?
    } else {
        row.try_get("tls_profile")
            .unwrap_or_else(|_| "default".to_string())
    };
    let route_mode: String = if strict_dispatch {
        row.try_get("route_mode")?
    } else {
        row.try_get("route_mode")
            .unwrap_or_else(|_| "allow_all".to_string())
    };
    let route_rules_value: serde_json::Value = if strict_dispatch {
        row.try_get("route_rules")?
    } else {
        row.try_get("route_rules")
            .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()))
    };
    let route_rules = decode_account_route_rules(route_rules_value, strict_dispatch)?;
    let max_concurrent_requests: i32 = row.try_get("max_concurrent_requests")?;
    let model_mapping_mode: String = row.try_get("model_mapping_mode")?;
    let model_mapping_rules_value: serde_json::Value = row.try_get("model_mapping_rules")?;
    let model_mapping_rules = if strict_dispatch {
        let rules = serde_json::from_value::<Vec<ModelMappingRule>>(model_mapping_rules_value)
            .map_err(|_| anyhow::anyhow!("model_mapping_rules 必须是有效规则数组"))?;
        if rules
            .iter()
            .any(|rule| rule.source.trim().is_empty() || rule.target.trim().is_empty())
        {
            anyhow::bail!("model_mapping_rules 不能包含空 source/target");
        }
        rules
    } else {
        serde_json::from_value::<Vec<ModelMappingRule>>(model_mapping_rules_value)
            .unwrap_or_default()
    };
    let supported_models_value: serde_json::Value = if strict_dispatch {
        row.try_get("supported_models")?
    } else {
        row.try_get("supported_models")
            .unwrap_or_else(|_| serde_json::Value::Array(Vec::new()))
    };
    let supported_models = crate::models::support::normalize_supported_models_for_platform(
        platform,
        if strict_dispatch {
            let models = serde_json::from_value::<Vec<String>>(supported_models_value)
                .map_err(|_| anyhow::anyhow!("supported_models 必须是字符串数组"))?;
            if models.iter().any(|model| model.trim().is_empty()) {
                anyhow::bail!("supported_models 不能包含空模型名");
            }
            models
        } else {
            serde_json::from_value::<Vec<String>>(supported_models_value).unwrap_or_default()
        },
    );

    let auth_type = if strict_dispatch {
        AccountAuthType::parse_known(&auth_type)
            .ok_or_else(|| anyhow::anyhow!("auth_type 值无效"))?
    } else {
        AccountAuthType::parse(&auth_type)
    };
    let usage_projection_mode = if strict_dispatch {
        UsageProjectionMode::parse_known(&usage_projection_mode)
            .ok_or_else(|| anyhow::anyhow!("usage_projection_mode 值无效"))?
    } else {
        UsageProjectionMode::parse(&usage_projection_mode)
    };
    let stream_response_mode = match stream_response_mode.as_deref() {
        Some(value) if strict_dispatch => Some(
            StreamResponseMode::parse_known(value)
                .ok_or_else(|| anyhow::anyhow!("stream_response_mode 值无效"))?,
        ),
        Some(value) => Some(StreamResponseMode::parse(value)),
        None => None,
    };
    let auto_disable_policy = if strict_dispatch {
        AutoDisablePolicy::parse_known(&auto_disable_policy)
            .ok_or_else(|| anyhow::anyhow!("auto_disable_policy 值无效"))?
    } else {
        AutoDisablePolicy::parse(&auto_disable_policy)
    };
    let pre_output_stream_retry_mode = if strict_dispatch {
        StreamRetryMode::parse_known(&pre_output_stream_retry_mode)
            .ok_or_else(|| anyhow::anyhow!("pre_output_stream_retry_mode 值无效"))?
    } else {
        StreamRetryMode::parse(&pre_output_stream_retry_mode)
    };
    let header_profile = if strict_dispatch {
        AccountHeaderProfile::parse_known(&header_profile)
            .ok_or_else(|| anyhow::anyhow!("header_profile 值无效"))?
    } else {
        AccountHeaderProfile::parse(&header_profile)
    };
    let wire_profile = if strict_dispatch {
        AccountWireProfile::parse_known(&wire_profile)
            .ok_or_else(|| anyhow::anyhow!("wire_profile 值无效"))?
    } else {
        AccountWireProfile::parse(&wire_profile)
    };
    let tls_profile = if strict_dispatch {
        AccountTlsProfile::parse_known(&tls_profile)
            .ok_or_else(|| anyhow::anyhow!("tls_profile 值无效"))?
    } else {
        AccountTlsProfile::parse(&tls_profile)
    };
    let route_mode = if strict_dispatch {
        RouteRuleMode::parse_known(&route_mode)
            .ok_or_else(|| anyhow::anyhow!("route_mode 值无效"))?
    } else {
        RouteRuleMode::parse(&route_mode)
    };
    let model_mapping_mode = if strict_dispatch {
        ModelMappingMode::parse_known(&model_mapping_mode)
            .ok_or_else(|| anyhow::anyhow!("model_mapping_mode 值无效"))?
    } else {
        ModelMappingMode::parse(&model_mapping_mode)
    };
    let model_mapping_require_match = if strict_dispatch {
        row.try_get("model_mapping_require_match")?
    } else {
        row.try_get("model_mapping_require_match").unwrap_or(false)
    };
    if strict_dispatch {
        if id <= 0 {
            anyhow::bail!("id 必须为正数");
        }
        if revision <= 0 {
            anyhow::bail!("revision 必须为正数");
        }
        if max_concurrent_requests <= 0 {
            anyhow::bail!("max_concurrent_requests 必须为正数");
        }
        if api_key.trim().is_empty() {
            anyhow::bail!("api_key 不能为空");
        }
        let base_url: String = row.try_get("base_url")?;
        let parsed_base_url = url::Url::parse(base_url.trim())
            .map_err(|_| anyhow::anyhow!("base_url 不是有效 URL"))?;
        if !matches!(parsed_base_url.scheme(), "http" | "https") {
            anyhow::bail!("base_url scheme 必须是 http 或 https");
        }
        if parsed_base_url.host_str().is_none() {
            anyhow::bail!("base_url 必须包含 host");
        }
    }
    let proxy_url: Option<String> = row.try_get("proxy_url")?;
    let cost_multiplier: f64 = row.try_get("cost_multiplier")?;
    let overrides = super::account_storage::decode_legacy_overrides(row.try_get("overrides")?)?;
    if strict_dispatch {
        crate::accounts::platform_rules::validate(
            platform,
            auth_type,
            header_profile,
            append_beta_query,
        )?;
        crate::accounts::validate_account_fields(
            proxy_url.as_deref(),
            cost_multiplier,
            &overrides,
        )?;
    }
    Ok(Account {
        platform,
        tags: row.try_get("tags")?,
        proxy_url,
        cost_multiplier,
        overrides,
        id: id.max(0) as u64,
        revision: revision.max(1) as u64,
        name: row.try_get("name")?,
        base_url: row.try_get("base_url")?,
        api_key: (!mask_secrets).then_some(api_key.clone()),
        masked_api_key: Some(mask_account_key(&api_key)),
        auth_type,
        header_profile,
        append_beta_query,
        header_overrides,
        wire_profile,
        tls_profile,
        enabled: row.try_get("enabled")?,
        priority: row.try_get("priority")?,
        max_concurrent_requests: max_concurrent_requests.max(1) as u32,
        usage_projection_mode,
        raw_usage_source,
        stream_response_mode,
        auto_disable_policy,
        pre_output_stream_retry_mode,
        auto_disabled: row.try_get("auto_disabled")?,
        auto_disabled_reason: row.try_get("auto_disabled_reason")?,
        auto_disabled_at: row.try_get("auto_disabled_at")?,
        auto_disabled_until: row.try_get("auto_disabled_until")?,
        auto_disabled_last_error: row.try_get("auto_disabled_last_error")?,
        model_mapping_mode,
        model_mapping_require_match,
        model_mapping_rules: normalize_account_model_mapping_rules(model_mapping_rules),
        model_filter_mode: crate::models::support::ModelFilterMode::parse(
            &row.try_get::<String, _>("model_filter_mode")?,
        )?,
        supported_models,
        route_mode,
        route_rules,
        notes: row.try_get("notes")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(super) fn validate_account_input(
    name: &str,
    base_url: &str,
    max_concurrent_requests: u32,
) -> anyhow::Result<()> {
    if name.trim().is_empty() {
        anyhow::bail!("账号名称不能为空");
    }
    if base_url.trim().is_empty() {
        anyhow::bail!("账号 baseUrl 不能为空");
    }
    let parsed = url::Url::parse(base_url.trim())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        anyhow::bail!("账号 baseUrl 只支持 http/https");
    }
    if max_concurrent_requests == 0 {
        anyhow::bail!("账号 maxConcurrentRequests 必须大于 0");
    }
    Ok(())
}

pub(super) fn usize_to_i64(value: usize) -> i64 {
    value.min(i64::MAX as usize) as i64
}

pub(super) fn u64_to_i64(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

pub(super) fn usage_status_value(status: UsageRecordStatus) -> &'static str {
    match status {
        UsageRecordStatus::Success => "success",
        UsageRecordStatus::Error => "error",
        UsageRecordStatus::StreamError => "stream_error",
        UsageRecordStatus::UpstreamTimeout => "upstream_timeout",
        UsageRecordStatus::ClientDropped => "client_dropped",
    }
}

pub(super) fn usage_source_value(source: crate::usage::UsageSource) -> &'static str {
    match source {
        crate::usage::UsageSource::UpstreamMetadata => "upstream_metadata",
        crate::usage::UsageSource::LocalPromptCache => "local_prompt_cache",
        crate::usage::UsageSource::ContextEstimate => "context_estimate",
        crate::usage::UsageSource::RequestEstimate => "request_estimate",
        crate::usage::UsageSource::None => "none",
    }
}

pub(super) fn usage_route_kind_value(route_kind: UsageRouteKind) -> &'static str {
    match route_kind {
        UsageRouteKind::Account => "account",
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn account_platform_decode_rejects_unknown_or_noncanonical_values() {
        assert_eq!(decode_account_platform("claude").unwrap(), Platform::Claude);
        assert_eq!(decode_account_platform("gemini").unwrap(), Platform::Gemini);
        for invalid in ["", "openai", "Claude", " claude", "claude "] {
            assert!(decode_account_platform(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn legacy_account_json_defaults_platform_and_preserves_admin_serialization() {
        let legacy = serde_json::json!({
            "id": 1,
            "name": "legacy-account",
            "baseUrl": "https://example.com",
            "authType": "bearer",
            "enabled": true,
            "priority": 100,
            "maxConcurrentRequests": 10,
            "usageProjectionMode": "pass_through",
            "autoDisablePolicy": "inherit",
            "autoDisabled": false,
            "createdAt": "2026-12-03T00:00:00Z",
            "updatedAt": "2026-12-03T00:00:00Z"
        });
        let account: Account = serde_json::from_value(legacy).unwrap();
        assert_eq!(account.platform, Platform::Claude);
        assert_eq!(
            crate::accounts::account_eligibility_from_pool(&account).platform,
            account.platform
        );
        assert_eq!(
            serde_json::to_value(account.masked_for_admin_response()).unwrap()["platform"],
            "claude"
        );
        let mut unknown = serde_json::to_value(account).unwrap();
        unknown["platform"] = serde_json::json!("openai");
        assert!(serde_json::from_value::<Account>(unknown).is_err());
    }

    #[test]
    fn account_requests_apply_platform_defaults_and_reject_invalid_platforms() {
        for (platform, expected_auth) in [
            ("claude", AccountAuthType::Bearer),
            ("gemini", AccountAuthType::XGoogApiKey),
        ] {
            let value = serde_json::json!({"name":"platform-aware", "baseUrl":"https://example.com", "apiKey":"test-key", "platform":platform});
            let create: CreateAccountRequest = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(create.name, "platform-aware");
            assert_eq!(create.auth_type, expected_auth);
            assert_eq!(create.platform.as_str(), platform);
            let mut explicit = value;
            explicit["authType"] = serde_json::json!("bearer");
            assert_eq!(
                serde_json::from_value::<CreateAccountRequest>(explicit)
                    .unwrap()
                    .auth_type,
                AccountAuthType::Bearer
            );
            let update: UpdateAccountRequest = serde_json::from_value(
                serde_json::json!({"name":"platform-update","platform":platform}),
            )
            .unwrap();
            assert_eq!(update.name.as_deref(), Some("platform-update"));
            assert_eq!(update.platform.unwrap().as_str(), platform);
        }
        assert!(serde_json::from_value::<CreateAccountRequest>(serde_json::json!({"name":"bad-auth","baseUrl":"https://example.com","apiKey":"test-key","authType":null})).is_err());
        for invalid in [
            serde_json::json!("openai"),
            serde_json::Value::Null,
            serde_json::json!({"x":1}),
        ] {
            assert!(serde_json::from_value::<CreateAccountRequest>(serde_json::json!({"name":"bad","baseUrl":"https://example.com","apiKey":"test-key","platform":invalid})).is_err());
        }
    }
}
