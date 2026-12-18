//! 主行和一对一策略只读一次，关系明细以有序 PostgreSQL 数组返回。
use super::*;
use crate::accounts::AccountOverrides;
use crate::config::ModelMappingRuleKind;
use crate::platform::registry::compat::ModelMinMaxTokensRule;

const SELECT_TARGETS: &str = r#"
SELECT t.target_id AS id, t.adapter_id AS platform, t.name, t.base_url, t.tags, t.notes,
       t.cost_multiplier, t.enabled, t.priority, t.max_concurrent_requests,
       t.revision, t.created_at, t.updated_at,
       (c.target_id IS NOT NULL AND x.target_id IS NOT NULL AND r.target_id IS NOT NULL
        AND m.target_id IS NOT NULL AND u.target_id IS NOT NULL AND rp.target_id IS NOT NULL
        AND hs.target_id IS NOT NULL AND i.target_id IS NOT NULL) AS relations_present,
       CASE WHEN $2 THEN c.secret_value END AS api_key,
       CASE WHEN $4 THEN CASE WHEN length(c.secret_value) <= 10 THEN '***'
            ELSE left(c.secret_value,6)||'...'||right(c.secret_value,4) END ELSE NULL END AS masked_api_key,
       btrim(c.secret_value) <> '' AS api_key_present, c.auth_type,
       x.request_timeout_secs, x.stream_request_timeout_secs, x.stream_idle_timeout_secs,
       x.stream_first_output_timeout_secs, x.header_profile, x.append_beta_query,
       x.wire_profile, x.tls_profile, x.proxy_url,
       r.auto_disable_policy, r.pre_output_stream_retry_mode, r.same_pool_retry_count,
       m.filter_mode, m.mapping_mode, m.mapping_require_match, m.has_token_limits,
       u.usage_projection_mode, u.stream_response_mode, u.raw_usage_source,
       u.cost_floor_enabled, u.cost_floor_margin_percent, u.uplift_percent,
       u.output_uplift_min_tokens, u.output_uplift_percent,
       i.identity_guard, i.strip_antml_namespace, i.flatten_system_prompt, i.seed_identity_prompt,
       i.fill_message_shape, i.normalize_sse_framing, i.substitute_thinking_signature,
       i.degrade_document_blocks, rp.route_mode, hs.auto_disabled, hs.auto_disabled_reason,
       hs.auto_disabled_at, hs.auto_disabled_until, hs.auto_disabled_last_error,
       ARRAY(SELECT ROW(original_name, COALESCE(header_value, '')) FROM target_headers
             WHERE target_id=t.target_id ORDER BY normalized_name) AS headers,
       ARRAY(SELECT ROW(source_model, target_model, enabled, rule_kind, note)
             FROM target_model_mappings WHERE target_id=t.target_id ORDER BY position) AS mappings,
       ARRAY(SELECT pattern FROM target_model_rules
             WHERE target_id=t.target_id AND enabled ORDER BY position) AS models,
       ARRAY(SELECT ROW(source_pattern, min_max_tokens) FROM target_model_token_limits
             WHERE target_id=t.target_id ORDER BY position) AS token_limits,
       ARRAY(SELECT route_pattern FROM target_route_rules
             WHERE target_id=t.target_id AND enabled ORDER BY position) AS routes,
       ARRAY(SELECT ROW(field_name, raw_value) FROM target_legacy_fields
             WHERE target_id=t.target_id AND source_field='overrides'
             ORDER BY field_name) AS legacy_overrides
FROM upstream_targets t
LEFT JOIN target_credentials c USING (target_id)
LEFT JOIN target_transport_settings x USING (target_id)
LEFT JOIN target_retry_settings r USING (target_id)
LEFT JOIN target_model_settings m USING (target_id)
LEFT JOIN target_usage_defaults u USING (target_id)
LEFT JOIN target_route_policies rp USING (target_id)
LEFT JOIN target_health_state hs USING (target_id)
LEFT JOIN target_identity_defaults i USING (target_id)
WHERE ($1::bigint IS NULL OR t.target_id=$1) AND ($3 OR t.deleted_at IS NULL)
ORDER BY t.priority, t.target_id
"#;

pub(super) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    include_deleted: bool,
) -> anyhow::Result<Option<Account>> {
    let row = sqlx::query(SELECT_TARGETS)
        .bind(id)
        .bind(true)
        .bind(include_deleted)
        .bind(true)
        .fetch_optional(&mut **tx)
        .await?;
    row.map(|row| decode(row, true)).transpose()
}

