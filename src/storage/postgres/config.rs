#[allow(unused_imports)]
use super::account_storage::import::{AccountBatch, ImportFormat};
use super::*;

impl PostgresStore {
    pub async fn load_runtime_config(&self) -> anyhow::Result<Option<Config>> {
        super::configuration_fields::load_config(self).await
    }

    pub async fn save_runtime_config(&self, config: &Config) -> anyhow::Result<()> {
        self.save_runtime_config_returning_version(config).await?;
        Ok(())
    }

    pub async fn save_runtime_config_returning_version(
        &self,
        config: &Config,
    ) -> anyhow::Result<i64> {
        config
            .routes
            .validate_with_config(config)
            .map_err(anyhow::Error::msg)?;
        let mut normalized = config.clone();
        for route in &mut normalized.routes.routes {
            route.prefix = crate::config::routes::normalize_route_prefix(&route.prefix);
        }
        let mut tx = self.pool.begin().await?;
        let version = super::configuration_fields::save_config_in_tx(&mut tx, &normalized).await?;
        tx.commit().await?;
        Ok(version)
    }

    pub async fn replace_configuration_transaction(
        &self,
        config: &Config,
        accounts: &[serde_json::Value],
        scenarios: &[serde_json::Value],
        pricing: &[serde_json::Value],
        capabilities: &[serde_json::Value],
    ) -> anyhow::Result<i64> {
        config
            .routes
            .validate_with_config(config)
            .map_err(anyhow::Error::msg)?;
        let mut config = config.clone();
        let mut scenarios = scenarios.to_vec();
        validate_configuration_catalog_rows(pricing, capabilities)?;
        let accounts = AccountBatch::decode(accounts, ImportFormat::Legacy)?;
        let mut tx = self.pool.begin().await?;
        super::configuration_fields::lock_revision(&mut tx, None).await?;
        sqlx::query("LOCK TABLE accounts, runtime_config, route_scenarios, model_pricing, model_capabilities IN EXCLUSIVE MODE")
            .execute(&mut *tx).await?;
        let id_map = accounts.replace_in_tx(&mut tx).await?;
        remap_configuration_account_ids(&mut config, &mut scenarios, &id_map)?;
        super::scenario_storage::replace_imported_in_tx(&mut tx, &scenarios).await?;
        sqlx::query("DELETE FROM model_pricing")
            .execute(&mut *tx)
            .await?;
        for value in pricing {
            sqlx::query(r#"
                INSERT INTO model_pricing (platform,model,input_cost_per_token,output_cost_per_token,
                    cache_creation_input_token_cost,cache_creation_1h_input_token_cost,
                    cache_read_input_token_cost,tier_threshold_tokens,input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold,cache_read_input_token_cost_above_threshold,
                    source,source_url,last_synced_at,last_error,updated_at)
                SELECT COALESCE(platform,'claude'),model,input_cost_per_token,output_cost_per_token,cache_creation_input_token_cost,
                    COALESCE(cache_creation_1h_input_token_cost,0),cache_read_input_token_cost,
                    tier_threshold_tokens,input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold,cache_read_input_token_cost_above_threshold,
                    source,source_url,last_synced_at,last_error,COALESCE(updated_at,now())
                FROM jsonb_populate_record(NULL::model_pricing,$1)
            "#).bind(value).execute(&mut *tx).await?;
        }
        sqlx::query("DELETE FROM model_capabilities WHERE source='manual'")
            .execute(&mut *tx)
            .await?;
        for value in capabilities {
            sqlx::query(r#"
                INSERT INTO model_capabilities (platform,model,display_name,description,max_input_tokens,
                    max_output_tokens,supports_prompt_caching,supported_input_types,source,
                    last_synced_at,last_error,listed,updated_at)
                SELECT COALESCE(platform,'claude'),model,display_name,description,max_input_tokens,max_output_tokens,
                    supports_prompt_caching,supported_input_types,source,last_synced_at,last_error,true,COALESCE(updated_at,now())
                FROM jsonb_populate_record(NULL::model_capabilities,$1)
                ON CONFLICT (platform,model) DO UPDATE SET display_name=EXCLUDED.display_name,
                    description=EXCLUDED.description,max_input_tokens=EXCLUDED.max_input_tokens,
                    max_output_tokens=EXCLUDED.max_output_tokens,
                    supports_prompt_caching=EXCLUDED.supports_prompt_caching,
                    supported_input_types=EXCLUDED.supported_input_types,source=EXCLUDED.source,
                    last_synced_at=EXCLUDED.last_synced_at,last_error=EXCLUDED.last_error,
                    listed=true,updated_at=EXCLUDED.updated_at
            "#).bind(value).execute(&mut *tx).await?;
        }
        let version = super::configuration_fields::replace_config_in_tx(&mut tx, &config).await?;
        tx.commit().await?;
        Ok(version)
    }

    pub async fn replace_current_configuration_transaction(
        &self,
        config: &Config,
        accounts: &[serde_json::Value],
        scenarios: &[serde_json::Value],
        pricing: &[serde_json::Value],
        capabilities: &[serde_json::Value],
    ) -> anyhow::Result<i64> {
        config
            .routes
            .validate_with_config(config)
            .map_err(anyhow::Error::msg)?;
        let mut config = config.clone();
        let mut scenarios = scenarios.to_vec();
        validate_configuration_catalog_rows(pricing, capabilities)?;
        let accounts = AccountBatch::decode(accounts, ImportFormat::Current)?;
        let mut tx = self.pool.begin().await?;
        super::configuration_fields::lock_revision(&mut tx, None).await?;
        sqlx::query("LOCK TABLE accounts, runtime_config, route_scenarios, model_pricing, model_capabilities IN EXCLUSIVE MODE")
            .execute(&mut *tx).await?;
        let id_map = accounts.replace_in_tx(&mut tx).await?;
        remap_configuration_account_ids(&mut config, &mut scenarios, &id_map)?;
        super::scenario_storage::replace_imported_in_tx(&mut tx, &scenarios).await?;
        sqlx::query("DELETE FROM model_pricing")
            .execute(&mut *tx)
            .await?;
        for value in pricing {
            sqlx::query(r#"
                INSERT INTO model_pricing (platform,model,input_cost_per_token,output_cost_per_token,
                    cache_creation_input_token_cost,cache_creation_1h_input_token_cost,
                    cache_read_input_token_cost,tier_threshold_tokens,input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold,cache_read_input_token_cost_above_threshold,
                    source,source_url,last_synced_at,last_error,updated_at)
                SELECT COALESCE(platform,'claude'),model,input_cost_per_token,output_cost_per_token,cache_creation_input_token_cost,
                    COALESCE(cache_creation_1h_input_token_cost,0),cache_read_input_token_cost,
                    tier_threshold_tokens,input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold,cache_read_input_token_cost_above_threshold,
                    source,source_url,last_synced_at,last_error,COALESCE(updated_at,now())
                FROM jsonb_populate_record(NULL::model_pricing,$1)
            "#).bind(value).execute(&mut *tx).await?;
        }
        sqlx::query(
            "DELETE FROM model_capabilities WHERE source IN ('manual','account_discovery')",
        )
        .execute(&mut *tx)
        .await?;
        for value in capabilities {
            sqlx::query(r#"
                INSERT INTO model_capabilities (platform,model,display_name,description,max_input_tokens,
                    max_output_tokens,supports_prompt_caching,supported_input_types,source,
                    last_synced_at,last_error,listed,updated_at)
                SELECT COALESCE(platform,'claude'),model,display_name,description,max_input_tokens,max_output_tokens,
                    supports_prompt_caching,supported_input_types,source,last_synced_at,last_error,COALESCE(listed,true),COALESCE(updated_at,now())
                FROM jsonb_populate_record(NULL::model_capabilities,$1)
                ON CONFLICT (platform,model) DO UPDATE SET display_name=EXCLUDED.display_name,
                    description=EXCLUDED.description,max_input_tokens=EXCLUDED.max_input_tokens,
                    max_output_tokens=EXCLUDED.max_output_tokens,
                    supports_prompt_caching=EXCLUDED.supports_prompt_caching,
                    supported_input_types=EXCLUDED.supported_input_types,source=EXCLUDED.source,
                    last_synced_at=EXCLUDED.last_synced_at,last_error=EXCLUDED.last_error,
                    listed=EXCLUDED.listed,updated_at=EXCLUDED.updated_at
            "#).bind(value).execute(&mut *tx).await?;
        }
        let version = super::configuration_fields::replace_config_in_tx(&mut tx, &config).await?;
        tx.commit().await?;
        Ok(version)
    }

    pub async fn export_current_configuration(&self) -> anyhow::Result<serde_json::Value> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let accounts_without_credentials: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM account_export_projection WHERE deleted_at IS NULL AND btrim(api_key) = ''",
        )
        .fetch_one(&mut *tx)
        .await?;
        anyhow::ensure!(
            accounts_without_credentials == 0,
            "无法导出账号配置：{accounts_without_credentials} 个账号缺少关系化凭据"
        );
        let mut result = serde_json::Map::new();
        for (key, query) in [
            (
                "accounts",
                "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY t.name), '[]'::jsonb) FROM account_export_projection t WHERE t.deleted_at IS NULL",
            ),
            (
                "modelPricing",
                "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY t.platform,t.model), '[]'::jsonb) FROM model_pricing t",
            ),
            (
                "manualModels",
                "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY t.platform,t.model), '[]'::jsonb) FROM model_capabilities t WHERE source IN ('manual','account_discovery')",
            ),
        ] {
            let value: serde_json::Value = sqlx::query_scalar(query).fetch_one(&mut *tx).await?;
            result.insert(key.to_string(), value);
        }
        let scenarios = super::scenario_storage::list_in_tx(&mut tx).await?;
        result.insert("routeScenarios".into(), serde_json::to_value(scenarios)?);
        let config = super::configuration_fields::load_config_value_in_tx(&mut tx).await?;
        result.insert(
            "runtimeConfig".into(),
            config.unwrap_or(serde_json::to_value(Config::default())?),
        );
        tx.commit().await?;
        Ok(serde_json::Value::Object(result))
    }

    pub async fn bootstrap_runtime_config_from_file(
        &self,
        file_config: &Config,
    ) -> anyhow::Result<()> {
        match self.load_runtime_config().await? {
            None => {
                let mut config = file_config.clone();
                config.set_request_api_keys(file_config.request_api_keys());
                config.apply_runtime_config_migrations();

                self.save_runtime_config(&config).await?;
            }
            Some(mut config) => {
                let mut changed = config.fill_missing_access_keys_from(file_config);
                changed |= config.apply_runtime_config_migrations();
                // 库里的路由必须过得了校验才能启动。不带平台的旧路由键不做转换，在这里报错（报错指向
                // 迁移文档）；否则服务会带着这些访问不到的路由启动，内置路由则按默认设置补出来。
                config
                    .routes
                    .validate_with_config(&config)
                    .map_err(|error| anyhow::anyhow!("PgSQL 里的运行配置无效：{error}"))?;

                if changed {
                    self.save_runtime_config(&config).await?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn remap_configuration_account_ids(
    config: &mut Config,
    scenarios: &mut [serde_json::Value],
    ids: &std::collections::BTreeMap<u64, u64>,
) -> anyhow::Result<()> {
    pub(super) fn remap_routes(
        routes: &mut crate::config::routes::RoutesConfig,
        ids: &std::collections::BTreeMap<u64, u64>,
    ) -> anyhow::Result<()> {
        for route in &mut routes.routes {
            for rule in &mut route.account_rule.rules {
                if rule == "*" {
                    continue;
                }
                let id = rule.parse::<u64>()?;
                *rule = ids
                    .get(&id)
                    .ok_or_else(|| anyhow::anyhow!("路由引用了导入包中不存在的账号: {id}"))?
                    .to_string();
            }
        }
        Ok(())
    }
    remap_routes(&mut config.routes, ids)?;
    for value in scenarios {
        if let Some(routes_value) = value
            .get_mut("content")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|content| content.get_mut("routes"))
        {
            let mut routes: crate::config::routes::RoutesConfig =
                serde_json::from_value(routes_value.clone())?;
            remap_routes(&mut routes, ids)?;
            *routes_value = serde_json::to_value(routes)?;
        }
        if let Some(accounts) = value["content"]["externalAccounts"].as_array_mut() {
            for account in accounts {
                let id = account["id"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("场景账号缺少 id"))?;
                account["id"] = serde_json::json!(
                    ids.get(&id)
                        .ok_or_else(|| anyhow::anyhow!("场景引用了导入包中不存在的账号: {id}"))?
                );
            }
        }
    }
    Ok(())
}

impl crate::config::runtime::RuntimeConfigPersistence for PostgresStore {
    fn load(&self) -> futures::future::BoxFuture<'_, anyhow::Result<Option<Config>>> {
        Box::pin(self.load_runtime_config())
    }

    fn load_if_changed(
        &self,
        revision: Option<i64>,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<Option<Config>>> {
        Box::pin(super::configuration_fields::load_if_changed(self, revision))
    }

    fn save(&self, config: Config) -> futures::future::BoxFuture<'_, anyhow::Result<i64>> {
        Box::pin(async move { self.save_runtime_config_returning_version(&config).await })
    }

    fn save_routes(
        &self,
        previous: Arc<Config>,
        next: Config,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<i64>> {
        Box::pin(async move {
            let Some(revision) = previous.storage_revision else {
                return self.save_runtime_config_returning_version(&next).await;
            };
            let mut tx = self.pool.begin().await?;
            let new_revision = super::configuration_fields::save_routes_in_tx(
                &mut tx,
                revision,
                &previous.routes,
                &next.routes.assign_route_ids(),
            )
            .await?;
            tx.commit().await?;
            Ok(new_revision)
        })
    }
}

fn validate_configuration_catalog_rows(
    pricing: &[serde_json::Value],
    capabilities: &[serde_json::Value],
) -> anyhow::Result<()> {
    for (kind, rows) in [("价格", pricing), ("模型", capabilities)] {
        let mut keys = std::collections::BTreeSet::new();
        for row in rows {
            let platform: Platform = row
                .get("platform")
                .map(|value| serde_json::from_value(value.clone()))
                .transpose()?
                .unwrap_or_default();
            let model = row["model"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("{kind}缺少 model"))?;
            let normalized =
                crate::models::catalog::normalize_model_id_for_platform(platform, model);
            anyhow::ensure!(
                platform != Platform::Gemini || (!normalized.is_empty() && normalized == model),
                "{kind}必须使用规范 model 标识"
            );
            anyhow::ensure!(
                keys.insert((platform, model)),
                "重复{kind}自然键 {}:{model}",
                platform.as_str()
            );
            if kind == "价格" {
                let fields = row
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("价格条目必须为对象"))?;
                let camel = serde_json::Value::Object(
                    fields
                        .iter()
                        .map(|(key, value)| {
                            let mut parts = key.split('_');
                            let mut name = parts.next().unwrap_or_default().to_string();
                            for part in parts {
                                let mut chars = part.chars();
                                if let Some(first) = chars.next() {
                                    name.extend(first.to_uppercase());
                                    name.extend(chars);
                                }
                            }
                            (name, value.clone())
                        })
                        .collect(),
                );
                let pricing: ModelPricing = serde_json::from_value(camel)?;
                pricing.validate().map_err(anyhow::Error::msg)?;
                anyhow::ensure!(
                    platform != Platform::Gemini
                        || (pricing.cache_creation_input_token_cost == 0.0
                            && pricing.cache_creation_1h_input_token_cost == 0.0),
                    "Gemini 缓存写入价格必须为 0"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "config_g1_tests.rs"]
mod g1_tests;

#[cfg(test)]
#[path = "config_route_platform_tests.rs"]
mod route_platform_tests;
