use super::*;

async fn store() -> Option<Arc<PostgresStore>> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(url);
    Some(Arc::new(
        PostgresStore::connect_test(&config).await.unwrap(),
    ))
}

async fn apply_platform_sql(store: &PostgresStore) {
    let mut tx = store.pool().begin().await.unwrap();
    execute_sql_statements_in_tx(&mut tx, PLATFORM_GEMINI_CATALOG_V1_SQL)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[test]
fn platform_schema_guard_distinguishes_old_or_weakened_checks() {
    assert_ne!(
        canonical_platform_check_expression("platform = 'claude'::text"),
        canonical_platform_check_expression(TWO_PLATFORM_CHECK_EXPRESSION)
    );
    assert_ne!(
        canonical_platform_check_expression(
            &PLATFORM_ACCOUNT_AUTH_CHECK_EXPRESSION
                .replace("AND NOT append_beta_query", "OR NOT append_beta_query")
        ),
        canonical_platform_check_expression(PLATFORM_ACCOUNT_AUTH_CHECK_EXPRESSION)
    );
    assert!(!PLATFORM_GEMINI_CATALOG_V1_SQL.contains("UPDATE usage_records"));
    assert!(!PLATFORM_GEMINI_CATALOG_V1_SQL.contains("UPDATE usage_rollup"));
    assert!(!PLATFORM_GEMINI_CATALOG_V1_SQL.contains("VALIDATE CONSTRAINT"));
}

#[tokio::test]
async fn platform_schema_preserves_all_claude_combinations_and_rejects_cross_platform_fields() {
    let Some(store) = store().await else { return };
    for auth in ["bearer", "x_api_key"] {
        for header in ["generic", "anthropic_passthrough", "claude_code_mimic"] {
            for beta in [false, true] {
                sqlx::query("INSERT INTO accounts (name, base_url, api_key, platform, auth_type, header_profile, append_beta_query) VALUES ($1, 'https://example.com', 'fixture', 'claude', $2, $3, $4)")
                    .bind(format!("claude-{auth}-{header}-{beta}"))
                    .bind(auth).bind(header).bind(beta).execute(store.pool()).await.unwrap();
            }
        }
    }
    for auth in ["x_goog_api_key", "query_key", "bearer"] {
        sqlx::query("INSERT INTO accounts (name, base_url, api_key, platform, auth_type, header_profile, append_beta_query) VALUES ($1, 'https://example.com', 'fixture', 'gemini', $2, 'generic', false)")
            .bind(format!("gemini-{auth}")).bind(auth).execute(store.pool()).await.unwrap();
    }
    for (platform, auth, header, beta) in [
        ("unknown", "bearer", "generic", false),
        ("claude", "x_goog_api_key", "generic", false),
        ("claude", "query_key", "generic", false),
        ("claude", "bearer", "unknown", false),
        ("gemini", "x_api_key", "generic", false),
        ("gemini", "bearer", "anthropic_passthrough", false),
        ("gemini", "bearer", "claude_code_mimic", false),
        ("gemini", "bearer", "generic", true),
    ] {
        assert!(sqlx::query("INSERT INTO accounts (name, base_url, api_key, platform, auth_type, header_profile, append_beta_query) VALUES ('invalid', 'https://example.com', 'fixture', $1, $2, $3, $4)")
            .bind(platform).bind(auth).bind(header).bind(beta).execute(store.pool()).await.is_err());
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, 15);
    store
        .verify_required_schema_compatibility(false)
        .await
        .unwrap();
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_schema_upgrade_preserves_legacy_json_catalog_data_and_old_checksums() {
    let Some(store) = store().await else { return };
    sqlx::query("INSERT INTO model_capabilities (model, display_name, source) VALUES ('same-model', 'Legacy model', 'manual')")
        .execute(store.pool()).await.unwrap();
    sqlx::query("INSERT INTO model_pricing (model, input_cost_per_token, output_cost_per_token, cache_creation_input_token_cost, cache_read_input_token_cost, source, source_url) VALUES ('same-model', 1, 2, 3, 4, 'manual', 'fixture')")
        .execute(store.pool()).await.unwrap();
    let usage: UsageRecord = serde_json::from_value(serde_json::json!({
        "id":"g1-legacy", "createdAt":Utc::now().to_rfc3339(),
        "endpoint":"/claude/v1/messages", "stream":false, "model":"same-model",
        "status":"success", "usageSource":"upstream_metadata",
        "totalInputTokens":10, "compatInputTokens":10, "billableInputTokens":10,
        "outputTokens":2, "cacheReadInputTokens":0, "cacheCreationInputTokens":0,
        "cacheCreation5mInputTokens":0, "cacheCreation1hInputTokens":0,
        "durationMs":1, "simulated":false, "externalAttempts":[]
    }))
    .unwrap();
    let mut tx = store.pool().begin().await.unwrap();
    upsert_usage_record_in_tx(&mut tx, &usage).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE usage_records SET data=$2, structured_version=0 WHERE id='g1-legacy'")
        .bind(&usage.id)
        .bind(serde_json::to_value(&usage).unwrap())
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE usage_records SET legacy_platform_present=false WHERE id = 'g1-legacy'")
        .execute(store.pool())
        .await
        .unwrap();
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT data FROM usage_records WHERE id = 'g1-legacy'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    let checksums: Vec<(String, String)> = sqlx::query_as(
        "SELECT version, checksum FROM schema_migrations WHERE version <> $1 ORDER BY version",
    )
    .bind(PLATFORM_GEMINI_CATALOG_V1_VERSION)
    .fetch_all(store.pool())
    .await
    .unwrap();
    sqlx::raw_sql(
        "ALTER TABLE accounts DROP CONSTRAINT accounts_platform_auth_check;
        ALTER TABLE accounts DROP CONSTRAINT accounts_platform_check;
        ALTER TABLE accounts ADD CONSTRAINT accounts_platform_check CHECK (platform IN ('claude'));
        ALTER TABLE usage_records DROP CONSTRAINT usage_records_platform_check;
        ALTER TABLE model_capabilities DROP COLUMN platform;
        ALTER TABLE model_capabilities ADD PRIMARY KEY (model);
        ALTER TABLE model_pricing DROP COLUMN platform;
        ALTER TABLE model_pricing ADD PRIMARY KEY (model);
        ALTER TABLE model_pricing DROP COLUMN tier_threshold_tokens;
        ALTER TABLE model_pricing DROP COLUMN input_cost_per_token_above_threshold;
        ALTER TABLE model_pricing DROP COLUMN output_cost_per_token_above_threshold;
        ALTER TABLE model_pricing DROP COLUMN cache_read_input_token_cost_above_threshold;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("DELETE FROM schema_migrations WHERE version = $1")
        .bind(PLATFORM_GEMINI_CATALOG_V1_VERSION)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(
        store
            .verify_required_schema_compatibility(false)
            .await
            .is_err()
    );
    store.migrate_with_options(false).await.unwrap();
    store.migrate_with_options(false).await.unwrap();
    store
        .verify_required_schema_compatibility(false)
        .await
        .unwrap();
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT data FROM usage_records WHERE id = 'g1-legacy'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(after, before);
    let after_checksums: Vec<(String, String)> = sqlx::query_as(
        "SELECT version, checksum FROM schema_migrations WHERE version <> $1 ORDER BY version",
    )
    .bind(PLATFORM_GEMINI_CATALOG_V1_VERSION)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(after_checksums, checksums);
    let legacy: (String, f64, Option<i32>, Option<f64>) = sqlx::query_as("SELECT platform, input_cost_per_token, tier_threshold_tokens, input_cost_per_token_above_threshold FROM model_pricing WHERE model = 'same-model'")
        .fetch_one(store.pool()).await.unwrap();
    assert_eq!(legacy, ("claude".to_string(), 1.0, None, None));
    sqlx::query("INSERT INTO model_capabilities (platform, model, display_name, source) VALUES ('gemini', 'same-model', 'Other model', 'manual')")
        .execute(store.pool()).await.unwrap();
    sqlx::query("INSERT INTO model_pricing (platform, model, input_cost_per_token, output_cost_per_token, cache_creation_input_token_cost, cache_read_input_token_cost, source, source_url, tier_threshold_tokens, input_cost_per_token_above_threshold) VALUES ('gemini', 'same-model', 1, 2, 0, 4, 'manual', 'fixture', 200000, 2)")
        .execute(store.pool()).await.unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing WHERE model = 'same-model'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(count, 2);
    apply_platform_sql(&store).await;
    store
        .verify_required_schema_compatibility(false)
        .await
        .unwrap();
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn platform_schema_guard_rejects_partial_keys_types_defaults_and_stale_checks() {
    let Some(store) = store().await else { return };
    for (change, expected) in [
        (
            "ALTER TABLE model_pricing DROP CONSTRAINT model_pricing_pkey; ALTER TABLE model_pricing ADD PRIMARY KEY (model)",
            "model_pricing.primary_key",
        ),
        (
            "ALTER TABLE model_capabilities DROP CONSTRAINT model_capabilities_pkey; ALTER TABLE model_capabilities ADD PRIMARY KEY (model)",
            "model_capabilities.primary_key",
        ),
        (
            "ALTER TABLE model_pricing ALTER COLUMN tier_threshold_tokens TYPE bigint",
            "tier_threshold_tokens.type/default/nullability",
        ),
        (
            "ALTER TABLE model_pricing ALTER COLUMN input_cost_per_token_above_threshold SET DEFAULT 0",
            "input_cost_per_token_above_threshold.type/default/nullability",
        ),
        (
            "ALTER TABLE accounts DROP CONSTRAINT accounts_platform_check; ALTER TABLE accounts ADD CONSTRAINT accounts_platform_check CHECK (platform IN ('claude'))",
            "accounts_platform_check.definition",
        ),
        (
            "ALTER TABLE accounts DROP CONSTRAINT accounts_platform_auth_check; ALTER TABLE accounts ADD CONSTRAINT accounts_platform_auth_check CHECK (true)",
            "accounts_platform_auth_check.definition",
        ),
        (
            "ALTER TABLE accounts DROP CONSTRAINT accounts_platform_check; ALTER TABLE accounts ADD CONSTRAINT accounts_platform_check CHECK (platform IN ('claude', 'gemini')) NOT VALID",
            "accounts_platform_check.definition/validation",
        ),
        (
            "ALTER TABLE usage_records DROP CONSTRAINT usage_records_platform_check; ALTER TABLE usage_records ADD CONSTRAINT usage_records_platform_check CHECK (platform IN ('claude')) NOT VALID",
            "usage_records_platform_check.definition",
        ),
    ] {
        sqlx::raw_sql(change).execute(store.pool()).await.unwrap();
        let error = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{expected}: {error}");
        sqlx::raw_sql("ALTER TABLE model_pricing ALTER COLUMN tier_threshold_tokens TYPE integer; ALTER TABLE model_pricing ALTER COLUMN input_cost_per_token_above_threshold DROP DEFAULT")
            .execute(store.pool()).await.unwrap();
        apply_platform_sql(&store).await;
        store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap();
    }
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn frozen_migrations_accept_old_windows_checksums_but_reject_content_changes() {
    let Some(store) = store().await else { return };
    let scripts = [
        (
            PLATFORM_GEMINI_CATALOG_V1_VERSION,
            PLATFORM_GEMINI_CATALOG_V1_SQL,
        ),
        (
            "usage-platform-cleanup-v1",
            include_str!("sql/migrations/usage_platform_cleanup_v1.sql"),
        ),
        (
            "usage-platform-rollups-v1",
            include_str!("sql/migrations/usage_platform_rollups_v1.sql"),
        ),
    ];
    for (version, sql) in scripts {
        assert!(!sql.contains('\r'));
        let checksum = sha256_hex(&sql.replace('\n', "\r\n"));
        assert!(!legacy_crlf_checksum_matches(
            "another-migration",
            sql,
            &checksum
        ));
        let changed = sqlx::query("UPDATE schema_migrations SET checksum=$2 WHERE version=$1")
            .bind(version)
            .bind(checksum)
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
    store.migrate_with_options(false).await.unwrap();
    for (version, sql) in scripts {
        let recorded: String =
            sqlx::query_scalar("SELECT checksum FROM schema_migrations WHERE version=$1")
                .bind(version)
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(recorded, sha256_hex(&sql.replace('\n', "\r\n")));
    }
    let altered = format!("{PLATFORM_GEMINI_CATALOG_V1_SQL}\nSELECT 1;");
    sqlx::query("UPDATE schema_migrations SET checksum=$2 WHERE version=$1")
        .bind(PLATFORM_GEMINI_CATALOG_V1_VERSION)
        .bind(sha256_hex(&altered))
        .execute(store.pool())
        .await
        .unwrap();
    let err = store.migrate_with_options(false).await.unwrap_err();
    assert!(err.to_string().contains("checksum mismatch"), "{err}");
    store.drop_test_schema().await.unwrap();
}
