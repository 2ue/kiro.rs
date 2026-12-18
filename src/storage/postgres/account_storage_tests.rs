use super::*;
use serde_json::{Value, json};

async fn test_store() -> Option<PostgresStore> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(url);
    Some(PostgresStore::connect_test(&config).await.unwrap())
}

async fn insert_legacy_account(store: &PostgresStore, name: &str, api_key: &str) -> Value {
    let id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO accounts (name, base_url, api_key, platform, auth_type)
        VALUES ($1, 'https://upstream.example/v1', $2, 'claude', 'bearer')
        RETURNING id
        "#,
    )
    .bind(name)
    .bind(api_key)
    .fetch_one(store.pool())
    .await
    .unwrap();
    sqlx::query_scalar("SELECT to_jsonb(a) FROM accounts a WHERE id = $1")
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap()
}

async fn assert_secret_state(store: &PostgresStore, name: &str, expected: &str) {
    let legacy_secret: String = sqlx::query_scalar("SELECT api_key FROM accounts WHERE name=$1")
        .bind(name)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(legacy_secret.is_empty());

    let normalized_secret: String = sqlx::query_scalar(
        r#"
        SELECT c.secret_value
        FROM accounts a JOIN target_credentials c ON c.target_id = a.id
        WHERE a.name = $1
        "#,
    )
    .bind(name)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(normalized_secret, expected);
}

