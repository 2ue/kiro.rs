use super::*;

fn item(platform: Platform) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        listed: true,
        model: "shared-model".to_string(),
        display_name: "Shared".to_string(),
        description: None,
        max_input_tokens: Some(100),
        max_output_tokens: Some(10),
        supports_prompt_caching: Some(true),
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(MANUAL_SOURCE.to_string()),
    }
}

fn price(input: f64) -> ModelPricing {
    ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: 1.0,
        tier_threshold_tokens: Some(200_000),
        input_cost_per_token_above_threshold: Some(input * 2.0),
        ..ModelPricing::default()
    }
}

#[tokio::test]
async fn g1_postgres_catalog_partition_roundtrip_delete_and_sync_isolation() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    let store = PostgresStore::connect_test(&config).await.unwrap();
    let result: anyhow::Result<()> = async {
        store
            .save_manual_model_for_platform(
                Platform::Claude,
                &item(Platform::Claude),
                Some(price(1.0)),
                false,
            )
            .await?;
        store
            .save_manual_model_for_platform(
                Platform::Gemini,
                &item(Platform::Gemini),
                Some(price(9.0)),
                false,
            )
            .await?;
        let claude = store
            .load_pricing_status_for_platform(Platform::Claude)
            .await?
            .unwrap();
        let gemini = store
            .load_pricing_status_for_platform(Platform::Gemini)
            .await?
            .unwrap();
        assert_eq!(claude.models[0].pricing.input_cost_per_token, 1.0);
        assert_eq!(gemini.models[0].pricing.input_cost_per_token, 9.0);
        assert_eq!(
            gemini.models[0]
                .pricing
                .input_cost_per_token_above_threshold,
            Some(18.0)
        );
        assert_eq!(
            gemini.models[0].pricing.cache_creation_1h_input_token_cost,
            0.0
        );
        let mut claude_sync = claude.clone();
        claude_sync.source = "claude-sync".to_string();
        claude_sync.last_error = Some("claude-only".to_string());
        store
            .save_pricing_status_for_platform(Platform::Claude, &claude_sync)
            .await?;
        let mut gemini_sync = gemini.clone();
        gemini_sync.source = "gemini-sync".to_string();
        gemini_sync.last_error = Some("gemini-only".to_string());
        store
            .save_pricing_status_for_platform(Platform::Gemini, &gemini_sync)
            .await?;
        assert_eq!(
            store
                .load_pricing_status_for_platform(Platform::Claude)
                .await?
                .unwrap()
                .last_error
                .as_deref(),
            Some("claude-only")
        );
        assert_eq!(
            store
                .load_pricing_status_for_platform(Platform::Gemini)
                .await?
                .unwrap()
                .last_error
                .as_deref(),
            Some("gemini-only")
        );

        let mut empty = store
            .load_model_capabilities_status_for_platform(Platform::Gemini)
            .await?
            .unwrap();
        empty.models.clear();
        empty.model_count = 0;
        store
            .save_model_capabilities_status_for_platform(Platform::Gemini, &empty)
            .await?;
        assert_eq!(
            store
                .load_model_capabilities_status_for_platform(Platform::Claude)
                .await?
                .unwrap()
                .models
                .len(),
            1
        );
        assert!(
            store
                .delete_manual_model_for_platform(Platform::Gemini, "shared-model")
                .await?
        );
        assert_eq!(
            store
                .load_model_capabilities_status_for_platform(Platform::Claude)
                .await?
                .unwrap()
                .models
                .len(),
            1
        );
        assert_eq!(
            store
                .load_pricing_status_for_platform(Platform::Claude)
                .await?
                .unwrap()
                .models
                .len(),
            1
        );
        assert!(
            store
                .load_pricing_status_for_platform(Platform::Gemini)
                .await?
                .unwrap()
                .models
                .is_empty()
        );

        store
            .promote_account_models_for_platform(
                Platform::Gemini,
                &["models/discovered".to_string()],
            )
            .await?;
        let gemini_models = store
            .load_model_capabilities_status_for_platform(Platform::Gemini)
            .await?
            .unwrap();
        assert_eq!(gemini_models.models.len(), 1);
        assert_eq!(gemini_models.models[0].model, "discovered");
        assert_eq!(gemini_models.models[0].max_input_tokens, None);
        assert_eq!(gemini_models.models[0].max_output_tokens, None);
        assert!(!gemini_models.models[0].listed);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

async fn test_store() -> Option<PostgresStore> {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return None;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    Some(PostgresStore::connect_test(&config).await.unwrap())
}

fn entry(platform: Platform, model: &str, source: &str) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform,
        listed: true,
        model: model.to_string(),
        display_name: model.to_string(),
        description: None,
        max_input_tokens: Some(100),
        max_output_tokens: Some(10),
        supports_prompt_caching: None,
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(source.to_string()),
    }
}

