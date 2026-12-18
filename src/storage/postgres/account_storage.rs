use super::*;

pub(super) mod import;

impl PostgresStore {
    /// 按主键顺序回填旧账号，关系写入及旧字段清理在单一事务完成。
    pub async fn sync_accounts_to_normalized_storage(&self) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let count = sync_accounts_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(count)
    }
}

/// 对旧账号行按 storage_version=0 做一次性关系化迁移。
pub(crate) async fn sync_accounts_in_tx(tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<u64> {
    let rows = sqlx::query(
        "SELECT a.* FROM accounts a WHERE a.storage_version=0 ORDER BY a.id FOR UPDATE",
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut migrated = 0_u64;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let secret: String = row.try_get("api_key")?;
        anyhow::ensure!(
            !secret.trim().is_empty(),
            "账号 {id} 的旧凭据为空，拒绝清理旧数据"
        );
        let legacy_overrides: serde_json::Value = row.try_get("overrides")?;
        let mut account = super::accounts::account_from_row(row, false)?;
        account.revision = account.revision.max(1);
        persist_normalized_account(tx, &account).await?;
        preserve_unmapped_legacy_fields(tx, id, legacy_overrides).await?;
        clear_legacy_account_columns(tx, id).await?;
        migrated = migrated.saturating_add(1);
    }
    verify_and_clear_legacy_account_credentials_in_tx(tx).await?;
    Ok(migrated)
}

async fn preserve_unmapped_legacy_fields(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    raw: serde_json::Value,
) -> anyhow::Result<()> {
    let Some(fields) = raw.as_object() else {
        if !raw.is_null() && raw != serde_json::json!({}) {
            preserve_legacy_value(tx, id, "overrides", "$value", raw).await?;
        }
        return Ok(());
    };
    for (name, value) in fields {
        if !known_override_field(name) || !legacy_override_value_is_valid(name, value) {
            preserve_legacy_value(tx, id, "overrides", name, value.clone()).await?;
        }
    }
    Ok(())
}

fn legacy_override_value_is_valid(name: &str, value: &serde_json::Value) -> bool {
    let integer = |min: i64, max: i64| value.as_i64().is_some_and(|v| (min..=max).contains(&v));
    match name {
        "requestTimeoutSecs"
        | "streamRequestTimeoutSecs"
        | "streamIdleTimeoutSecs"
        | "streamFirstOutputTimeoutSecs" => integer(0, 86_400),
        "usageProjectionUpliftPercent"
        | "usageProjectionCostFloorMarginPercent"
        | "usageProjectionOutputUpliftPercent" => integer(0, 200),
        "usageProjectionOutputUpliftMinTokens" => integer(0, i32::MAX as i64),
        "usageProjectionCostFloorEnabled"
        | "fillMessageShape"
        | "normalizeSseFraming"
        | "substituteThinkingSignature"
        | "degradeDocumentBlocks"
        | "identityGuard"
        | "stripAntmlNamespace"
        | "flattenSystemPrompt"
        | "seedIdentityPrompt" => value.is_boolean(),
        "samePoolRetryCount" => integer(0, 10),
        "modelMinMaxTokens" => value.as_array().is_some_and(|items| {
            items.iter().all(|item| {
                item.as_object().is_some_and(|fields| {
                    fields.len() == 2
                        && item["source"]
                            .as_str()
                            .is_some_and(|source| !source.trim().is_empty())
                        && item["minMaxTokens"]
                            .as_i64()
                            .is_some_and(|value| (0..=i32::MAX as i64).contains(&value))
                })
            })
        }),
        _ => false,
    }
}

pub(super) fn decode_legacy_overrides(
    raw: serde_json::Value,
) -> anyhow::Result<crate::accounts::AccountOverrides> {
    let Some(fields) = raw.as_object() else {
        let mut overrides = crate::accounts::AccountOverrides::default();
        if !raw.is_null() {
            overrides.legacy_fields.insert("$value".to_owned(), raw);
        }
        return Ok(overrides);
    };
    let typed_fields = fields
        .iter()
        .filter(|(name, value)| {
            known_override_field(name) && legacy_override_value_is_valid(name, value)
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let mut overrides: crate::accounts::AccountOverrides =
        serde_json::from_value(serde_json::Value::Object(typed_fields))?;
    overrides.legacy_fields = fields
        .iter()
        .filter(|(name, value)| {
            !known_override_field(name) || !legacy_override_value_is_valid(name, value)
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Ok(overrides)
}

fn known_override_field(name: &str) -> bool {
    matches!(
        name,
        "requestTimeoutSecs"
            | "streamRequestTimeoutSecs"
            | "streamIdleTimeoutSecs"
            | "streamFirstOutputTimeoutSecs"
            | "usageProjectionUpliftPercent"
            | "usageProjectionCostFloorEnabled"
            | "usageProjectionCostFloorMarginPercent"
            | "usageProjectionOutputUpliftMinTokens"
            | "usageProjectionOutputUpliftPercent"
            | "fillMessageShape"
            | "normalizeSseFraming"
            | "samePoolRetryCount"
            | "substituteThinkingSignature"
            | "degradeDocumentBlocks"
            | "modelMinMaxTokens"
            | "identityGuard"
            | "stripAntmlNamespace"
            | "flattenSystemPrompt"
            | "seedIdentityPrompt"
    )
}

async fn preserve_legacy_value(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    source: &str,
    name: &str,
    value: serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO target_legacy_fields (target_id, source_field, field_name, raw_value) VALUES ($1,$2,$3,$4) ON CONFLICT (target_id, source_field, field_name) DO UPDATE SET raw_value=EXCLUDED.raw_value")
        .bind(id).bind(source).bind(name).bind(value).execute(&mut **tx).await?;
    Ok(())
}

async fn sync_legacy_override_fields(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    fields: &std::collections::BTreeMap<String, serde_json::Value>,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM target_legacy_fields WHERE target_id=$1 AND source_field='overrides'")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    for (name, value) in fields {
        preserve_legacy_value(tx, id, "overrides", name, value.clone()).await?;
    }
    Ok(())
}

async fn clear_legacy_account_columns(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE accounts SET api_key='', tags='{}', proxy_url=NULL, cost_multiplier=1, header_overrides='{}', model_mapping_rules='[]', supported_models='[]', route_rules='[]', overrides='{}', storage_version=1 WHERE id=$1"
    ).bind(id).execute(&mut **tx).await?;
    Ok(())
}

pub(super) async fn verify_and_clear_legacy_account_credentials_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<u64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM accounts WHERE storage_version <> 1 OR api_key <> ''",
    )
    .fetch_one(&mut **tx)
    .await?;
    anyhow::ensure!(count == 0, "账号迁移后仍有 {count} 行未完成");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM accounts a LEFT JOIN upstream_targets t ON t.target_id=a.id WHERE a.deleted_at IS NULL AND t.target_id IS NULL"
    ).fetch_one(&mut **tx).await?;
    anyhow::ensure!(
        count == 0,
        "账号关系存储校验失败：{count} 条有效账号缺少目标关系"
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(&mut **tx)
        .await?;
    Ok(u64::try_from(count).unwrap_or(0))
}

/// 将账号的可调度设置写入类型化关系。不会把凭据写入 accounts.api_key。
pub(super) async fn persist_normalized_account(
    tx: &mut Transaction<'_, Postgres>,
    account: &Account,
) -> anyhow::Result<()> {
    let id = i64::try_from(account.id)?;
    let revision = i64::try_from(account.revision.max(1))?;
    let normalize_version_dots: bool =
        sqlx::query_scalar("SELECT normalize_model_version_dots FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .unwrap_or(false);
    sqlx::query(
        "INSERT INTO upstream_targets (target_id, adapter_id, name, notes, tags, base_url, enabled, priority, max_concurrent_requests, cost_multiplier, revision, created_at, updated_at, deleted_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,NULL) ON CONFLICT(target_id) DO UPDATE SET adapter_id=EXCLUDED.adapter_id,name=EXCLUDED.name,notes=EXCLUDED.notes,tags=EXCLUDED.tags,base_url=EXCLUDED.base_url,enabled=EXCLUDED.enabled,priority=EXCLUDED.priority,max_concurrent_requests=EXCLUDED.max_concurrent_requests,cost_multiplier=EXCLUDED.cost_multiplier,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at,deleted_at=NULL"
    ).bind(id).bind(account.platform.as_str()).bind(&account.name).bind(&account.notes)
        .bind(&account.tags).bind(&account.base_url).bind(account.enabled).bind(account.priority)
        .bind(i32::try_from(account.max_concurrent_requests)?).bind(account.cost_multiplier)
        .bind(revision).bind(account.created_at).bind(account.updated_at)
        .execute(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO target_credentials (target_id,auth_type,secret_value,revision,updated_at) VALUES ($1,$2,$3,$4,$5) ON CONFLICT(target_id) DO UPDATE SET auth_type=EXCLUDED.auth_type,secret_value=CASE WHEN EXCLUDED.secret_value='' THEN target_credentials.secret_value ELSE EXCLUDED.secret_value END,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at"
    ).bind(id).bind(account.auth_type.as_str())
        .bind(account.api_key.as_deref().unwrap_or_default()).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;

    let o = &account.overrides;
    sqlx::query("INSERT INTO target_transport_settings (target_id,request_timeout_secs,stream_request_timeout_secs,stream_idle_timeout_secs,stream_first_output_timeout_secs,wire_profile,tls_profile,proxy_url,header_profile,append_beta_query,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT(target_id) DO UPDATE SET request_timeout_secs=EXCLUDED.request_timeout_secs,stream_request_timeout_secs=EXCLUDED.stream_request_timeout_secs,stream_idle_timeout_secs=EXCLUDED.stream_idle_timeout_secs,stream_first_output_timeout_secs=EXCLUDED.stream_first_output_timeout_secs,wire_profile=EXCLUDED.wire_profile,tls_profile=EXCLUDED.tls_profile,proxy_url=EXCLUDED.proxy_url,header_profile=EXCLUDED.header_profile,append_beta_query=EXCLUDED.append_beta_query,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(o.request_timeout_secs.map(u64_to_i64))
        .bind(o.stream_request_timeout_secs.map(u64_to_i64)).bind(o.stream_idle_timeout_secs.map(u64_to_i64))
        .bind(o.stream_first_output_timeout_secs.map(u64_to_i64)).bind(account.wire_profile.as_str())
        .bind(account.tls_profile.as_str()).bind(&account.proxy_url).bind(account.header_profile.as_str())
        .bind(account.append_beta_query).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_retry_settings (target_id,same_pool_retry_count,pre_output_stream_retry_mode,auto_disable_policy,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(target_id) DO UPDATE SET same_pool_retry_count=EXCLUDED.same_pool_retry_count,pre_output_stream_retry_mode=EXCLUDED.pre_output_stream_retry_mode,auto_disable_policy=EXCLUDED.auto_disable_policy,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(o.same_pool_retry_count.map(|v| v as i32))
        .bind(account.pre_output_stream_retry_mode.as_str()).bind(account.auto_disable_policy.as_str())
        .bind(revision).bind(account.updated_at).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_model_settings (target_id,filter_mode,mapping_mode,mapping_require_match,normalize_version_dots,has_token_limits,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(target_id) DO UPDATE SET filter_mode=EXCLUDED.filter_mode,mapping_mode=EXCLUDED.mapping_mode,mapping_require_match=EXCLUDED.mapping_require_match,normalize_version_dots=EXCLUDED.normalize_version_dots,has_token_limits=EXCLUDED.has_token_limits,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(account.model_filter_mode.as_str()).bind(account.model_mapping_mode.as_str())
        .bind(account.model_mapping_require_match).bind(normalize_version_dots)
        .bind(o.model_min_max_tokens.is_some()).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_usage_defaults (target_id,usage_projection_mode,raw_usage_source,stream_response_mode,cost_floor_enabled,cost_floor_margin_percent,uplift_percent,output_uplift_min_tokens,output_uplift_percent,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(target_id) DO UPDATE SET usage_projection_mode=EXCLUDED.usage_projection_mode,raw_usage_source=EXCLUDED.raw_usage_source,stream_response_mode=EXCLUDED.stream_response_mode,cost_floor_enabled=EXCLUDED.cost_floor_enabled,cost_floor_margin_percent=EXCLUDED.cost_floor_margin_percent,uplift_percent=EXCLUDED.uplift_percent,output_uplift_min_tokens=EXCLUDED.output_uplift_min_tokens,output_uplift_percent=EXCLUDED.output_uplift_percent,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(account.usage_projection_mode.as_str()).bind(account.raw_usage_source.as_str())
        .bind(account.stream_response_mode.map(|v| v.as_str())).bind(o.usage_projection_cost_floor_enabled)
        .bind(o.usage_projection_cost_floor_margin_percent.map(|v| v as i32))
        .bind(o.usage_projection_uplift_percent.map(|v| v as i32))
        .bind(o.usage_projection_output_uplift_min_tokens).bind(o.usage_projection_output_uplift_percent.map(|v| v as i32))
        .bind(revision).bind(account.updated_at).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_identity_defaults (target_id,identity_guard,strip_antml_namespace,flatten_system_prompt,seed_identity_prompt,fill_message_shape,normalize_sse_framing,substitute_thinking_signature,degrade_document_blocks,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(target_id) DO UPDATE SET identity_guard=EXCLUDED.identity_guard,strip_antml_namespace=EXCLUDED.strip_antml_namespace,flatten_system_prompt=EXCLUDED.flatten_system_prompt,seed_identity_prompt=EXCLUDED.seed_identity_prompt,fill_message_shape=EXCLUDED.fill_message_shape,normalize_sse_framing=EXCLUDED.normalize_sse_framing,substitute_thinking_signature=EXCLUDED.substitute_thinking_signature,degrade_document_blocks=EXCLUDED.degrade_document_blocks,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(o.identity_guard).bind(o.strip_antml_namespace).bind(o.flatten_system_prompt)
        .bind(o.seed_identity_prompt).bind(o.fill_message_shape).bind(o.normalize_sse_framing)
        .bind(o.substitute_thinking_signature).bind(o.degrade_document_blocks).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_route_policies (target_id,route_mode,revision,updated_at) VALUES ($1,$2,$3,$4) ON CONFLICT(target_id) DO UPDATE SET route_mode=EXCLUDED.route_mode,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(account.route_mode.as_str()).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;
    sqlx::query("INSERT INTO target_health_state (target_id,auto_disabled,auto_disabled_reason,auto_disabled_at,auto_disabled_until,auto_disabled_last_error,revision,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(target_id) DO UPDATE SET auto_disabled=EXCLUDED.auto_disabled,auto_disabled_reason=EXCLUDED.auto_disabled_reason,auto_disabled_at=EXCLUDED.auto_disabled_at,auto_disabled_until=EXCLUDED.auto_disabled_until,auto_disabled_last_error=EXCLUDED.auto_disabled_last_error,revision=EXCLUDED.revision,updated_at=EXCLUDED.updated_at")
        .bind(id).bind(account.auto_disabled).bind(&account.auto_disabled_reason).bind(account.auto_disabled_at)
        .bind(account.auto_disabled_until).bind(&account.auto_disabled_last_error).bind(revision).bind(account.updated_at)
        .execute(&mut **tx).await?;

    for table in [
        "target_headers",
        "target_model_rules",
        "target_model_mappings",
        "target_model_token_limits",
        "target_route_rules",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE target_id=$1"))
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    for (position, (name, value)) in account.header_overrides.iter().enumerate() {
        sqlx::query("INSERT INTO target_headers(target_id,normalized_name,original_name,header_value,position,revision) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(id).bind(name.trim().to_ascii_lowercase()).bind(name).bind(value)
            .bind(i32::try_from(position)?).bind(revision).execute(&mut **tx).await?;
    }
    for (position, model) in account.supported_models.iter().enumerate() {
        sqlx::query("INSERT INTO target_model_rules(target_id,position,pattern,revision) VALUES($1,$2,$3,$4)")
            .bind(id).bind(i32::try_from(position)?).bind(model).bind(revision).execute(&mut **tx).await?;
    }
    for (position, rule) in account.model_mapping_rules.iter().enumerate() {
        let kind = match rule.kind {
            crate::config::ModelMappingRuleKind::VersionEquivalent => "version_equivalent",
            crate::config::ModelMappingRuleKind::Alias => "alias",
            crate::config::ModelMappingRuleKind::Fallback => "fallback",
        };
        sqlx::query("INSERT INTO target_model_mappings(target_id,position,source_model,target_model,enabled,rule_kind,note,revision) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(id).bind(i32::try_from(position)?).bind(&rule.source).bind(&rule.target).bind(rule.enabled).bind(kind).bind(&rule.note).bind(revision).execute(&mut **tx).await?;
    }
    if let Some(limits) = &o.model_min_max_tokens {
        for (position, limit) in limits.iter().enumerate() {
            sqlx::query("INSERT INTO target_model_token_limits(target_id,position,source_pattern,min_max_tokens,revision) VALUES($1,$2,$3,$4,$5)")
                .bind(id).bind(i32::try_from(position)?).bind(&limit.source).bind(limit.min_max_tokens).bind(revision).execute(&mut **tx).await?;
        }
    }
    for (position, route) in account.route_rules.iter().enumerate() {
        sqlx::query("INSERT INTO target_route_rules(target_id,position,route_pattern,revision) VALUES($1,$2,$3,$4)")
            .bind(id).bind(i32::try_from(position)?).bind(route).bind(revision).execute(&mut **tx).await?;
    }
    sqlx::query("UPDATE accounts SET api_key='',storage_version=1 WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sync_legacy_override_fields(tx, id, &account.overrides.legacy_fields).await?;
    Ok(())
}

#[cfg(test)]
mod override_migration_tests {
    use super::*;

    #[test]
    fn legacy_override_decoder_keeps_valid_typed_and_unknown_fields() {
        let overrides = decode_legacy_overrides(serde_json::json!({
            "requestTimeoutSecs": 123,
            "futureOption": {"mode": "preserve"},
            "samePoolRetryCount": 11,
            "usageProjectionOutputUpliftMinTokens": -1
        }))
        .unwrap();
        assert_eq!(overrides.request_timeout_secs, Some(123));
        assert_eq!(overrides.same_pool_retry_count, None);
        assert_eq!(overrides.usage_projection_output_uplift_min_tokens, None);
        assert_eq!(
            overrides.legacy_fields["futureOption"],
            serde_json::json!({"mode":"preserve"})
        );
        assert_eq!(
            overrides.legacy_fields["samePoolRetryCount"],
            serde_json::json!(11)
        );
        assert_eq!(
            overrides.legacy_fields["usageProjectionOutputUpliftMinTokens"],
            serde_json::json!(-1)
        );
    }

    #[test]
    fn legacy_override_decoder_retains_non_object_payload_in_a_roundtrippable_field() {
        let raw = serde_json::json!(["old", 7]);
        let overrides = decode_legacy_overrides(raw.clone()).unwrap();
        assert_eq!(overrides.legacy_fields["$value"], raw);
        let encoded = serde_json::to_value(overrides).unwrap();
        assert_eq!(encoded["$value"], raw);
    }
}
