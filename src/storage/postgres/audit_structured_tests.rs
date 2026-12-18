use super::*;
use serde_json::json;

async fn test_store() -> Option<PostgresStore> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    Some(PostgresStore::connect_test(&config).await.unwrap())
}

#[tokio::test]
async fn audit_dimensions_are_structured_and_legacy_backfill_is_repeatable() {
    let Some(store) = test_store().await else {
        eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return;
    };

    store
        .record_admin_audit_log(
            "admin-api",
            "account_updated",
            "account",
            Some("17"),
            true,
            None,
            json!({
                "accountEvent": "credential_updated",
                "accountSource": "external",
                "platform": "gemini",
                "targetLabel": "target-93",
                "credentialLabel": "credential-17",
                "revision": 4,
                "configGeneration": 28
            }),
        )
        .await
        .unwrap();

    let structured = sqlx::query(
        "SELECT account_event, account_source, platform, target_label, credential_label,
                resource_revision, config_generation, structured_version
         FROM admin_audit_logs",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        structured.try_get::<String, _>("account_event").unwrap(),
        "credential_updated"
    );
    assert_eq!(
        structured.try_get::<String, _>("account_source").unwrap(),
        "external"
    );
    assert_eq!(
        structured.try_get::<String, _>("platform").unwrap(),
        "gemini"
    );
    assert_eq!(
        structured.try_get::<String, _>("target_label").unwrap(),
        "target-93"
    );
    assert_eq!(
        structured.try_get::<String, _>("credential_label").unwrap(),
        "credential-17"
    );
    assert_eq!(
        structured.try_get::<i64, _>("resource_revision").unwrap(),
        4
    );
    assert_eq!(
        structured.try_get::<i64, _>("config_generation").unwrap(),
        28
    );
    assert_eq!(
        structured.try_get::<i16, _>("structured_version").unwrap(),
        1
    );

    sqlx::query(
        "INSERT INTO admin_audit_logs
         (actor, action, object_type, object_id, success, detail)
         VALUES ('system-scheduler', 'auto_disable_credential', 'credential', '93', true, $1)",
    )
    .bind(json!({
        "accountEvent": "auto_disabled",
        "accountSource": "local",
        "accountLabel": "legacy-target",
        "credentialLabel": "legacy-credential",
        "revision": "invalid",
        "configGeneration": 12
    }))
    .execute(store.pool())
    .await
    .unwrap();

    assert_eq!(
        store.backfill_structured_admin_audit_logs(1).await.unwrap(),
        1
    );
    assert_eq!(
        store.backfill_structured_admin_audit_logs(1).await.unwrap(),
        0
    );
    let legacy = sqlx::query(
        "SELECT account_event, account_source, platform, target_label, credential_label,
                resource_revision, config_generation, structured_version
         FROM admin_audit_logs WHERE object_id = '93'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        legacy.try_get::<String, _>("account_event").unwrap(),
        "auto_disabled"
    );
    assert_eq!(legacy.try_get::<String, _>("platform").unwrap(), "claude");
    assert_eq!(
        legacy.try_get::<String, _>("target_label").unwrap(),
        "legacy-target"
    );
    assert_eq!(
        legacy
            .try_get::<Option<i64>, _>("resource_revision")
            .unwrap(),
        None
    );
    assert_eq!(legacy.try_get::<i64, _>("config_generation").unwrap(), 12);
    assert_eq!(legacy.try_get::<i16, _>("structured_version").unwrap(), 1);

    let filtered = store
        .query_admin_audit_logs_filtered(
            1,
            20,
            &AdminAuditLogFilter {
                account_event: Some("auto_disabled".into()),
                account_source: Some("local".into()),
                account_query: Some("legacy-target".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(filtered.records.len(), 1);
    assert_eq!(filtered.records[0].platform, Some(Platform::Claude));
    store.drop_test_schema().await.unwrap();
}