pub(super) async fn list(
    pool: &PgPool,
    include_key: bool,
    strict_dispatch: bool,
    include_masked_key: bool,
) -> anyhow::Result<Vec<Account>> {
    let rows = sqlx::query(SELECT_TARGETS)
        .bind(None::<i64>)
        .bind(include_key)
        .bind(false)
        .bind(include_masked_key)
        .fetch_all(pool)
        .await?;
    let mut accounts = Vec::with_capacity(rows.len());
    let mut invalid_ids = Vec::new();
    for row in rows {
        let id = row.try_get::<i64, _>("id")?;
        match decode(row, strict_dispatch) {
            Ok(account) => accounts.push(account),
            Err(_) if strict_dispatch => invalid_ids.push(id),
            Err(error) => return Err(error.context(format!("账号 {id} 读取失败"))),
        }
    }
    if !invalid_ids.is_empty() {
        tracing::warn!(invalid_count = invalid_ids.len(), ids = ?invalid_ids.iter().take(16).collect::<Vec<_>>(), "跳过无法安全解析的账号");
    }
    Ok(accounts)
}

pub(super) async fn get(pool: &PgPool, id: u64) -> anyhow::Result<Option<Account>> {
    let row = sqlx::query(SELECT_TARGETS)
        .bind(i64::try_from(id)?)
        .bind(true)
        .bind(false)
        .bind(true)
        .fetch_optional(pool)
        .await?;
    row.map(|row| decode(row, false)).transpose()
}

fn decode(row: PgRow, strict: bool) -> anyhow::Result<Account> {
    anyhow::ensure!(
        row.try_get::<bool, _>("relations_present")?,
        "账号关系表记录缺失"
    );
    let platform = decode_account_platform(row.try_get("platform")?)?;
    let key: Option<String> = row.try_get("api_key")?;
    anyhow::ensure!(
        row.try_get::<bool, _>("api_key_present")?,
        "账号凭据不能为空"
    );
    let headers: Vec<(String, String)> = row.try_get("headers")?;
    let models: Vec<String> = row.try_get("models")?;
    anyhow::ensure!(
        models.iter().all(|model| !model.trim().is_empty()),
        "支持模型名称不能为空"
    );
    let account = Account {
        id: u64::try_from(row.try_get::<i64, _>("id")?)?,
        revision: u64::try_from(row.try_get::<i64, _>("revision")?)?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        platform,
        name: row.try_get("name")?,
        base_url: row.try_get("base_url")?,
        tags: row.try_get("tags")?,
        notes: row.try_get("notes")?,
        cost_multiplier: row.try_get("cost_multiplier")?,
        enabled: row.try_get("enabled")?,
        priority: row.try_get("priority")?,
        max_concurrent_requests: u32::try_from(row.try_get::<i32, _>("max_concurrent_requests")?)?,
        masked_api_key: row.try_get("masked_api_key")?,
        api_key: key,
        auth_type: known(&row, "auth_type", AccountAuthType::parse_known)?,
        header_profile: known(&row, "header_profile", AccountHeaderProfile::parse_known)?,
        append_beta_query: row.try_get("append_beta_query")?,
        header_overrides: headers.into_iter().collect(),
        wire_profile: known(&row, "wire_profile", AccountWireProfile::parse_known)?,
        tls_profile: known(&row, "tls_profile", AccountTlsProfile::parse_known)?,
        proxy_url: row.try_get("proxy_url")?,
        auto_disable_policy: known(&row, "auto_disable_policy", AutoDisablePolicy::parse_known)?,
        pre_output_stream_retry_mode: known(
            &row,
            "pre_output_stream_retry_mode",
            StreamRetryMode::parse_known,
        )?,
        model_filter_mode: crate::models::support::ModelFilterMode::parse(
            row.try_get("filter_mode")?,
        )?,
        model_mapping_mode: known(&row, "mapping_mode", ModelMappingMode::parse_known)?,
        model_mapping_require_match: row.try_get("mapping_require_match")?,
        model_mapping_rules: mappings(&row)?,
        supported_models: crate::models::support::normalize_supported_models_for_platform(
            platform, models,
        ),
        usage_projection_mode: known(
            &row,
            "usage_projection_mode",
            UsageProjectionMode::parse_known,
        )?,
        stream_response_mode: row
            .try_get::<Option<&str>, _>("stream_response_mode")?
            .map(|mode| {
                StreamResponseMode::parse_known(mode)
                    .ok_or_else(|| anyhow::anyhow!("stream_response_mode 值无效"))
            })
            .transpose()?,
        raw_usage_source: RawUsageSource::parse(row.try_get("raw_usage_source")?)?,
        route_mode: known(&row, "route_mode", RouteRuleMode::parse_known)?,
        route_rules: normalize_route_rules(&row.try_get::<Vec<String>, _>("routes")?),
        auto_disabled: row.try_get("auto_disabled")?,
        auto_disabled_reason: row.try_get("auto_disabled_reason")?,
        auto_disabled_at: row.try_get("auto_disabled_at")?,
        auto_disabled_until: row.try_get("auto_disabled_until")?,
        auto_disabled_last_error: row.try_get("auto_disabled_last_error")?,
        overrides: overrides(&row)?,
    };
    if strict {
        validate(&account)?;
    }
    Ok(account)
}