#[tokio::test]
async fn configuration_imports_store_credentials_in_relations_and_exports_them() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号凭据关系存储测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let original_name = format!("legacy-{suffix}");
    let original = insert_legacy_account(&store, &original_name, "legacy-secret").await;

    store
        .replace_configuration_transaction(&Config::default(), &[original.clone()], &[], &[], &[])
        .await
        .unwrap();
    assert_secret_state(&store, &original_name, "legacy-secret").await;

    let replacement_name = format!("replacement-{suffix}");
    let mut replacement = original;
    replacement["name"] = json!(replacement_name);
    replacement["api_key"] = json!("replacement-secret");
    store
        .replace_current_configuration_transaction(
            &Config::default(),
            &[replacement],
            &[],
            &[],
            &[],
        )
        .await
        .unwrap();
    assert_secret_state(&store, &replacement_name, "replacement-secret").await;

    let exported = store.export_current_configuration().await.unwrap();
    let exported_account = exported["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|account| account["name"] == replacement_name)
        .unwrap();
    assert_eq!(exported_account["api_key"], "replacement-secret");

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn configuration_import_rejects_empty_credentials_without_replacing_existing_state() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号凭据回滚测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("preserved-{suffix}");
    let account = insert_legacy_account(&store, &name, "preserved-secret").await;
    store
        .replace_current_configuration_transaction(
            &Config::default(),
            &[account.clone()],
            &[],
            &[],
            &[],
        )
        .await
        .unwrap();

    let mut invalid = account;
    invalid["name"] = json!(format!("invalid-{suffix}"));
    invalid["api_key"] = json!("");
    assert!(
        store
            .replace_current_configuration_transaction(
                &Config::default(),
                &[invalid],
                &[],
                &[],
                &[],
            )
            .await
            .is_err()
    );

    assert_secret_state(&store, &name, "preserved-secret").await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts WHERE name LIKE $1")
        .bind(format!("%{suffix}"))
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn normalized_account_import_writes_route_rules_and_legacy_fields_relationally() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号直接关系导入测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let request = json!({
        "id": 991,
        "name": format!("normalized-import-{suffix}"),
        "baseUrl": "https://upstream.example/v1",
        "apiKey": "normalized-import-secret",
        "routeRules": ["/Claude/CC", "/claude/ha"],
        "overrides": {"futureOption": {"mode": "preserve"}},
        "normalizeModelVersionDots": true
    });
    store
        .replace_current_configuration_transaction(&Config::default(), &[request], &[], &[], &[])
        .await
        .unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM accounts WHERE name=$1")
        .bind(format!("normalized-import-{suffix}"))
        .fetch_one(store.pool())
        .await
        .unwrap();

    let legacy: (String, serde_json::Value, serde_json::Value) =
        sqlx::query_as("SELECT api_key, route_rules, overrides FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(legacy.0, "");
    assert_eq!(legacy.1, json!([]));
    assert_eq!(legacy.2, json!({}));

    let account = store.get_account(id as u64, false).await.unwrap().unwrap();
    assert_eq!(
        account.route_rules,
        vec!["/claude/cc".to_owned(), "/claude/ha".to_owned()]
    );
    assert_eq!(account.api_key.as_deref(), Some("normalized-import-secret"));
    assert_eq!(
        account.overrides.legacy_fields["futureOption"],
        json!({"mode": "preserve"})
    );
    let stored_rules: Vec<String> = sqlx::query_scalar(
        "SELECT array_agg(route_pattern ORDER BY position) FROM target_route_rules WHERE target_id=$1",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        stored_rules,
        vec!["/claude/cc".to_owned(), "/claude/ha".to_owned()]
    );
    let normalize_version_dots: bool = sqlx::query_scalar(
        "SELECT normalize_version_dots FROM target_model_settings WHERE target_id=$1",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(normalize_version_dots);

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_field_updates_preserve_relation_credentials() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号关系更新凭据保留测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("field-update-{suffix}");
    let account = insert_legacy_account(&store, &name, "stable-secret").await;
    store
        .replace_current_configuration_transaction(&Config::default(), &[account], &[], &[], &[])
        .await
        .unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM accounts WHERE name=$1")
        .bind(&name)
        .fetch_one(store.pool())
        .await
        .unwrap();

    store.set_account_enabled(id as u64, false).await.unwrap();
    assert_secret_state(&store, &name, "stable-secret").await;
    assert!(
        !store
            .get_account(id as u64, false)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );

    store
        .set_account_supported_models(id as u64, vec!["claude-test-model".to_string()])
        .await
        .unwrap();
    assert_secret_state(&store, &name, "stable-secret").await;
    let updated = store.get_account(id as u64, false).await.unwrap().unwrap();
    assert_eq!(updated.supported_models, ["claude-test-model"]);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn legacy_overrides_migrate_to_typed_and_lossless_legacy_fields() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号旧覆盖项迁移测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("legacy-overrides-{suffix}");
    let account = insert_legacy_account(&store, &name, "legacy-secret").await;
    let id = account["id"].as_i64().unwrap();
    let legacy = json!({
        "requestTimeoutSecs": 123,
        "samePoolRetryCount": 11,
        "futureOption": {"mode": "preserve", "enabled": true}
    });
    sqlx::query("UPDATE accounts SET overrides=$2, route_rules=$3 WHERE id=$1")
        .bind(id)
        .bind(&legacy)
        .bind(json!(["/Claude/CC", "/claude/ha"]))
        .execute(store.pool())
        .await
        .unwrap();

    assert_eq!(
        store.sync_accounts_to_normalized_storage().await.unwrap(),
        1
    );
    let account = store.get_account(id as u64, false).await.unwrap().unwrap();
    assert_eq!(account.overrides.request_timeout_secs, Some(123));
    assert_eq!(
        account.route_rules,
        vec!["/claude/cc".to_owned(), "/claude/ha".to_owned()]
    );
    assert_eq!(account.overrides.same_pool_retry_count, None);
    assert_eq!(
        account.overrides.legacy_fields["samePoolRetryCount"],
        json!(11)
    );
    assert_eq!(
        account.overrides.legacy_fields["futureOption"],
        json!({"mode": "preserve", "enabled": true})
    );

    let typed_timeout: Option<i64> = sqlx::query_scalar(
        "SELECT request_timeout_secs FROM target_transport_settings WHERE target_id=$1",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(typed_timeout, Some(123));
    let legacy_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM target_legacy_fields WHERE target_id=$1 AND source_field='overrides'",
    )
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(legacy_rows, 2);
    let route_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM target_route_rules WHERE target_id=$1")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(route_rows, 2);
    let old_payload: serde_json::Value =
        sqlx::query_scalar("SELECT overrides FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(old_payload, json!({}));

    sqlx::query(
        "INSERT INTO target_legacy_fields(target_id,source_field,field_name,raw_value) VALUES($1,'overrides','requestTimeoutSecs','999') ON CONFLICT(target_id,source_field,field_name) DO UPDATE SET raw_value=EXCLUDED.raw_value",
    )
    .bind(id)
    .execute(store.pool())
    .await
    .unwrap();

    let projection: serde_json::Value =
        sqlx::query_scalar("SELECT overrides FROM account_export_projection WHERE id=$1")
            .bind(id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(projection["requestTimeoutSecs"], json!(123));
    assert_eq!(projection["samePoolRetryCount"], json!(11));
    assert_eq!(
        projection["futureOption"],
        json!({"mode":"preserve","enabled":true})
    );

    let exported = store.export_current_configuration().await.unwrap();
    let exported_account = exported["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap();
    assert_eq!(exported_account["api_key"], "legacy-secret");
    assert_eq!(
        exported_account["overrides"]["requestTimeoutSecs"],
        json!(123)
    );
    assert_eq!(
        exported_account["overrides"]["samePoolRetryCount"],
        json!(11)
    );
    assert_eq!(
        exported_account["overrides"]["futureOption"],
        json!({"mode":"preserve","enabled":true})
    );

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn legacy_account_migration_rolls_back_all_rows_when_one_credential_is_empty() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号迁移原子回滚测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let first_name = format!("migration-first-{suffix}");
    let broken_name = format!("migration-empty-{suffix}");
    insert_legacy_account(&store, &first_name, "first-secret").await;
    insert_legacy_account(&store, &broken_name, " ").await;

    assert!(store.sync_accounts_to_normalized_storage().await.is_err());
    let rows: Vec<(String, i16, String)> = sqlx::query_as(
        "SELECT name, storage_version, api_key FROM accounts WHERE name IN ($1,$2) ORDER BY name",
    )
    .bind(&first_name)
    .bind(&broken_name)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|(_, version, _)| *version == 0));
    assert!(
        rows.iter()
            .any(|(name, _, key)| name == &first_name && key == "first-secret")
    );
    assert!(
        rows.iter()
            .any(|(name, _, key)| name == &broken_name && key == " ")
    );
    let migrated_targets: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM upstream_targets WHERE name IN ($1,$2)")
            .bind(&first_name)
            .bind(&broken_name)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(migrated_targets, 0);

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_revision_cas_health_state_and_soft_delete_are_consistent() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号 revision 与健康状态测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let request: crate::accounts::CreateAccountRequest = serde_json::from_value(json!({
        "name": format!("revision-{suffix}"),
        "baseUrl": "https://upstream.example/v1",
        "apiKey": "revision-secret",
        "supportedModels": ["claude-test-model"],
        "overrides": {"requestTimeoutSecs": 321}
    }))
    .unwrap();
    let created = store.create_account(request).await.unwrap();
    assert!(
        store
            .account_dispatch_revision_matches(created.id, created.revision)
            .await
            .unwrap()
    );

    let changed = store
        .set_account_enabled(created.id, false)
        .await
        .unwrap()
        .unwrap();
    assert!(changed.revision > created.revision);
    assert!(
        !store
            .account_dispatch_revision_matches(created.id, created.revision)
            .await
            .unwrap()
    );
    assert!(
        !store
            .account_dispatch_revision_matches(changed.id, changed.revision)
            .await
            .unwrap()
    );
    let enabled = store
        .set_account_enabled(created.id, true)
        .await
        .unwrap()
        .unwrap();
    assert!(
        store
            .account_dispatch_revision_matches(enabled.id, enabled.revision)
            .await
            .unwrap()
    );

    assert!(
        store
            .auto_disable_account_if_unchanged(
                enabled.id,
                enabled.revision,
                "test-health-state",
                "synthetic failure",
                60,
            )
            .await
            .unwrap()
    );
    let disabled = store.get_account(enabled.id, false).await.unwrap().unwrap();
    assert!(disabled.auto_disabled);
    assert_eq!(disabled.name, enabled.name);
    assert_eq!(disabled.overrides.request_timeout_secs, Some(321));
    assert!(
        !store
            .account_dispatch_revision_matches(disabled.id, disabled.revision)
            .await
            .unwrap()
    );

    let restored = store
        .clear_account_auto_disabled(enabled.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!restored.auto_disabled);
    assert_eq!(restored.name, enabled.name);
    assert_eq!(restored.overrides.request_timeout_secs, Some(321));
    assert!(
        store
            .account_dispatch_revision_matches(restored.id, restored.revision)
            .await
            .unwrap()
    );

    assert!(store.soft_delete_account(restored.id).await.unwrap());
    assert!(
        store
            .get_account(restored.id, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !store
            .list_accounts(false)
            .await
            .unwrap()
            .iter()
            .any(|item| item.id == restored.id)
    );
    assert!(
        !store
            .account_dispatch_revision_matches(restored.id, restored.revision + 1)
            .await
            .unwrap()
    );
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn account_read_reports_missing_one_to_one_relation() {
    let Some(store) = test_store().await else {
        eprintln!("跳过账号关系完整性读取测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let request: crate::accounts::CreateAccountRequest = serde_json::from_value(json!({
        "name": format!("missing-relation-{suffix}"),
        "baseUrl": "https://upstream.example/v1",
        "apiKey": "relation-secret"
    }))
    .unwrap();
    let account = store.create_account(request).await.unwrap();
    let healthy: crate::accounts::CreateAccountRequest = serde_json::from_value(json!({
        "name": format!("healthy-relation-{suffix}"),
        "baseUrl": "https://upstream.example/v1",
        "apiKey": "healthy-secret"
    }))
    .unwrap();
    let healthy = store.create_account(healthy).await.unwrap();
    sqlx::query("DELETE FROM target_identity_defaults WHERE target_id=$1")
        .bind(account.id as i64)
        .execute(store.pool())
        .await
        .unwrap();

    let error = store.get_account(account.id, false).await.unwrap_err();
    assert!(error.to_string().contains("关系表记录缺失"));
    let error = store.list_accounts(false).await.unwrap_err();
    assert!(error.to_string().contains(&account.id.to_string()));

    let dispatchable = store.list_dispatchable_accounts().await.unwrap();
    assert_eq!(dispatchable.len(), 1);
    assert_eq!(dispatchable[0].id, healthy.id);
    let eligibility = store.list_account_eligibility().await.unwrap();
    assert_eq!(eligibility.len(), 1);
    assert_eq!(eligibility[0].id, healthy.id);
    store.drop_test_schema().await.unwrap();
}
