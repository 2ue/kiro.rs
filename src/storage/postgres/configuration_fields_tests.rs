use super::*;

#[test]
fn nested_paths_round_trip_arrays_escaped_keys_and_exact_decimals() {
    let value = serde_json::json!({
        "routes": [
            {"prefix": "/claude/one", "retry": {"enabled": false, "attempts": 2}},
            {"prefix": "/claude/two", "retry": {"enabled": true, "attempts": 3}}
        ],
        "keys/~names": ["a", "b"],
        "ratio": 0.1234567890123456789,
        "empty": {},
        "nothing": []
    });
    let mut rows = Vec::new();
    collect_fields("global", 0, 0, "", &value, &mut rows);
    let decoded = decode_fields(rows).unwrap();
    assert_eq!(decoded, value);
}

#[test]
fn typed_values_keep_zero_false_null_and_empty_collection_distinct() {
    let value = serde_json::json!({
        "zero": 0,
        "false": false,
        "null": null,
        "array": [],
        "object": {}
    });
    let mut rows = Vec::new();
    collect_fields("global", 0, 0, "", &value, &mut rows);
    assert_eq!(decode_fields(rows).unwrap(), value);
}

#[tokio::test]
async fn configuration_replacements_advance_legacy_and_relational_revisions() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        return;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    let store = PostgresStore::connect_test(&config).await.unwrap();
    let config = Config::default();
    let initial = store
        .save_runtime_config_returning_version(&config)
        .await
        .unwrap();
    assert_eq!(
        store
            .save_runtime_config_returning_version(&config)
            .await
            .unwrap(),
        initial
    );
    sqlx::query("UPDATE runtime_config SET version=$1 WHERE id='default'")
        .bind(initial + 100)
        .execute(store.pool())
        .await
        .unwrap();
    let replaced = store
        .replace_current_configuration_transaction(&config, &[], &[], &[], &[])
        .await
        .unwrap();
    assert_eq!(replaced, initial + 101);
    sqlx::query("UPDATE configuration_storage_state SET revision=$1 WHERE singleton=true")
        .bind(replaced + 100)
        .execute(store.pool())
        .await
        .unwrap();
    let repeated = store
        .replace_configuration_transaction(&config, &[], &[], &[], &[])
        .await
        .unwrap();
    assert_eq!(repeated, replaced + 101);
    let versions: (i64, i64) = sqlx::query_as(
        "SELECT s.revision, c.version FROM configuration_storage_state s CROSS JOIN runtime_config c WHERE s.singleton=true AND c.id='default'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(versions, (repeated, repeated));
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn global_domains_migrate_typed_fields_and_preserve_key_policies_and_templates() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        return;
    };
    let mut connection = Config::default();
    connection.postgres.url = Some(url);
    let store = PostgresStore::connect_test(&connection).await.unwrap();
    let mut value = serde_json::to_value(Config::default()).unwrap();
    value["apiKey"] = serde_json::json!("test-primary");
    value["apiKeys"] = serde_json::json!(["test-second", "test-third"]);
    value["requestApiKeyPolicies"] = serde_json::json!([
        {"apiKey":"test-second","name":"disabled","enabled":false,
        "allowedRoutes":["/claude/cc","/claude/na"],
        "requestAdmission":{"rpm":0,"maxConcurrentRequests":1,"queueTimeoutMs":532},
        "usageLimits":[{"period":"monthly","metric":"cost_usd","limit":2.25},
                       {"period":"daily","metric":"tokens","limit":9}]},
        {"apiKey":"test-other","name":"zero","allowedRoutes":[]}
    ]);
    value["accounts"]["platforms"] =
        serde_json::json!({"gemini":{"globalMaxConcurrentRequests":17,"maxQueuedRequests":0}});
    value["modelMapping"]["rules"] = serde_json::json!([
        {"source":"a","target":"b","note":"test"}, {"source":"c","target":"d","enabled":false}
    ]);
    value["cachePolicy"]["default"]["routeNamespace"] = serde_json::json!(false);
    value["reportedUsage"]["default"]["enabled"] = serde_json::json!(false);
    value["routeFeatures"]["defaults"]["returnRequestModel"] = serde_json::json!(false);
    value["promptInjection"]["texts"]["custom"] = serde_json::json!("a/b~c");
    value["promptInjection"]["defaults"]["custom"]["enabled"] = serde_json::json!(true);
    let expected: Config = serde_json::from_value(value.clone()).unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    let mut rows = Vec::new();
    let routes = value.as_object_mut().unwrap().remove("routes").unwrap();
    collect_fields("global", 0, 0, "", &value, &mut rows);
    for (index, route) in routes.as_array().unwrap().iter().enumerate() {
        let id = route["id"].as_i64().unwrap();
        collect_fields("route", id, index as i32, "", route, &mut rows);
        sqlx::query("INSERT INTO configuration_resources(owner_kind,owner_id,position) VALUES ('route',$1,$2)")
            .bind(id).bind(index as i32).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("INSERT INTO configuration_resources(owner_kind,owner_id) VALUES ('global',0)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut query = QueryBuilder::<Postgres>::new(
        "INSERT INTO configuration_fields(owner_kind,owner_id,field_path,value_kind,boolean_value,integer_value,numeric_value,text_value) ",
    );
    query.push_values(rows, |mut row, field| {
        row.push_bind(field.owner_kind)
            .push_bind(field.owner_id)
            .push_bind(field.path)
            .push_bind(field.kind)
            .push_bind(field.boolean_value)
            .push_bind(field.integer_value)
            .push_bind(field.numeric_value)
            .push_bind(field.text_value);
    });
    query.build().execute(&mut *tx).await.unwrap();
    upgrade_fields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let mut loaded = store.load_runtime_config().await.unwrap().unwrap();
    let expected = serde_json::to_value(expected).unwrap();
    let actual = serde_json::to_value(&loaded).unwrap();
    for (key, expected) in expected.as_object().unwrap() {
        assert_eq!(&actual[key], expected, "{key}");
    }
    let version = loaded.storage_revision.unwrap();
    assert_eq!(
        store
            .save_runtime_config_returning_version(&loaded)
            .await
            .unwrap(),
        version
    );
    let counts = || {
        sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(
            "SELECT
        (SELECT count(*) FROM configuration_fields), (SELECT count(*) FROM request_api_key_secrets),
        (SELECT count(*) FROM request_api_keys), (SELECT count(*) FROM request_api_key_admission),
        (SELECT count(*) FROM request_api_key_limits)",
        )
    };
    assert_eq!(
        counts().fetch_one(store.pool()).await.unwrap(),
        (0, 4, 5, 1, 2)
    );
    let audit: (i64, bool) = sqlx::query_as(
        "SELECT count(*),bool_and(a.detail='{}'::jsonb AND a.xmin=c.xmin)
        FROM admin_audit_logs a JOIN config_changes c ON c.generation=a.config_generation
        AND c.resource_type=a.object_type WHERE a.object_type='global' AND c.generation=$1",
    )
    .bind(version)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(audit, (1, true));
    loaded.request_api_key_policies.clear();
    assert_eq!(
        store
            .save_runtime_config_returning_version(&loaded)
            .await
            .unwrap(),
        version + 1
    );
    assert_eq!(
        counts().fetch_one(store.pool()).await.unwrap(),
        (0, 3, 3, 0, 0)
    );
    assert_eq!(
        serde_json::to_value(store.load_runtime_config().await.unwrap().unwrap()).unwrap(),
        serde_json::to_value(&loaded).unwrap()
    );
    store.drop_test_schema().await.unwrap();
}