fn known<T>(row: &PgRow, field: &str, parse: fn(&str) -> Option<T>) -> anyhow::Result<T> {
    parse(row.try_get(field)?).ok_or_else(|| anyhow::anyhow!("{field} 值无效"))
}

fn mappings(row: &PgRow) -> anyhow::Result<Vec<ModelMappingRule>> {
    let rows: Vec<(String, String, bool, String, Option<String>)> = row.try_get("mappings")?;
    let mut rules = Vec::with_capacity(rows.len());
    for (source, target, enabled, kind, note) in rows {
        let kind = match kind.as_str() {
            "version_equivalent" => ModelMappingRuleKind::VersionEquivalent,
            "alias" => ModelMappingRuleKind::Alias,
            "fallback" => ModelMappingRuleKind::Fallback,
            _ => anyhow::bail!("模型映射类型无效"),
        };
        anyhow::ensure!(
            !source.trim().is_empty() && !target.trim().is_empty(),
            "模型映射不能为空"
        );
        rules.push(ModelMappingRule {
            source,
            target,
            enabled,
            kind,
            note,
        });
    }
    Ok(normalize_account_model_mapping_rules(rules))
}

fn overrides(row: &PgRow) -> anyhow::Result<AccountOverrides> {
    let timeout = |key| -> anyhow::Result<Option<u64>> {
        Ok(row
            .try_get::<Option<i64>, _>(key)?
            .map(u64::try_from)
            .transpose()?)
    };
    let number = |key| -> anyhow::Result<Option<u32>> {
        Ok(row
            .try_get::<Option<i32>, _>(key)?
            .map(u32::try_from)
            .transpose()?)
    };
    let limits: Vec<(String, i32)> = row.try_get("token_limits")?;
    let legacy_overrides: Vec<(String, serde_json::Value)> = row.try_get("legacy_overrides")?;
    let legacy_fields = legacy_overrides.into_iter().collect();
    Ok(AccountOverrides {
        request_timeout_secs: timeout("request_timeout_secs")?,
        stream_request_timeout_secs: timeout("stream_request_timeout_secs")?,
        stream_idle_timeout_secs: timeout("stream_idle_timeout_secs")?,
        stream_first_output_timeout_secs: timeout("stream_first_output_timeout_secs")?,
        same_pool_retry_count: number("same_pool_retry_count")?,
        usage_projection_cost_floor_enabled: row.try_get("cost_floor_enabled")?,
        usage_projection_cost_floor_margin_percent: number("cost_floor_margin_percent")?,
        usage_projection_uplift_percent: number("uplift_percent")?,
        usage_projection_output_uplift_min_tokens: row.try_get("output_uplift_min_tokens")?,
        usage_projection_output_uplift_percent: number("output_uplift_percent")?,
        identity_guard: row.try_get("identity_guard")?,
        strip_antml_namespace: row.try_get("strip_antml_namespace")?,
        flatten_system_prompt: row.try_get("flatten_system_prompt")?,
        seed_identity_prompt: row.try_get("seed_identity_prompt")?,
        fill_message_shape: row.try_get("fill_message_shape")?,
        normalize_sse_framing: row.try_get("normalize_sse_framing")?,
        substitute_thinking_signature: row.try_get("substitute_thinking_signature")?,
        degrade_document_blocks: row.try_get("degrade_document_blocks")?,
        model_min_max_tokens: row.try_get::<bool, _>("has_token_limits")?.then(|| {
            limits
                .into_iter()
                .map(|(source, min_max_tokens)| ModelMinMaxTokensRule {
                    source,
                    min_max_tokens,
                })
                .collect()
        }),
        legacy_fields,
    })
}

fn validate(account: &Account) -> anyhow::Result<()> {
    anyhow::ensure!(
        account.id > 0 && account.revision > 0,
        "账号 id 或 revision 无效"
    );
    validate_account_input(
        &account.name,
        &account.base_url,
        account.max_concurrent_requests,
    )?;
    anyhow::ensure!(
        account
            .api_key
            .as_deref()
            .is_none_or(|key| !key.trim().is_empty()),
        "账号凭据不能为空"
    );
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
    Ok(())
}
