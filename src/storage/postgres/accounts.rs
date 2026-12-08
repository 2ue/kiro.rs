#[allow(unused_imports)]
use super::*;

pub(super) const ACCOUNT_SELECT_SQL: &str = r#"
SELECT id, platform, name, base_url, api_key, auth_type, enabled, priority,
       max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
       auto_disable_policy, pre_output_stream_retry_mode,
       header_profile, append_beta_query, header_overrides,
       wire_profile, tls_profile,
       auto_disabled, auto_disabled_reason, auto_disabled_at,
       auto_disabled_until, auto_disabled_last_error,
       normalize_model_version_dots, model_mapping_mode,
       model_mapping_require_match, model_mapping_rules, supported_models,
       route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
       revision, created_at, updated_at
FROM accounts
WHERE deleted_at IS NULL
ORDER BY priority ASC, id ASC
"#;

impl PostgresStore {
    pub async fn list_accounts(&self, mask_secrets: bool) -> anyhow::Result<Vec<Account>> {
        let rows = sqlx::query(ACCOUNT_SELECT_SQL)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| account_from_row(row, mask_secrets))
            .collect()
    }

    /// Loads only rows that can be decoded without compatibility defaults.
    /// A malformed pool is isolated from healthy pools and cannot authorize dispatch.
    pub async fn list_dispatchable_accounts(&self) -> anyhow::Result<Vec<Account>> {
        let rows = sqlx::query(ACCOUNT_SELECT_SQL)
            .fetch_all(&self.pool)
            .await?;
        let mut pools = Vec::with_capacity(rows.len());
        let mut invalid_pool_ids = Vec::new();
        let mut invalid_rows = 0usize;
        for row in rows {
            let pool_id = row.try_get::<i64, _>("id").ok();
            match account_from_row_with_policy(row, false, true) {
                Ok(pool) => pools.push(pool),
                Err(_) => {
                    invalid_rows = invalid_rows.saturating_add(1);
                    if invalid_pool_ids.len() < 16 {
                        invalid_pool_ids.extend(pool_id);
                    }
                }
            }
        }
        if invalid_rows > 0 {
            tracing::debug!(
                invalid_rows,
                invalid_pool_ids = ?invalid_pool_ids,
                "账号持久化配置无法安全解析，调度资格按池 fail closed"
            );
        }
        Ok(pools)
    }

    pub async fn list_account_eligibility(&self) -> anyhow::Result<Vec<AccountEligibility>> {
        let rows = sqlx::query(
            r#"
            SELECT id, platform, revision, enabled, base_url,
                   (btrim(api_key) <> '') AS api_key_present,
                   auth_type, max_concurrent_requests, usage_projection_mode, raw_usage_source,
                   stream_response_mode,
                   auto_disable_policy, pre_output_stream_retry_mode,
                   header_profile, append_beta_query, header_overrides,
                   wire_profile, tls_profile, model_mapping_mode,
                   model_mapping_require_match, model_mapping_rules,
                   auto_disabled, auto_disabled_until, supported_models, model_filter_mode, normalize_model_version_dots,
                   route_mode, route_rules
            FROM accounts
            WHERE deleted_at IS NULL
            ORDER BY priority ASC, id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await?;
        let mut eligibility = Vec::with_capacity(rows.len());
        let mut invalid_pool_ids = Vec::new();
        let mut invalid_reasons = Vec::new();
        let mut invalid_rows = 0usize;
        for row in rows {
            let pool_id = row.try_get::<i64, _>("id").ok();
            match account_eligibility_from_row(&row) {
                Ok(pool) => eligibility.push(pool),
                Err(err) => {
                    invalid_rows = invalid_rows.saturating_add(1);
                    if invalid_pool_ids.len() < 16 {
                        invalid_pool_ids.extend(pool_id);
                    }
                    if invalid_reasons.len() < 4 {
                        invalid_reasons.push(err.to_string());
                    }
                }
            }
        }
        if invalid_rows > 0 {
            tracing::warn!(
                invalid_rows,
                invalid_pool_ids = ?invalid_pool_ids,
                invalid_reasons = ?invalid_reasons,
                "账号静态资格配置无法安全解析，按池 fail closed"
            );
        }
        Ok(eligibility)
    }

    pub async fn get_account(
        &self,
        id: u64,
        mask_secrets: bool,
    ) -> anyhow::Result<Option<Account>> {
        let row = sqlx::query(
            r#"
            SELECT id, platform, name, base_url, api_key, auth_type, enabled, priority,
                   max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                   auto_disable_policy, pre_output_stream_retry_mode,
                   header_profile, append_beta_query, header_overrides,
                   wire_profile, tls_profile,
                   auto_disabled, auto_disabled_reason, auto_disabled_at,
                   auto_disabled_until, auto_disabled_last_error,
                   normalize_model_version_dots, model_mapping_mode,
                   model_mapping_require_match, model_mapping_rules, supported_models,
                   route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                   revision, created_at, updated_at
            FROM accounts
            WHERE id = $1 AND deleted_at IS NULL
            "#,
        )
        .bind(id as i64)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| account_from_row(row, mask_secrets))
            .transpose()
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
                FROM accounts
                WHERE id = $1
                  AND revision = $2
                  AND deleted_at IS NULL
                  AND enabled = true
                  AND (
                      auto_disabled = false
                      OR (auto_disabled_until IS NOT NULL AND auto_disabled_until <= now())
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
        crate::accounts::platform_rules::validate(
            request.platform,
            request.auth_type,
            request.header_profile,
            request.append_beta_query,
        )?;
        validate_account_input(
            &request.name,
            &request.base_url,
            request.max_concurrent_requests,
        )?;
        crate::accounts::validate_account_fields(
            request.proxy_url.as_deref(),
            request.cost_multiplier,
            &request.overrides,
        )?;
        let model_mapping_rules =
            normalize_account_model_mapping_rules(request.model_mapping_rules);
        let model_mapping_rules_value = serde_json::to_value(&model_mapping_rules)?;
        let supported_models = crate::models::support::normalize_supported_models_for_platform(
            request.platform,
            request.supported_models,
        );
        let supported_models_value = serde_json::to_value(&supported_models)?;
        validate_account_route_rules(&request.route_rules)?;
        let route_rules = normalize_route_rules(&request.route_rules);
        let route_rules_value = serde_json::to_value(&route_rules)?;
        let header_overrides = normalize_account_header_overrides(request.header_overrides)?;
        let header_overrides_value = serde_json::to_value(&header_overrides)?;
        let row = sqlx::query(
            r#"
            INSERT INTO accounts (
                name, base_url, api_key, auth_type, enabled, priority,
                max_concurrent_requests, usage_projection_mode, stream_response_mode,
                auto_disable_policy, pre_output_stream_retry_mode,
                header_profile, append_beta_query, header_overrides,
                wire_profile, tls_profile,
                normalize_model_version_dots, model_mapping_mode,
                model_mapping_require_match, model_mapping_rules, supported_models,
                route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides, raw_usage_source, model_filter_mode, platform, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, now())
            RETURNING id, platform, name, base_url, api_key, auth_type, enabled, priority,
                      max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                      auto_disable_policy, pre_output_stream_retry_mode,
                      header_profile, append_beta_query, header_overrides,
                      wire_profile, tls_profile,
                      auto_disabled, auto_disabled_reason, auto_disabled_at,
                      auto_disabled_until, auto_disabled_last_error,
                      normalize_model_version_dots, model_mapping_mode,
                      model_mapping_require_match, model_mapping_rules, supported_models,
                      route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                      revision, created_at, updated_at
            "#,
        )
        .bind(request.name.trim())
        .bind(request.base_url.trim().trim_end_matches('/'))
        .bind(request.api_key.trim())
        .bind(request.auth_type.as_str())
        .bind(request.enabled)
        .bind(request.priority)
        .bind(request.max_concurrent_requests as i32)
        .bind(request.usage_projection_mode.as_str())
        .bind(request.stream_response_mode.map(|mode| mode.as_str()))
        .bind(request.auto_disable_policy.as_str())
        .bind(request.pre_output_stream_retry_mode.as_str())
        .bind(request.header_profile.as_str())
        .bind(request.append_beta_query)
        .bind(header_overrides_value)
        .bind(request.wire_profile.as_str())
        .bind(request.tls_profile.as_str())
        .bind(false)
        .bind(request.model_mapping_mode.as_str())
        .bind(request.model_mapping_require_match)
        .bind(model_mapping_rules_value)
        .bind(supported_models_value)
        .bind(request.route_mode.as_str())
        .bind(route_rules_value)
        .bind(request.notes.map(|notes| notes.trim().to_string()))
        .bind(&request.tags)
        .bind(request.proxy_url.as_deref().filter(|url| !url.trim().is_empty()))
        .bind(request.cost_multiplier)
        .bind(serde_json::to_value(&request.overrides)?)
        .bind(request.raw_usage_source.as_str())
        .bind(request.model_filter_mode.as_str())
        .bind(request.platform.as_str())
        .fetch_one(&self.pool)
        .await?;
        account_from_row(row, mask_secrets)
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
        let Some(current) = self.get_account(id, false).await? else {
            return Ok(None);
        };
        anyhow::ensure!(
            request
                .platform
                .is_none_or(|platform| platform == current.platform),
            "账号平台创建后不可修改"
        );
        let name = request.name.unwrap_or(current.name).trim().to_string();
        let base_url = request
            .base_url
            .unwrap_or(current.base_url)
            .trim()
            .trim_end_matches('/')
            .to_string();
        let api_key = request
            .api_key
            .filter(|value| !value.trim().is_empty())
            .or(current.api_key)
            .unwrap_or_default();
        let auth_type = request.auth_type.unwrap_or(current.auth_type);
        let enabled = request.enabled.unwrap_or(current.enabled);
        let priority = request.priority.unwrap_or(current.priority);
        let max_concurrent_requests = request
            .max_concurrent_requests
            .unwrap_or(current.max_concurrent_requests);
        let usage_projection_mode = request
            .usage_projection_mode
            .unwrap_or(current.usage_projection_mode);
        let raw_usage_source = request.raw_usage_source.unwrap_or(current.raw_usage_source);
        let model_filter_mode = request
            .model_filter_mode
            .unwrap_or(current.model_filter_mode);
        let stream_response_mode = request
            .stream_response_mode
            .unwrap_or(current.stream_response_mode);
        let auto_disable_policy = request
            .auto_disable_policy
            .unwrap_or(current.auto_disable_policy);
        let pre_output_stream_retry_mode = request
            .pre_output_stream_retry_mode
            .unwrap_or(current.pre_output_stream_retry_mode);
        let header_profile = request.header_profile.unwrap_or(current.header_profile);
        let append_beta_query = request
            .append_beta_query
            .unwrap_or(current.append_beta_query);
        let header_overrides = request
            .header_overrides
            .map(normalize_account_header_overrides)
            .transpose()?
            .unwrap_or(current.header_overrides);
        let header_overrides_value = serde_json::to_value(&header_overrides)?;
        let wire_profile = request.wire_profile.unwrap_or(current.wire_profile);
        let tls_profile = request.tls_profile.unwrap_or(current.tls_profile);
        let model_mapping_mode = request
            .model_mapping_mode
            .unwrap_or(current.model_mapping_mode);
        let model_mapping_require_match = request
            .model_mapping_require_match
            .unwrap_or(current.model_mapping_require_match);
        let model_mapping_rules = request
            .model_mapping_rules
            .map(normalize_account_model_mapping_rules)
            .unwrap_or(current.model_mapping_rules);
        let model_mapping_rules_value = serde_json::to_value(&model_mapping_rules)?;
        let supported_models = request
            .supported_models
            .map(|models| {
                crate::models::support::normalize_supported_models_for_platform(
                    current.platform,
                    models,
                )
            })
            .unwrap_or(current.supported_models);
        let supported_models_value = serde_json::to_value(&supported_models)?;
        let route_mode = request.route_mode.unwrap_or(current.route_mode);
        let route_rules = request
            .route_rules
            .map(|rules| {
                validate_account_route_rules(&rules)?;
                Ok::<_, anyhow::Error>(normalize_route_rules(&rules))
            })
            .transpose()?
            .unwrap_or(current.route_rules);
        let route_rules_value = serde_json::to_value(&route_rules)?;
        let notes = request.notes.or(current.notes);
        let tags = request.tags.unwrap_or(current.tags);
        let proxy_url = request
            .proxy_url
            .unwrap_or(current.proxy_url)
            .filter(|url| !url.trim().is_empty());
        let cost_multiplier = request.cost_multiplier.unwrap_or(current.cost_multiplier);
        let overrides = request.overrides.unwrap_or(current.overrides);
        crate::accounts::validate_account_fields(
            proxy_url.as_deref(),
            cost_multiplier,
            &overrides,
        )?;
        crate::accounts::platform_rules::validate(
            current.platform,
            auth_type,
            header_profile,
            append_beta_query,
        )?;
        validate_account_input(&name, &base_url, max_concurrent_requests)?;
        let row = sqlx::query(
            r#"
            UPDATE accounts
            SET name = $2,
                base_url = $3,
                api_key = $4,
                auth_type = $5,
                enabled = $6,
                priority = $7,
                max_concurrent_requests = $8,
                usage_projection_mode = $9,
                stream_response_mode = $10,
                auto_disable_policy = $11,
                pre_output_stream_retry_mode = $12,
                header_profile = $13,
                append_beta_query = $14,
                header_overrides = $15,
                wire_profile = $16,
                tls_profile = $17,
                normalize_model_version_dots = $18,
                model_mapping_mode = $19,
                model_mapping_require_match = $20,
                model_mapping_rules = $21,
                supported_models = $22,
                route_mode = $23,
                route_rules = $24,
                notes = $25,
                tags = $26, proxy_url = $27, cost_multiplier = $28, overrides = $29,
                raw_usage_source = $30,
                model_filter_mode = $31,
                revision = revision + 1,
                updated_at = now()
            WHERE id = $1 AND deleted_at IS NULL
            RETURNING id, platform, name, base_url, api_key, auth_type, enabled, priority,
                      max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                      auto_disable_policy, pre_output_stream_retry_mode,
                      header_profile, append_beta_query, header_overrides,
                      wire_profile, tls_profile,
                      auto_disabled, auto_disabled_reason, auto_disabled_at,
                      auto_disabled_until, auto_disabled_last_error,
                      normalize_model_version_dots, model_mapping_mode,
                      model_mapping_require_match, model_mapping_rules, supported_models,
                      route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                      revision, created_at, updated_at
            "#,
        )
        .bind(id as i64)
        .bind(name)
        .bind(base_url)
        .bind(api_key.trim())
        .bind(auth_type.as_str())
        .bind(enabled)
        .bind(priority)
        .bind(max_concurrent_requests as i32)
        .bind(usage_projection_mode.as_str())
        .bind(stream_response_mode.map(|mode| mode.as_str()))
        .bind(auto_disable_policy.as_str())
        .bind(pre_output_stream_retry_mode.as_str())
        .bind(header_profile.as_str())
        .bind(append_beta_query)
        .bind(header_overrides_value)
        .bind(wire_profile.as_str())
        .bind(tls_profile.as_str())
        .bind(false)
        .bind(model_mapping_mode.as_str())
        .bind(model_mapping_require_match)
        .bind(model_mapping_rules_value)
        .bind(supported_models_value)
        .bind(route_mode.as_str())
        .bind(route_rules_value)
        .bind(notes)
        .bind(tags)
        .bind(proxy_url)
        .bind(cost_multiplier)
        .bind(serde_json::to_value(&overrides)?)
        .bind(raw_usage_source.as_str())
        .bind(model_filter_mode.as_str())
        .fetch_one(&self.pool)
        .await?;
        Ok(Some(account_from_row(row, mask_secrets)?))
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
        let row = sqlx::query(
            r#"
            UPDATE accounts
            SET enabled = $2,
                revision = revision + 1,
                updated_at = now()
            WHERE id = $1 AND deleted_at IS NULL
            RETURNING id, platform, name, base_url, api_key, auth_type, enabled, priority,
                      max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                      auto_disable_policy, pre_output_stream_retry_mode,
                      header_profile, append_beta_query, header_overrides,
                      wire_profile, tls_profile,
                      auto_disabled, auto_disabled_reason, auto_disabled_at,
                      auto_disabled_until, auto_disabled_last_error,
                      normalize_model_version_dots, model_mapping_mode,
                      model_mapping_require_match, model_mapping_rules, supported_models,
                      route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                      revision, created_at, updated_at
            "#,
        )
        .bind(id as i64)
        .bind(enabled)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| account_from_row(row, mask_secrets))
            .transpose()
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
        let Some(account) = self.get_account(id, false).await? else {
            return Ok(None);
        };
        let supported_models = crate::models::support::normalize_supported_models_for_platform(
            account.platform,
            supported_models,
        );
        let supported_models_value = serde_json::to_value(&supported_models)?;
        let row = sqlx::query(
            r#"
            UPDATE accounts
            SET supported_models = $2,
                revision = revision + 1,
                updated_at = now()
            WHERE id = $1 AND deleted_at IS NULL
            RETURNING id, platform, name, base_url, api_key, auth_type, enabled, priority,
                      max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                      auto_disable_policy, pre_output_stream_retry_mode,
                      header_profile, append_beta_query, header_overrides,
                      wire_profile, tls_profile,
                      auto_disabled, auto_disabled_reason, auto_disabled_at,
                      auto_disabled_until, auto_disabled_last_error,
                      normalize_model_version_dots, model_mapping_mode,
                      model_mapping_require_match, model_mapping_rules, supported_models,
                      route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                      revision, created_at, updated_at
            "#,
        )
        .bind(id as i64)
        .bind(supported_models_value)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| account_from_row(row, mask_secrets))
            .transpose()
    }

    pub async fn soft_delete_account(&self, id: u64) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE accounts SET deleted_at = now(), revision = revision + 1, updated_at = now() WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id as i64)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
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
        let row = sqlx::query(
            r#"
            UPDATE accounts
            SET auto_disabled = false,
                auto_disabled_reason = NULL,
                auto_disabled_at = NULL,
                auto_disabled_until = NULL,
                auto_disabled_last_error = NULL,
                revision = revision + 1,
                updated_at = now()
            WHERE id = $1 AND deleted_at IS NULL
            RETURNING id, platform, name, base_url, api_key, auth_type, enabled, priority,
                      max_concurrent_requests, usage_projection_mode, stream_response_mode, raw_usage_source, model_filter_mode,
                      auto_disable_policy, pre_output_stream_retry_mode,
                      auto_disabled, auto_disabled_reason, auto_disabled_at,
                      auto_disabled_until, auto_disabled_last_error,
                      normalize_model_version_dots, model_mapping_mode,
                      model_mapping_require_match, model_mapping_rules, supported_models,
                      route_mode, route_rules, notes, tags, proxy_url, cost_multiplier, overrides,
                      revision, created_at, updated_at
            "#,
        )
        .bind(id as i64)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| account_from_row(row, mask_secrets))
            .transpose()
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
            Some(Utc::now() + chrono::Duration::seconds(duration_secs as i64))
        };
        let result = sqlx::query(
            r#"
            UPDATE accounts
            SET auto_disabled = true,
                auto_disabled_reason = $2,
                auto_disabled_at = now(),
                auto_disabled_until = $3,
                auto_disabled_last_error = $4,
                revision = revision + 1,
                updated_at = now()
            WHERE id = $1
              AND revision = $5
              AND deleted_at IS NULL
              AND (
                  auto_disabled = false
                  OR (auto_disabled_until IS NOT NULL AND auto_disabled_until <= now())
              )
            "#,
        )
        .bind(id as i64)
        .bind(reason)
        .bind(until)
        .bind(last_error)
        .bind(
            i64::try_from(expected_revision)
                .map_err(|_| anyhow::anyhow!("账号 revision 超出 PgSQL BIGINT 范围"))?,
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }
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

fn decode_account_platform(value: &str) -> anyhow::Result<Platform> {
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
    let overrides = serde_json::from_value(row.try_get("overrides")?)?;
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
