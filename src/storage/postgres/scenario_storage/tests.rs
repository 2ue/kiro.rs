use super::*;
#[tokio::test]
async fn route_scenarios_round_trip_without_json_columns_and_delete_all_versions() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        return;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    let store = PostgresStore::connect_test(&config).await.unwrap();
    let original = serde_json::json!({
        "routes": Config::default().routes,
        "externalAccounts": []
    });
    let inserted = store
        .insert_route_scenario("typed", Some("typed snapshot"), &original)
        .await
        .unwrap();
    assert_eq!(
        store
            .get_route_scenario(inserted.id)
            .await
            .unwrap()
            .unwrap()
            .content,
        original
    );
    let first_set_id: i64 = sqlx::query_scalar(
        "SELECT set_id FROM route_scenario_versions WHERE scenario_id=$1 AND revision=1",
    )
    .bind(inserted.id as i64)
    .fetch_one(store.pool())
    .await
    .unwrap();
    let first_route_count: i64 = sqlx::query_scalar("SELECT count(*) FROM routes WHERE set_id=$1")
        .bind(first_set_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        first_route_count,
        original["routes"].as_array().unwrap().len() as i64
    );
    let first_route_core_fields: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM route_scenario_fields WHERE set_id=$1 AND field_path ~ '^/routes/[0-9]+/(id|prefix|name|platform|enabled|accountRule|modelRule|promptInjection)(/|$)'",
        )
        .bind(first_set_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(first_route_core_fields, 0);
    let content_column_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='route_scenarios' AND column_name='content')",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(!content_column_exists);
    let value_column_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='route_scenario_fields' AND column_name='value')",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(!value_column_exists);
    let mut revision_two = original.clone();
    revision_two["routes"][0]["enabled"] = serde_json::json!(false);
    let updated = store
        .update_route_scenario(
            inserted.id,
            "typed",
            Some("updated snapshot"),
            &revision_two,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.content, revision_two);
    let second_set_id: i64 = sqlx::query_scalar(
        "SELECT set_id FROM route_scenario_versions WHERE scenario_id=$1 AND revision=2",
    )
    .bind(inserted.id as i64)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_ne!(second_set_id, first_set_id);
    let retained_enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM routes WHERE set_id=$1 ORDER BY position LIMIT 1")
            .bind(first_set_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    let updated_enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM routes WHERE set_id=$1 ORDER BY position LIMIT 1")
            .bind(second_set_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert!(retained_enabled);
    assert!(!updated_enabled);
    let retained_versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM route_scenario_versions WHERE scenario_id=$1")
            .bind(inserted.id as i64)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(retained_versions, 2);

    let obsolete = store
        .insert_route_scenario("obsolete", None, &serde_json::json!({"stale": true}))
        .await
        .unwrap();
    let exported = store.export_current_configuration().await.unwrap();
    let exported_config: Config =
        serde_json::from_value(exported["runtimeConfig"].clone()).unwrap();
    let exported_scenario = exported["routeScenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scenario| scenario["name"] == "typed")
        .unwrap()
        .clone();
    store
        .replace_current_configuration_transaction(
            &exported_config,
            &[],
            &[exported_scenario],
            &[],
            &[],
        )
        .await
        .unwrap();
    let imported = store
        .get_route_scenario(inserted.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(imported.revision, 3);
    assert_eq!(imported.content, revision_two);
    assert!(
        store
            .get_route_scenario(obsolete.id)
            .await
            .unwrap()
            .is_none()
    );
    let exported_after_import = store.export_current_configuration().await.unwrap();
    assert_eq!(
        exported_after_import["routeScenarios"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        exported_after_import["routeScenarios"][0]["content"],
        revision_two
    );
    assert!(store.delete_route_scenario(inserted.id).await.unwrap());
    let retained_sets: i64 =
        sqlx::query_scalar("SELECT count(*) FROM route_sets WHERE kind='scenario'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(retained_sets, 0);
    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn missing_scenario_targets_and_ordered_rules_survive_migration_and_cascade() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        return;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    let store = PostgresStore::connect_test(&config).await.unwrap();
    let content = serde_json::json!({"routes":config.routes,"externalAccounts":[
        {"id":101,"routeMode":"deny_list","routeRules":["/claude/na","/claude/cc"]},
        {"id":3,"routeMode":"allow_all","routeRules":[]}
    ]});
    let scenario = store
        .insert_route_scenario("missing", None, &content)
        .await
        .unwrap();
    assert_eq!(
        store.list_route_scenarios().await.unwrap()[0].content,
        content
    );
    let sizes = || {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM scenario_target_policies), (SELECT count(*) FROM scenario_target_rules), (SELECT count(*) FROM route_scenario_fields)",
        )
    };
    assert_eq!(sizes().fetch_one(store.pool()).await.unwrap(), (2, 2, 0));
    let mut tx = store.pool.begin().await.unwrap();
    sqlx::query("DELETE FROM scenario_target_policies")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO route_scenario_fields(set_id,field_path,value_kind,integer_value,text_value)
        SELECT v.set_id, path, kind, num, val FROM route_scenario_versions v CROSS JOIN (VALUES
        ('','object',NULL,NULL), ('/routes','array',NULL,NULL),
        ('/externalAccounts','array',NULL,NULL), ('/externalAccounts/0','object',NULL,NULL),
        ('/externalAccounts/0/id','integer',101,NULL),
        ('/externalAccounts/0/routeMode','text',NULL,'deny_list'),
        ('/externalAccounts/0/routeRules','array',NULL,NULL),
        ('/externalAccounts/0/routeRules/0','text',NULL,'/claude/na'),
        ('/externalAccounts/0/routeRules/1','text',NULL,'/claude/cc'),
        ('/externalAccounts/1','object',NULL,NULL),
        ('/externalAccounts/1/id','integer',3,NULL)
        ) AS f(path,kind,num,val)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    backfill_relational_route_sets_in_tx(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        store
            .get_route_scenario(scenario.id)
            .await
            .unwrap()
            .unwrap()
            .content,
        content
    );
    assert_eq!(sizes().fetch_one(store.pool()).await.unwrap(), (2, 2, 0));
    store.delete_route_scenario(scenario.id).await.unwrap();
    assert_eq!(sizes().fetch_one(store.pool()).await.unwrap(), (0, 0, 0));
    store.drop_test_schema().await.unwrap();
}
