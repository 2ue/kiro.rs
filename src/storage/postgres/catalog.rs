#[allow(unused_imports)]
use super::*;
use crate::common::contracts::platform::Platform;

impl PostgresStore {
    pub async fn list_route_scenarios(&self) -> anyhow::Result<Vec<RouteScenarioRow>> {
        let rows = sqlx::query(
            "SELECT id, name, description, content, revision, created_at, updated_at \
             FROM route_scenarios ORDER BY id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(route_scenario_from_row).collect()
    }

    pub async fn get_route_scenario(&self, id: u64) -> anyhow::Result<Option<RouteScenarioRow>> {
        let row = sqlx::query(
            "SELECT id, name, description, content, revision, created_at, updated_at \
             FROM route_scenarios WHERE id = $1",
        )
        .bind(id as i64)
        .fetch_optional(&self.pool)
        .await?;
        row.map(route_scenario_from_row).transpose()
    }

    pub async fn insert_route_scenario(
        &self,
        name: &str,
        description: Option<&str>,
        content: &serde_json::Value,
    ) -> anyhow::Result<RouteScenarioRow> {
        let row = sqlx::query(
            "INSERT INTO route_scenarios (name, description, content) VALUES ($1, $2, $3) \
             RETURNING id, name, description, content, revision, created_at, updated_at",
        )
        .bind(name)
        .bind(description)
        .bind(content)
        .fetch_one(&self.pool)
        .await?;
        route_scenario_from_row(row)
    }

    pub async fn update_route_scenario(
        &self,
        id: u64,
        name: &str,
        description: Option<&str>,
        content: &serde_json::Value,
    ) -> anyhow::Result<Option<RouteScenarioRow>> {
        let row = sqlx::query(
            "UPDATE route_scenarios SET name = $2, description = $3, content = $4, \
             revision = revision + 1, updated_at = now() WHERE id = $1 \
             RETURNING id, name, description, content, revision, created_at, updated_at",
        )
        .bind(id as i64)
        .bind(name)
        .bind(description)
        .bind(content)
        .fetch_optional(&self.pool)
        .await?;
        row.map(route_scenario_from_row).transpose()
    }

    pub async fn delete_route_scenario(&self, id: u64) -> anyhow::Result<bool> {
        let result = sqlx::query("DELETE FROM route_scenarios WHERE id = $1")
            .bind(id as i64)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn save_pricing_status(&self, status: &PricingStatus) -> anyhow::Result<()> {
        self.save_pricing_status_for_platform(Platform::Claude, status)
            .await
    }

    pub async fn save_pricing_status_for_platform(
        &self,
        platform: Platform,
        status: &PricingStatus,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let incoming_models: Vec<String> = status
            .models
            .iter()
            .map(|item| item.model.clone())
            .collect();
        for item in &status.models {
            anyhow::ensure!(item.platform == platform, "价格条目的platform与分区不一致");
            item.pricing.validate().map_err(anyhow::Error::msg)?;
            let pricing = if platform == Platform::Claude {
                item.pricing
            } else {
                item.pricing.for_platform(platform)
            };
            let item_source = item.source.as_deref().unwrap_or(&status.source);
            let item_source_url = if item_source == MANUAL_PRICING_SOURCE {
                "manual"
            } else {
                &status.source_url
            };
            sqlx::query(
                r#"
                INSERT INTO model_pricing (
                    model, input_cost_per_token, output_cost_per_token,
                    cache_creation_input_token_cost, cache_read_input_token_cost,
                    source, source_url, last_synced_at, last_error, updated_at,
                    cache_creation_1h_input_token_cost, platform, tier_threshold_tokens,
                    input_cost_per_token_above_threshold, output_cost_per_token_above_threshold,
                    cache_read_input_token_cost_above_threshold
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), $10, $11, $12, $13, $14, $15)
                ON CONFLICT (platform, model) DO UPDATE
                SET input_cost_per_token = EXCLUDED.input_cost_per_token,
                    output_cost_per_token = EXCLUDED.output_cost_per_token,
                    cache_creation_input_token_cost = EXCLUDED.cache_creation_input_token_cost,
                    cache_read_input_token_cost = EXCLUDED.cache_read_input_token_cost,
                    cache_creation_1h_input_token_cost = EXCLUDED.cache_creation_1h_input_token_cost,
                    tier_threshold_tokens = EXCLUDED.tier_threshold_tokens,
                    input_cost_per_token_above_threshold = EXCLUDED.input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold = EXCLUDED.output_cost_per_token_above_threshold,
                    cache_read_input_token_cost_above_threshold = EXCLUDED.cache_read_input_token_cost_above_threshold,
                    source = EXCLUDED.source,
                    source_url = EXCLUDED.source_url,
                    last_synced_at = EXCLUDED.last_synced_at,
                    last_error = EXCLUDED.last_error,
                    updated_at = now()
                "#,
            )
            .bind(&item.model)
            .bind(pricing.input_cost_per_token)
            .bind(pricing.output_cost_per_token)
            .bind(pricing.cache_creation_input_token_cost)
            .bind(pricing.cache_read_input_token_cost)
            .bind(item_source)
            .bind(item_source_url)
            .bind(&status.last_synced_at)
            .bind(&status.last_error)
            .bind(pricing.cache_creation_1h_input_token_cost)
            .bind(platform.as_str())
            .bind(pricing.tier_threshold_tokens)
            .bind(pricing.input_cost_per_token_above_threshold)
            .bind(pricing.output_cost_per_token_above_threshold)
            .bind(pricing.cache_read_input_token_cost_above_threshold)
            .execute(&mut *tx)
            .await?;
        }
        if incoming_models.is_empty() {
            sqlx::query("DELETE FROM model_pricing WHERE platform = $2 AND source <> $1")
                .bind(MANUAL_PRICING_SOURCE)
                .bind(platform.as_str())
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "DELETE FROM model_pricing WHERE platform = $3 AND source <> $1 AND model <> ALL($2::text[])",
            )
            .bind(MANUAL_PRICING_SOURCE)
            .bind(incoming_models)
            .bind(platform.as_str())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            r#"
            INSERT INTO model_pricing_sync_status (
                id, source, source_url, last_synced_at, last_error, model_count, updated_at
            )
            VALUES ($6, $1, $2, $3, $4, $5, now())
            ON CONFLICT (id) DO UPDATE
            SET source = EXCLUDED.source,
                source_url = EXCLUDED.source_url,
                last_synced_at = EXCLUDED.last_synced_at,
                last_error = EXCLUDED.last_error,
                model_count = EXCLUDED.model_count,
                updated_at = now()
            "#,
        )
        .bind(&status.source)
        .bind(&status.source_url)
        .bind(&status.last_synced_at)
        .bind(&status.last_error)
        .bind(status.model_count as i32)
        .bind(catalog_sync_status_id(platform))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn load_model_pricing(&self) -> anyhow::Result<HashMap<String, ModelPricing>> {
        self.load_model_pricing_for_platform(Platform::Claude).await
    }

    #[cfg(test)]
    pub async fn load_model_pricing_for_platform(
        &self,
        platform: Platform,
    ) -> anyhow::Result<HashMap<String, ModelPricing>> {
        let rows = sqlx::query(
            r#"
            SELECT model, input_cost_per_token, output_cost_per_token,
                   cache_creation_input_token_cost, cache_read_input_token_cost,
                   cache_creation_1h_input_token_cost, tier_threshold_tokens,
                   input_cost_per_token_above_threshold, output_cost_per_token_above_threshold,
                   cache_read_input_token_cost_above_threshold
            FROM model_pricing
            WHERE platform = $1
            "#,
        )
        .bind(platform.as_str())
        .fetch_all(&self.pool)
        .await?;
        let mut prices = HashMap::with_capacity(rows.len());
        for row in rows {
            prices.insert(
                row.try_get("model")?,
                ModelPricing {
                    input_cost_per_token: row.try_get("input_cost_per_token")?,
                    output_cost_per_token: row.try_get("output_cost_per_token")?,
                    cache_creation_input_token_cost: row
                        .try_get("cache_creation_input_token_cost")?,
                    cache_creation_1h_input_token_cost: row
                        .try_get("cache_creation_1h_input_token_cost")?,
                    cache_read_input_token_cost: row.try_get("cache_read_input_token_cost")?,
                    tier_threshold_tokens: row.try_get("tier_threshold_tokens")?,
                    input_cost_per_token_above_threshold: row
                        .try_get("input_cost_per_token_above_threshold")?,
                    output_cost_per_token_above_threshold: row
                        .try_get("output_cost_per_token_above_threshold")?,
                    cache_read_input_token_cost_above_threshold: row
                        .try_get("cache_read_input_token_cost_above_threshold")?,
                }
                .for_platform(platform),
            );
        }
        Ok(prices)
    }

    pub async fn load_pricing_status(&self) -> anyhow::Result<Option<PricingStatus>> {
        self.load_pricing_status_for_platform(Platform::Claude)
            .await
    }

    pub async fn load_pricing_status_for_platform(
        &self,
        platform: Platform,
    ) -> anyhow::Result<Option<PricingStatus>> {
        let rows = sqlx::query(
            r#"
            SELECT model, input_cost_per_token, output_cost_per_token,
                   cache_creation_input_token_cost, cache_read_input_token_cost,
                   cache_creation_1h_input_token_cost, tier_threshold_tokens,
                   input_cost_per_token_above_threshold, output_cost_per_token_above_threshold,
                   cache_read_input_token_cost_above_threshold,
                   source, source_url, last_synced_at, last_error
            FROM model_pricing
            WHERE platform = $1
            ORDER BY model ASC
            "#,
        )
        .bind(platform.as_str())
        .fetch_all(&self.pool)
        .await?;
        let status_row = sqlx::query(
            r#"
            SELECT source, source_url, last_synced_at, last_error
            FROM model_pricing_sync_status
            WHERE id = $1
            "#,
        )
        .bind(catalog_sync_status_id(platform))
        .fetch_optional(&self.pool)
        .await?;
        if rows.is_empty() && status_row.is_none() {
            return Ok(None);
        }
        let (source, source_url, last_synced_at, last_error): (
            String,
            String,
            Option<String>,
            Option<String>,
        ) = if let Some(row) = status_row {
            (
                row.try_get("source")?,
                row.try_get("source_url")?,
                row.try_get("last_synced_at")?,
                row.try_get("last_error")?,
            )
        } else {
            (
                rows[0].try_get("source")?,
                rows[0].try_get("source_url")?,
                rows[0].try_get("last_synced_at")?,
                rows[0].try_get("last_error")?,
            )
        };
        let mut models = Vec::with_capacity(rows.len());
        for row in rows {
            models.push(ModelPriceItem {
                platform,
                model: row.try_get("model")?,
                pricing: ModelPricing {
                    input_cost_per_token: row.try_get("input_cost_per_token")?,
                    output_cost_per_token: row.try_get("output_cost_per_token")?,
                    cache_creation_input_token_cost: row
                        .try_get("cache_creation_input_token_cost")?,
                    cache_creation_1h_input_token_cost: row
                        .try_get("cache_creation_1h_input_token_cost")?,
                    cache_read_input_token_cost: row.try_get("cache_read_input_token_cost")?,
                    tier_threshold_tokens: row.try_get("tier_threshold_tokens")?,
                    input_cost_per_token_above_threshold: row
                        .try_get("input_cost_per_token_above_threshold")?,
                    output_cost_per_token_above_threshold: row
                        .try_get("output_cost_per_token_above_threshold")?,
                    cache_read_input_token_cost_above_threshold: row
                        .try_get("cache_read_input_token_cost_above_threshold")?,
                }
                .for_platform(platform),
                source: Some(row.try_get("source")?),
            });
        }

        Ok(Some(PricingStatus {
            available: !models.is_empty(),
            source,
            source_url,
            model_count: models.len(),
            last_synced_at,
            last_error,
            models,
        }))
    }

    pub async fn save_model_capabilities_status(
        &self,
        status: &ModelCapabilitiesStatus,
    ) -> anyhow::Result<()> {
        self.save_model_capabilities_status_for_platform(Platform::Claude, status)
            .await
    }

    pub async fn save_model_capabilities_status_for_platform(
        &self,
        platform: Platform,
        status: &ModelCapabilitiesStatus,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let incoming_models: Vec<String> = status
            .models
            .iter()
            .map(|item| item.model.clone())
            .collect();
        for item in &status.models {
            anyhow::ensure!(item.platform == platform, "目录条目的platform与分区不一致");
            sqlx::query(
                r#"
                INSERT INTO model_capabilities (
                    model, display_name, description, max_input_tokens, max_output_tokens,
                    supports_prompt_caching, supported_input_types, source,
                    last_synced_at, last_error, updated_at, listed, platform
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now(), $11, $12)
                ON CONFLICT (platform, model) DO UPDATE
                SET listed = EXCLUDED.listed, display_name = EXCLUDED.display_name,
                    description = EXCLUDED.description,
                    max_input_tokens = EXCLUDED.max_input_tokens,
                    max_output_tokens = EXCLUDED.max_output_tokens,
                    supports_prompt_caching = EXCLUDED.supports_prompt_caching,
                    supported_input_types = EXCLUDED.supported_input_types,
                    source = EXCLUDED.source,
                    last_synced_at = EXCLUDED.last_synced_at,
                    last_error = EXCLUDED.last_error,
                    updated_at = now()
                "#,
            )
            .bind(&item.model)
            .bind(&item.display_name)
            .bind(&item.description)
            .bind(item.max_input_tokens)
            .bind(item.max_output_tokens)
            .bind(item.supports_prompt_caching)
            .bind(&item.supported_input_types)
            .bind(item.source.as_deref().unwrap_or(&status.source))
            .bind(&status.last_synced_at)
            .bind(&status.last_error)
            .bind(item.listed)
            .bind(platform.as_str())
            .execute(&mut *tx)
            .await?;
        }
        if incoming_models.is_empty() {
            sqlx::query("DELETE FROM model_capabilities WHERE platform = $2 AND source <> $1")
                .bind(MANUAL_SOURCE)
                .bind(platform.as_str())
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query(
                "DELETE FROM model_capabilities WHERE platform = $3 AND source <> $1 AND model <> ALL($2::text[])",
            )
            .bind(MANUAL_SOURCE)
            .bind(incoming_models)
            .bind(platform.as_str())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            r#"
            INSERT INTO model_capabilities_sync_status (
                id, source, last_synced_at, last_error, model_count,
                updated_at
            )
            VALUES ($5, $1, $2, $3, $4, now())
            ON CONFLICT (id) DO UPDATE
            SET source = EXCLUDED.source,
                last_synced_at = EXCLUDED.last_synced_at,
                last_error = EXCLUDED.last_error,
                model_count = EXCLUDED.model_count,
                updated_at = now()
            "#,
        )
        .bind(&status.source)
        .bind(&status.last_synced_at)
        .bind(&status.last_error)
        .bind(status.model_count as i32)
        .bind(catalog_sync_status_id(platform))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn load_model_capabilities_status(
        &self,
    ) -> anyhow::Result<Option<ModelCapabilitiesStatus>> {
        self.load_model_capabilities_status_for_platform(Platform::Claude)
            .await
    }

    pub async fn load_model_capabilities_status_for_platform(
        &self,
        platform: Platform,
    ) -> anyhow::Result<Option<ModelCapabilitiesStatus>> {
        let rows = sqlx::query(
            r#"
            SELECT model, display_name, description, max_input_tokens, max_output_tokens,
                   supports_prompt_caching, supported_input_types, source,
                   last_synced_at, last_error, listed
            FROM model_capabilities
            WHERE platform = $1
            ORDER BY model ASC
            "#,
        )
        .bind(platform.as_str())
        .fetch_all(&self.pool)
        .await?;
        let status_row = sqlx::query(
            r#"
            SELECT source, last_synced_at, last_error
            FROM model_capabilities_sync_status
            WHERE id = $1
            "#,
        )
        .bind(catalog_sync_status_id(platform))
        .fetch_optional(&self.pool)
        .await?;
        if rows.is_empty() && status_row.is_none() {
            return Ok(None);
        }
        let (source, last_synced_at, last_error) = if let Some(row) = status_row {
            (
                row.try_get("source")?,
                row.try_get("last_synced_at")?,
                row.try_get("last_error")?,
            )
        } else {
            (
                rows[0].try_get("source")?,
                rows[0].try_get("last_synced_at")?,
                rows[0].try_get("last_error")?,
            )
        };
        let mut models = Vec::with_capacity(rows.len());
        for row in rows {
            models.push(ModelCapabilityItem {
                platform,
                listed: row.try_get("listed")?,
                model: row.try_get("model")?,
                display_name: row.try_get("display_name")?,
                description: row.try_get("description")?,
                max_input_tokens: row.try_get("max_input_tokens")?,
                max_output_tokens: row.try_get("max_output_tokens")?,
                supports_prompt_caching: row.try_get("supports_prompt_caching")?,
                supported_input_types: row.try_get("supported_input_types")?,
                source: Some(row.try_get("source")?),
            });
        }

        Ok(Some(ModelCapabilitiesStatus {
            available: !models.is_empty(),
            source,
            model_count: models.len(),
            last_synced_at,
            last_error,
            models,
        }))
    }

    pub async fn promote_account_models(&self, models: &[String]) -> anyhow::Result<Vec<String>> {
        self.promote_account_models_for_platform(Platform::Claude, models)
            .await
    }

    pub async fn promote_account_models_for_platform(
        &self,
        platform: Platform,
        models: &[String],
    ) -> anyhow::Result<Vec<String>> {
        let mut tx = self.pool.begin().await?;
        let mut promoted = Vec::new();
        for model in models {
            let model = crate::models::catalog::normalize_model_id_for_platform(platform, model);
            if model.is_empty() {
                continue;
            }
            let limits = (platform == Platform::Claude).then_some((200000_i32, 64000_i32, true));
            let inserted = sqlx::query("INSERT INTO model_capabilities (platform, model, display_name, max_input_tokens, max_output_tokens, supports_prompt_caching, supported_input_types, source, listed) VALUES ($1, $2, $2, $3, $4, $5, ARRAY['TEXT'], 'account_discovery', false) ON CONFLICT (platform, model) DO NOTHING RETURNING model")
                .bind(platform.as_str()).bind(&model).bind(limits.map(|v| v.0)).bind(limits.map(|v| v.1)).bind(limits.map(|v| v.2))
                .fetch_optional(&mut *tx).await?;
            if inserted.is_some() {
                promoted.push(model);
            }
        }
        tx.commit().await?;
        Ok(promoted)
    }

    pub async fn save_manual_model(
        &self,
        item: &ModelCapabilityItem,
        pricing: Option<ModelPricing>,
        clear_pricing: bool,
    ) -> anyhow::Result<()> {
        self.save_manual_model_for_platform(Platform::Claude, item, pricing, clear_pricing)
            .await
    }

    pub async fn save_manual_model_for_platform(
        &self,
        platform: Platform,
        item: &ModelCapabilityItem,
        pricing: Option<ModelPricing>,
        clear_pricing: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(item.platform == platform, "目录条目的platform与分区不一致");
        if let Some(price) = pricing {
            price.validate().map_err(anyhow::Error::msg)?;
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO model_capabilities (
                model, display_name, description, max_input_tokens, max_output_tokens,
                supports_prompt_caching, supported_input_types, source,
                last_synced_at, last_error, updated_at, listed, platform
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, NULL, now(), $9, $10)
            ON CONFLICT (platform, model) DO UPDATE
            SET listed = EXCLUDED.listed, display_name = EXCLUDED.display_name,
                description = EXCLUDED.description,
                max_input_tokens = EXCLUDED.max_input_tokens,
                max_output_tokens = EXCLUDED.max_output_tokens,
                supports_prompt_caching = EXCLUDED.supports_prompt_caching,
                supported_input_types = EXCLUDED.supported_input_types,
                source = EXCLUDED.source,
                last_error = NULL,
                updated_at = now()
            "#,
        )
        .bind(&item.model)
        .bind(&item.display_name)
        .bind(&item.description)
        .bind(item.max_input_tokens)
        .bind(item.max_output_tokens)
        .bind(item.supports_prompt_caching)
        .bind(&item.supported_input_types)
        .bind(item.source.as_deref().unwrap_or(MANUAL_SOURCE))
        .bind(item.listed)
        .bind(platform.as_str())
        .execute(&mut *tx)
        .await?;

        if let Some(pricing) = pricing {
            let pricing = if platform == Platform::Claude {
                pricing
            } else {
                pricing.for_platform(platform)
            };
            sqlx::query(
                r#"
                INSERT INTO model_pricing (
                    model, input_cost_per_token, output_cost_per_token,
                    cache_creation_input_token_cost, cache_read_input_token_cost,
                    source, source_url, last_synced_at, last_error, updated_at,
                    cache_creation_1h_input_token_cost, platform, tier_threshold_tokens,
                    input_cost_per_token_above_threshold, output_cost_per_token_above_threshold,
                    cache_read_input_token_cost_above_threshold
                )
                VALUES ($1, $2, $3, $4, $5, $6, 'manual', NULL, NULL, now(), $7, $8, $9, $10, $11, $12)
                ON CONFLICT (platform, model) DO UPDATE
                SET input_cost_per_token = EXCLUDED.input_cost_per_token,
                    output_cost_per_token = EXCLUDED.output_cost_per_token,
                    cache_creation_input_token_cost = EXCLUDED.cache_creation_input_token_cost,
                    cache_read_input_token_cost = EXCLUDED.cache_read_input_token_cost,
                    cache_creation_1h_input_token_cost = EXCLUDED.cache_creation_1h_input_token_cost,
                    tier_threshold_tokens = EXCLUDED.tier_threshold_tokens,
                    input_cost_per_token_above_threshold = EXCLUDED.input_cost_per_token_above_threshold,
                    output_cost_per_token_above_threshold = EXCLUDED.output_cost_per_token_above_threshold,
                    cache_read_input_token_cost_above_threshold = EXCLUDED.cache_read_input_token_cost_above_threshold,
                    source = EXCLUDED.source,
                    source_url = EXCLUDED.source_url,
                    last_error = NULL,
                    updated_at = now()
                "#,
            )
            .bind(&item.model)
            .bind(pricing.input_cost_per_token)
            .bind(pricing.output_cost_per_token)
            .bind(pricing.cache_creation_input_token_cost)
            .bind(pricing.cache_read_input_token_cost)
            .bind(MANUAL_PRICING_SOURCE)
            .bind(pricing.cache_creation_1h_input_token_cost)
            .bind(platform.as_str())
            .bind(pricing.tier_threshold_tokens)
            .bind(pricing.input_cost_per_token_above_threshold)
            .bind(pricing.output_cost_per_token_above_threshold)
            .bind(pricing.cache_read_input_token_cost_above_threshold)
            .execute(&mut *tx)
            .await?;
        } else if clear_pricing {
            sqlx::query(
                "DELETE FROM model_pricing WHERE model = $1 AND source = $2 AND platform = $3",
            )
            .bind(&item.model)
            .bind(MANUAL_PRICING_SOURCE)
            .bind(platform.as_str())
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// 启动对齐种子时使用：删掉被判定为过期的种子派生条目，再 upsert 全部条目。
    pub async fn replace_seed_model_capabilities(
        &self,
        status: &ModelCapabilitiesStatus,
        removed: &[String],
    ) -> anyhow::Result<()> {
        self.replace_seed_model_capabilities_for_platform(Platform::Claude, status, removed)
            .await
    }

    pub async fn replace_seed_model_capabilities_for_platform(
        &self,
        platform: Platform,
        status: &ModelCapabilitiesStatus,
        removed: &[String],
    ) -> anyhow::Result<()> {
        if !removed.is_empty() {
            sqlx::query(
                "DELETE FROM model_capabilities WHERE source = $1 AND model = ANY($2::text[]) AND platform = $3",
            )
            .bind(
                crate::platform::registry().iter().find(|adapter| adapter.platform() == platform)
                    .map(|adapter| adapter.model_rules().seed_source()).unwrap_or("unavailable"),
            )
            .bind(removed)
            .bind(platform.as_str())
            .execute(&self.pool)
            .await?;
        }
        self.save_model_capabilities_status_for_platform(platform, status)
            .await
    }

    pub async fn delete_manual_model(&self, model: &str) -> anyhow::Result<bool> {
        self.delete_manual_model_for_platform(Platform::Claude, model)
            .await
    }

    pub async fn delete_manual_model_for_platform(
        &self,
        platform: Platform,
        model: &str,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(
            "DELETE FROM model_capabilities WHERE model = $1 AND source = $2 AND platform = $3",
        )
        .bind(model)
        .bind(MANUAL_SOURCE)
        .bind(platform.as_str())
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() > 0 {
            sqlx::query(
                "DELETE FROM model_pricing WHERE model = $1 AND source = $2 AND platform = $3",
            )
            .bind(model)
            .bind(MANUAL_PRICING_SOURCE)
            .bind(platform.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }
}

fn catalog_sync_status_id(platform: Platform) -> &'static str {
    if platform == Platform::Claude {
        "default"
    } else {
        platform.as_str()
    }
}

/// One stored route scenario: a named snapshot of route rules (see admin route scenarios).
#[derive(Debug, Clone)]
pub struct RouteScenarioRow {
    pub id: u64,
    pub name: String,
    pub description: Option<String>,
    pub content: serde_json::Value,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub(super) fn route_scenario_from_row(
    row: sqlx::postgres::PgRow,
) -> anyhow::Result<RouteScenarioRow> {
    Ok(RouteScenarioRow {
        id: row.try_get::<i64, _>("id")? as u64,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        content: row.try_get("content")?,
        revision: row.try_get::<i64, _>("revision")?.max(0) as u64,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
#[path = "g1_catalog_tests.rs"]
mod g1_catalog_tests;