fn builtin(platform: Platform) -> ModelCapabilitiesStatus {
    crate::models::catalog::ModelCapabilitiesCatalog::seed_status_for_platform(platform)
}

fn sorted_ids(status: &ModelCapabilitiesStatus) -> Vec<String> {
    let mut ids = status
        .models
        .iter()
        .map(|item| item.model.clone())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

async fn stored(store: &PostgresStore, platform: Platform) -> ModelCapabilitiesStatus {
    store
        .load_model_capabilities_status_for_platform(platform)
        .await
        .unwrap()
        .expect("这个平台的清单已经写入过")
}

/// 第一次启动写入内置模型表；之后每次启动读到的都是库里那份，管理员删掉的内置模型不会被补回来。
#[tokio::test]
async fn first_start_seeds_the_builtin_table_and_later_starts_keep_what_the_admin_left() {
    let Some(store) = test_store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        for platform in Platform::ALL {
            assert!(
                !store
                    .model_catalog_initialized_for_platform(platform)
                    .await?
            );
            let first = store
                .load_or_init_model_catalog_for_platform(platform)
                .await?;
            assert_eq!(sorted_ids(&first), sorted_ids(&builtin(platform)));
            assert!(first.models.iter().all(|item| item.platform == platform));
            assert!(
                store
                    .model_catalog_initialized_for_platform(platform)
                    .await?
            );
            assert_eq!(
                sorted_ids(&stored(&store, platform).await),
                sorted_ids(&builtin(platform))
            );
        }

        let source = builtin(Platform::Claude).source;
        let removed = store
            .remove_models_for_platform(
                Platform::Claude,
                &["claude-opus-5-5".to_string(), "not-in-the-list".to_string()],
                &source,
            )
            .await?;
        assert_eq!(removed, vec!["claude-opus-5-5"]);
        store
            .save_manual_model_for_platform(
                Platform::Claude,
                &entry(Platform::Claude, "provider-custom", MANUAL_SOURCE),
                None,
                false,
            )
            .await?;

        // 重启两次：内置的 opus-5-5 一直不在，自己加的一直在。
        for _ in 0..2 {
            let restarted = store
                .load_or_init_model_catalog_for_platform(Platform::Claude)
                .await?;
            let ids = sorted_ids(&restarted);
            assert!(!ids.contains(&"claude-opus-5-5".to_string()));
            assert!(ids.contains(&"provider-custom".to_string()));
            assert_eq!(ids.len(), builtin(Platform::Claude).models.len());
        }
        // 另一个平台不受影响。
        assert_eq!(
            sorted_ids(&stored(&store, Platform::Gemini).await),
            sorted_ids(&builtin(Platform::Gemini))
        );
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

/// 清空后的清单（不限制模型）重启后仍是空的，不会回到内置模型表；一个个删到空也一样。
#[tokio::test]
async fn an_emptied_list_stays_empty_across_restarts() {
    let Some(store) = test_store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        // 整体清空。
        let mut claude = store
            .load_or_init_model_catalog_for_platform(Platform::Claude)
            .await?;
        let before = claude.models.len();
        claude.models.clear();
        claude.model_count = 0;
        claude.available = false;
        let removed = store
            .replace_model_catalog_for_platform(Platform::Claude, &claude)
            .await?;
        assert_eq!(removed.len(), before);
        assert!(stored(&store, Platform::Claude).await.models.is_empty());
        assert!(
            store
                .model_catalog_initialized_for_platform(Platform::Claude)
                .await?
        );
        for _ in 0..2 {
            assert!(
                store
                    .load_or_init_model_catalog_for_platform(Platform::Claude)
                    .await?
                    .models
                    .is_empty(),
                "清空后的清单重启不应回到内置模型表"
            );
        }

        // 一个个删到空：这个平台此前从没整体写入过，删除时也要留下状态行。
        store
            .save_manual_model_for_platform(
                Platform::Gemini,
                &entry(Platform::Gemini, "only-one", MANUAL_SOURCE),
                None,
                false,
            )
            .await?;
        assert!(
            !store
                .model_catalog_initialized_for_platform(Platform::Gemini)
                .await?
        );
        assert_eq!(
            store
                .remove_models_for_platform(
                    Platform::Gemini,
                    &["only-one".to_string()],
                    "gemini-seed"
                )
                .await?,
            vec!["only-one"]
        );
        assert!(
            store
                .model_catalog_initialized_for_platform(Platform::Gemini)
                .await?
        );
        assert!(
            store
                .load_or_init_model_catalog_for_platform(Platform::Gemini)
                .await?
                .models
                .is_empty()
        );
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

/// 整体替换：不在新清单里的条目不论来源都删掉，它们的手动价格一并删掉；留下的条目价格不动。
#[tokio::test]
async fn replace_drops_entries_of_every_source_and_their_manual_prices() {
    let Some(store) = test_store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let mut status = store
            .load_or_init_model_catalog_for_platform(Platform::Claude)
            .await?;
        for model in ["priced-custom", "kept-custom"] {
            store
                .save_manual_model_for_platform(
                    Platform::Claude,
                    &entry(Platform::Claude, model, MANUAL_SOURCE),
                    Some(price(1.0)),
                    false,
                )
                .await?;
        }
        // Gemini 有一个同名条目和价格：不该被 Claude 的替换波及。
        store
            .save_manual_model_for_platform(
                Platform::Gemini,
                &entry(Platform::Gemini, "priced-custom", MANUAL_SOURCE),
                Some(price(9.0)),
                false,
            )
            .await?;

        let mut hidden_opus = status
            .models
            .iter()
            .find(|item| item.model == "claude-opus-5")
            .cloned()
            .unwrap();
        hidden_opus.listed = false;
        status.models = vec![
            hidden_opus,
            entry(Platform::Claude, "kept-custom", MANUAL_SOURCE),
            entry(Platform::Claude, "brand-new", MANUAL_SOURCE),
        ];
        status.model_count = status.models.len();
        let mut removed = store
            .replace_model_catalog_for_platform(Platform::Claude, &status)
            .await?;
        removed.sort();
        assert!(removed.contains(&"priced-custom".to_string()));
        assert!(removed.contains(&"claude-opus-5-5".to_string()));
        assert!(!removed.contains(&"kept-custom".to_string()));
        assert!(!removed.contains(&"claude-opus-5".to_string()));

        let after = stored(&store, Platform::Claude).await;
        assert_eq!(
            sorted_ids(&after),
            vec!["brand-new", "claude-opus-5", "kept-custom"]
        );
        let opus = after
            .models
            .iter()
            .find(|item| item.model == "claude-opus-5")
            .unwrap();
        assert!(!opus.listed, "替换时带上的“列出”开关要落库");
        assert_eq!(opus.source.as_deref(), Some("anthropic-seed"));

        let prices = store
            .load_pricing_status_for_platform(Platform::Claude)
            .await?
            .unwrap();
        let priced = prices
            .models
            .iter()
            .map(|item| item.model.as_str())
            .collect::<Vec<_>>();
        assert!(priced.contains(&"kept-custom"), "{priced:?}");
        assert!(!priced.contains(&"priced-custom"), "{priced:?}");
        let gemini_prices = store
            .load_pricing_status_for_platform(Platform::Gemini)
            .await?
            .unwrap();
        assert_eq!(gemini_prices.models.len(), 1);
        assert_eq!(gemini_prices.models[0].model, "priced-custom");
        assert_eq!(
            sorted_ids(&stored(&store, Platform::Gemini).await),
            vec!["priced-custom"]
        );

        // 单独删除同样带走手动价格。
        assert_eq!(
            store
                .remove_models_for_platform(
                    Platform::Claude,
                    &["kept-custom".to_string()],
                    &after.source
                )
                .await?,
            vec!["kept-custom"]
        );
        assert!(
            store
                .load_pricing_status_for_platform(Platform::Claude)
                .await?
                .is_none_or(|prices| prices.models.iter().all(|item| item.model != "kept-custom"))
        );
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

/// 旧版本改单个条目（比如关掉“列出”）只会留下零散的行、没有状态行：这不算一份完整清单，
/// 启动时补齐内置模型表，已有的行原样保留。
#[tokio::test]
async fn rows_left_by_single_entry_edits_are_completed_with_the_builtin_table_once() {
    let Some(store) = test_store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let mut hidden = builtin(Platform::Gemini)
            .models
            .into_iter()
            .find(|item| item.model == "gemini-4-carbon")
            .unwrap();
        hidden.listed = false;
        store
            .save_manual_model_for_platform(Platform::Gemini, &hidden, None, false)
            .await?;
        store
            .save_manual_model_for_platform(
                Platform::Gemini,
                &entry(Platform::Gemini, "relay-only", MANUAL_SOURCE),
                None,
                false,
            )
            .await?;
        assert!(
            !store
                .model_catalog_initialized_for_platform(Platform::Gemini)
                .await?
        );

        let completed = store
            .load_or_init_model_catalog_for_platform(Platform::Gemini)
            .await?;
        assert_eq!(
            completed.models.len(),
            builtin(Platform::Gemini).models.len() + 1
        );
        let carbon = completed
            .models
            .iter()
            .find(|item| item.model == "gemini-4-carbon")
            .unwrap();
        assert!(!carbon.listed, "用户关掉的“列出”不能被内置表覆盖");
        assert!(
            completed
                .models
                .iter()
                .any(|item| item.model == "relay-only")
        );
        assert!(
            store
                .model_catalog_initialized_for_platform(Platform::Gemini)
                .await?
        );

        // 补齐只发生一次：之后删掉的内置模型不会再回来。
        store
            .remove_models_for_platform(
                Platform::Gemini,
                &["gemini-4-hydrogen".to_string()],
                &completed.source,
            )
            .await?;
        let restarted = store
            .load_or_init_model_catalog_for_platform(Platform::Gemini)
            .await?;
        assert_eq!(restarted.models.len(), completed.models.len() - 1);
        assert!(
            restarted
                .models
                .iter()
                .all(|item| item.model != "gemini-4-hydrogen")
        );
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

/// 早期版本存下的 `built-in` 目录在启动时换成当前内置模型表，手动添加的条目保留。
#[tokio::test]
async fn legacy_built_in_catalog_is_replaced_by_the_current_builtin_table() {
    let Some(store) = test_store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let legacy = ModelCapabilitiesStatus {
            available: true,
            source: "built-in".to_string(),
            model_count: 2,
            last_synced_at: None,
            last_error: None,
            models: vec![
                entry(Platform::Claude, "claude-legacy-model", "built-in"),
                entry(Platform::Claude, "manual-kept", MANUAL_SOURCE),
            ],
        };
        store
            .save_model_capabilities_status_for_platform(Platform::Claude, &legacy)
            .await?;
        let refreshed = store
            .load_or_init_model_catalog_for_platform(Platform::Claude)
            .await?;
        let ids = sorted_ids(&refreshed);
        assert!(!ids.contains(&"claude-legacy-model".to_string()));
        assert!(ids.contains(&"manual-kept".to_string()));
        assert!(ids.contains(&"claude-opus-5-5".to_string()));
        assert_eq!(ids.len(), builtin(Platform::Claude).models.len() + 1);
        let after = stored(&store, Platform::Claude).await;
        assert_eq!(after.source, builtin(Platform::Claude).source);
        assert_eq!(sorted_ids(&after), ids);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}
