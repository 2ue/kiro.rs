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
