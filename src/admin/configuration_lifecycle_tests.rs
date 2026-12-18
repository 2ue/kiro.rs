use super::*;
use crate::admin::route_scenarios::{
    ApplyRouteScenarioRequest, RouteScenarioContent, SaveRouteScenarioRequest,
};
use std::collections::BTreeMap;

async fn install_counters(store: &PostgresStore) {
    sqlx::raw_sql(r#"
        CREATE TABLE test_writes (relation_name text NOT NULL);
        CREATE FUNCTION count_test_writes() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO test_writes VALUES (TG_TABLE_NAME);
            RETURN NULL;
        END $$;
        DO $$
        DECLARE n text;
        BEGIN
            FOR n IN SELECT tablename FROM pg_tables
                     WHERE schemaname = current_schema() AND tablename NOT IN ('test_writes','admin_audit_logs')
            LOOP
                EXECUTE format('CREATE TRIGGER measure_writes AFTER INSERT OR UPDATE OR DELETE
                    ON %I FOR EACH ROW EXECUTE FUNCTION count_test_writes()', n);
            END LOOP;
        END $$;
        -- Exclude best-effort API audits that can arrive after a later phase starts.
        CREATE TRIGGER measure_writes AFTER INSERT ON admin_audit_logs
            FOR EACH ROW WHEN (NEW.actor = 'storage') EXECUTE FUNCTION count_test_writes();
    "#).execute(store.pool()).await.unwrap();
}

async fn take_writes(store: &PostgresStore, phase: &str) -> BTreeMap<String, i64> {
    let rows = sqlx::query_as::<_, (String, i64)>(
        "WITH events AS (DELETE FROM test_writes RETURNING relation_name)
         SELECT relation_name, count(*) FROM events GROUP BY relation_name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    println!(
        "WRITES {phase} total={} {}",
        rows.values().sum::<i64>(),
        json!(rows)
    );
    let legacy: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM runtime_config WHERE config IS NOT NULL)
          + (SELECT count(*) FROM configuration_fields) + (SELECT count(*) FROM route_scenario_fields)"
    ).fetch_one(store.pool()).await.unwrap();
    assert_eq!(legacy, 0, "{phase}");
    for name in ["configuration_fields", "route_scenario_fields"] {
        assert!(!rows.contains_key(name), "{phase} rewrote {name}");
    }
    rows
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn configuration_lifecycle_counts_only_committed_resource_changes() {
    let Some((mut service, store, _redis)) = setup().await else {
        return;
    };
    install_counters(&store).await;
    let mut seed = Config::default();
    seed.api_key = Some("test-primary".into());
    let route = seed.routes.route_mut("/claude/dynamic");
    route.account_rule.mode = crate::config::RouteRuleMode::AllowList;
    route.account_rule.rules = vec!["*".into()];
    route.retry_max_attempts = Some(3);
    store
        .bootstrap_runtime_config_from_file(&seed)
        .await
        .unwrap();
    let config = store.load_runtime_config().await.unwrap().unwrap();
    let initial = take_writes(&store, "bootstrap").await;
    assert_eq!(initial["routes"], config.routes.routes.len() as i64);
    store
        .bootstrap_runtime_config_from_file(&seed)
        .await
        .unwrap();
    assert!(take_writes(&store, "bootstrap_repeat").await.is_empty());

    service.runtime = crate::config::runtime::RuntimeConfigStore::new(config, Some(store.clone()));
    let account = create(&service, Platform::Claude, "lifecycle");
    let mut routes = service.get_routes();
    assert!(
        routes
            .route_mut("/claude/dynamic")
            .account_rule
            .allows_account(account.id)
    );
    let target_writes = take_writes(&store, "new_target").await;
    assert!(!target_writes.contains_key("routes"));
    assert!(!target_writes.contains_key("route_target_rules"));
    let frozen = service
        .create_route_scenario(SaveRouteScenarioRequest {
            name: "before-edit".into(),
            description: None,
            content: RouteScenarioContent {
                routes: routes.clone(),
                external_accounts: vec![],
            },
        })
        .unwrap();
    let saved = take_writes(&store, "freeze").await;
    assert_eq!(saved["routes"], routes.routes.len() as i64);
    routes.route_mut("/claude/dynamic").retry_max_attempts = Some(2);
    service.update_routes(routes.clone()).unwrap();
    let edit = take_writes(&store, "edit").await;
    assert_eq!(edit.len(), 7);
    for table in [
        "routes",
        "route_sets",
        "route_retry_policies",
        "runtime_config",
        "configuration_storage_state",
        "config_changes",
        "admin_audit_logs",
    ] {
        assert_eq!(edit[table], 1);
    }
    service.update_routes(routes).unwrap();
    assert!(take_writes(&store, "edit_repeat").await.is_empty());

    let apply = || {
        service
            .apply_route_scenario(frozen.id, ApplyRouteScenarioRequest::default())
            .unwrap()
    };
    let report = apply();
    assert_eq!((report.success, report.failed), (1, 0));
    let restored = store.load_runtime_config().await.unwrap().unwrap();
    assert_eq!(restored.routes, frozen.content.routes);
    assert_eq!(restored.active_route_scenario_id, Some(frozen.id));
    let changes = take_writes(&store, "apply").await;
    assert_eq!(changes.values().sum::<i64>(), 12);
    assert_eq!(changes["routes"], 1);
    assert_eq!(changes["route_retry_policies"], 1);
    assert_eq!(changes["server_settings"], 1);
    assert!(!changes.contains_key("target_credentials"));
    assert!(!changes.contains_key("route_scenario_versions"));
    let retry = apply();
    assert_eq!(retry.skipped, retry.total);
    assert!(take_writes(&store, "apply_repeat").await.is_empty());

    assert!(
        store
            .auto_disable_account_if_unchanged(
                account.id,
                account.revision,
                "test-health",
                "test-error",
                60
            )
            .await
            .unwrap()
    );
    let health = take_writes(&store, "background_health").await;
    assert_eq!(health.len(), 3);
    for table in ["accounts", "upstream_targets", "target_health_state"] {
        assert_eq!(health[table], 1);
    }
    let package = store.export_current_configuration().await.unwrap();
    assert!(take_writes(&store, "export").await.is_empty());
    let imported: Config = serde_json::from_value(package["runtimeConfig"].clone()).unwrap();
    let version = store
        .replace_current_configuration_transaction(
            &imported,
            package["accounts"].as_array().unwrap(),
            package["routeScenarios"].as_array().unwrap(),
            package["modelPricing"].as_array().unwrap(),
            package["manualModels"].as_array().unwrap(),
        )
        .await
        .unwrap();
    let writes = take_writes(&store, "import").await;
    assert_eq!(writes["configuration_storage_state"], 1);
    assert_eq!(writes["route_scenario_versions"], 1);
    assert_eq!(writes["runtime_config"], 1);
    assert_eq!(version, restored.storage_revision.unwrap() + 1);
    let loaded = store.load_runtime_config().await.unwrap().unwrap();
    assert_eq!(loaded.routes, restored.routes);
    store.drop_test_schema().await.unwrap();
}
