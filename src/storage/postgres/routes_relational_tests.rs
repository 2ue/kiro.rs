#[allow(unused_imports)]
use super::*;

use serde_json::{Value, json};

async fn store() -> Option<PostgresStore> {
    let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    Some(PostgresStore::connect_test(&config).await.unwrap())
}

async fn write_legacy_config(store: &PostgresStore, config: &Value) {
    sqlx::query(
        "INSERT INTO runtime_config (id, config) VALUES ('default', $1) ON CONFLICT (id) DO UPDATE SET config=EXCLUDED.config",
    )
    .bind(config)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query("DELETE FROM schema_migrations WHERE version = 'routes-relational-v1'")
        .execute(store.pool())
        .await
        .unwrap();
}

#[tokio::test]
async fn route_migration_follows_inline_schema_and_preserves_overrides() {
    let Some(store) = store().await else { return };

    let mut legacy = serde_json::to_value(Config::default()).unwrap();
    let routes = legacy["routes"].as_array_mut().unwrap();
    routes.push(json!({
        "id": 77,
        "prefix": "/claude/relational-set",
        "name": "Relational set",
        "enabled": false,
        "accountRule": {"mode": "allow_list", "rules": ["13", "*"]},
        "modelRule": {"mode": "deny_list", "rules": ["claude-opus-*"]},
        "features": {
            "payloadGuard": null,
            "payloadShaping": {
                "enabled": false,
                "historicalToolResultMaxChars": 321
            }
        },
        "promptInjection": {"identityPrompt": {"enabled": false}},
        "reportedUsage": {
            "enabled": true,
            "input": {"mode": "sample-max", "maxTokens": 96, "moveDeltaToCacheRead": true},
            "output": {"mode": "sample-target", "targetTokens": 42, "normalMaxMultiplier": 1.2}
        },
        "cachePolicy": {
            "cacheType": "prefix_tool",
            "simulation": {"enabled": true, "targetReadRatio": 0.31},
            "creationControl": {"enabled": true, "scopeMode": "conversation_model"},
            "bounds": {"maxEntriesPerAccount": 17},
            "prefixTool": {"coverageRatio": 0.55},
            "stableSegment": {"includeHistory": false, "coverageRatio": 0.63},
            "hitShaping": {"enabled": true, "targetHitRatio": 0.72},
            "coldRequestGuard": {"enabled": true},
            "zeroUsageRepair": {"input": {"enabled": true, "fallback": "range", "minTokens": 3}},
            "cacheTtl": {"account": "force_1h"},
            "reportedUsage": {
                "enabled": true,
                "cacheRead": {"mode": "sample-max", "maxTokens": 700}
            },
            "prefixToolPlus": {
                "coverageRatio": 0.44,
                "shaping": {"output": {"multiplier": 1.4}},
                "nonStream": {"mode": "custom", "profile": {"input": {"multiplier": 1.1}}},
                "smallRequest": {"mode": "raw", "profile": {"output": {"multiplier": 1.0}}},
                "creationFrequency": {"enabled": true, "scopeMode": "conversation_model"}
            }
        }
    }));
    routes.push(json!({
        "id": 78,
        "prefix": "/claude/relational-clear",
        "features": {"payloadShaping": null}
    }));
    routes.push(json!({
        "id": 79,
        "prefix": "/claude/relational-inherit"
    }));

    write_legacy_config(&store, &legacy).await;
    store.migrate_with_options(false).await.unwrap();

    let route: (String, bool, String, String, bool) = sqlx::query_as(
        "SELECT normalized_prefix, enabled, target_mode, model_mode, target_match_all FROM routes WHERE set_id = 1 AND route_id = 77",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        route,
        (
            "/claude/relational-set".to_string(),
            false,
            "allow_list".to_string(),
            "deny_list".to_string(),
            true
        )
    );

    let feature_states: (String, String, String, String) = sqlx::query_as(
        "SELECT payload_guard_state, payload_shaping_state, (SELECT payload_shaping_state FROM route_feature_policies WHERE set_id=1 AND route_id=78), (SELECT payload_shaping_state FROM route_feature_policies WHERE set_id=1 AND route_id=79) FROM route_feature_policies WHERE set_id=1 AND route_id=77",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        feature_states,
        (
            "clear".into(),
            "set".into(),
            "clear".into(),
            "inherit".into()
        )
    );

    let shaping: (bool, i64) = sqlx::query_as(
        "SELECT enabled, historical_tool_result_max_chars FROM route_payload_shaping_policies WHERE set_id=1 AND route_id=77",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(shaping, (false, 321));

    let injection_enabled: Option<bool> = sqlx::query_scalar(
        "SELECT enabled FROM route_injection_items WHERE set_id=1 AND route_id=77 AND injection_id='identityPrompt'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(injection_enabled, Some(false));

    let usage: (String, i32, bool, String, i32, f64) = sqlx::query_as(
        "SELECT p.policy_scope, f.max_tokens, f.move_delta_to_cache_read, f2.mode, f2.max_tokens, f2.normal_max_multiplier FROM route_usage_policies p JOIN route_usage_fields f ON f.set_id=p.set_id AND f.route_id=p.route_id AND f.policy_scope=p.policy_scope AND f.field_kind='input' JOIN route_usage_fields f2 ON f2.set_id=p.set_id AND f2.route_id=p.route_id AND f2.policy_scope=p.policy_scope AND f2.field_kind='output' WHERE p.set_id=1 AND p.route_id=77 AND p.policy_scope='route'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        usage,
        ("route".into(), 96, true, "sample-target".into(), 0, 1.2)
    );

    let cache: (String, Option<bool>, Option<i32>, Option<bool>, Option<f64>, String) = sqlx::query_as(
        "SELECT c.cache_type, s.enabled, s.max_simulated_input_tokens, h.enabled, c.prefix_tool_plus_coverage_ratio, ttl.account_mode FROM route_cache_policies c JOIN route_cache_simulation_policies s USING (set_id, route_id) JOIN route_cache_hit_shaping_policies h USING (set_id, route_id) JOIN route_cache_ttl_policies ttl USING (set_id, route_id) WHERE c.set_id=1 AND c.route_id=77",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(
        cache,
        (
            "prefix_tool".into(),
            Some(true),
            None,
            Some(true),
            Some(0.44),
            "force_1h".into()
        )
    );

    let expected: Config = serde_json::from_value(legacy).unwrap();
    let loaded = store.load_runtime_config().await.unwrap().unwrap();
    assert_eq!(loaded.routes, expected.routes);
    let initial_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM routes WHERE set_id = 1")
            .fetch_one(store.pool())
            .await
            .unwrap();
    store.migrate_with_options(false).await.unwrap();
    let repeated_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM routes WHERE set_id = 1")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(repeated_rows, initial_rows);

    store.drop_test_schema().await.unwrap();
}

#[tokio::test]
async fn runtime_routes_use_relational_core_and_write_only_changed_route_fields() {
    let Some(store) = store().await else { return };

    let mut config = Config::default();
    let route_a: crate::config::routes::RouteConfig = serde_json::from_value(json!({
        "id": 701,
        "prefix": "/claude/runtime-relational-a",
        "name": "Runtime route A",
        "accountRule": {"mode": "allow_list", "rules": ["13", "*"]},
        "modelRule": {"mode": "deny_list", "rules": ["claude-opus-*"]},
        "features": {"historySanitize": true, "payloadGuard": null},
        "promptInjection": {"identityPrompt": {"enabled": false}},
        "reportedUsage": {
            "enabled": true,
            "input": {"mode": "sample-max", "maxTokens": 96}
        }
    }))
    .unwrap();
    let route_b: crate::config::routes::RouteConfig = serde_json::from_value(json!({
        "id": 702,
        "prefix": "/claude/runtime-relational-b",
        "name": "Runtime route B",
        "accountRule": {"mode": "deny_list", "rules": ["19"]},
        "modelRule": {"mode": "allow_list", "rules": ["claude-sonnet-*"]},
        "features": {"historySanitize": false}
    }))
    .unwrap();
    config
        .routes
        .routes
        .extend([route_a.clone(), route_b.clone()]);
    config.routes = config.routes.assign_route_ids();
    store.save_runtime_config(&config).await.unwrap();

    let stored_core_fields: i64 =
        sqlx::query_scalar("SELECT count(*) FROM configuration_fields WHERE owner_kind='route'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(stored_core_fields, 0);

    let loaded = store.load_runtime_config().await.unwrap().unwrap();
    assert_eq!(loaded.routes.route_by_id(701).unwrap(), &route_a);
    assert_eq!(loaded.routes.route_by_id(702).unwrap(), &route_b);

    let revisions_before: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT revision FROM routes WHERE set_id=1 AND route_id=701), (SELECT revision FROM routes WHERE set_id=1 AND route_id=702), (SELECT revision FROM route_sets WHERE set_id=1)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let fields_before: Vec<(String, String)> = sqlx::query_as(
        "SELECT route_id::text,xmin::text FROM route_feature_policies WHERE set_id=1 AND route_id IN (701,702) ORDER BY route_id",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();

    config
        .routes
        .routes
        .iter_mut()
        .find(|route| route.id == 701)
        .unwrap()
        .features
        .history_sanitize = Some(false);
    store.save_runtime_config(&config).await.unwrap();

    let revisions_after: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT revision FROM routes WHERE set_id=1 AND route_id=701), (SELECT revision FROM routes WHERE set_id=1 AND route_id=702), (SELECT revision FROM route_sets WHERE set_id=1)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(revisions_after.0, revisions_before.0 + 1);
    assert_eq!(revisions_after.1, revisions_before.1);
    assert_eq!(revisions_after.2, revisions_before.2 + 1);

    let fields_after: Vec<(String, String)> = sqlx::query_as(
        "SELECT route_id::text,xmin::text FROM route_feature_policies WHERE set_id=1 AND route_id IN (701,702) ORDER BY route_id",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let changed_paths = fields_before
        .iter()
        .zip(&fields_after)
        .filter(|(before, after)| before != after)
        .map(|(_, after)| after.0.as_str())
        .collect::<Vec<_>>();
    assert_eq!(changed_paths, ["701"]);

    let reloaded = store.load_runtime_config().await.unwrap().unwrap();
    assert!(
        !reloaded
            .routes
            .route_by_id(701)
            .unwrap()
            .features
            .history_sanitize
            .unwrap()
    );
    assert_eq!(reloaded.routes.route_by_id(702).unwrap(), &route_b);

    store.drop_test_schema().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_edit_serializes_peers_and_publishes_only_after_commit() {
    use crate::config::runtime::{ConfigConflict, RuntimeConfigStore};
    let Some(store) = store().await else { return };
    let store = Arc::new(store);
    let mut config = Config::default();
    config.api_key = Some("route-edit-key".into());
    sqlx::query("INSERT INTO accounts(id,name,base_url,api_key) VALUES (101,'peer','https://example.invalid','test-account')")
        .execute(store.pool()).await.unwrap();
    config
        .routes
        .routes
        .extend(["/claude/first", "/claude/second"].map(crate::config::RouteConfig::new));
    let initial = store
        .save_runtime_config_returning_version(&config)
        .await
        .unwrap();
    let loaded = store.load_runtime_config().await.unwrap().unwrap();
    assert_ne!(loaded.routes.routes[4].id, loaded.routes.routes[5].id);
    let scenario = store
        .insert_route_scenario(
            "before",
            None,
            &json!({"routes":loaded.routes,"externalAccounts":[{"id":101,"routeMode":"allow_all","routeRules":[]}]}),
        )
        .await
        .unwrap();
    let runtime = RuntimeConfigStore::new(loaded.clone(), Some(store.clone()));
    let peer = RuntimeConfigStore::new(loaded, Some(store.clone()));
    let old = runtime.snapshot();
    let stale = peer.snapshot();
    let mut updated = old.routes.clone();
    let id = updated.routes[4].id as i64;
    updated.routes[4].retry_max_attempts = Some(2);
    let version = runtime
        .update_routes(&old, updated.clone())
        .unwrap()
        .unwrap();
    assert_eq!(version, initial + 1);
    assert_eq!(old.routes.routes[4].retry_max_attempts, None);
    let installed = runtime.snapshot();
    assert_eq!(installed.routes, updated);
    assert_eq!(
        runtime.update_routes(&installed, updated.clone()).unwrap(),
        Some(version)
    );
    assert!(Arc::ptr_eq(&installed, &runtime.snapshot()));
    let mut competing = stale.routes.clone();
    competing.routes[5].retry_max_attempts = Some(1);
    assert!(
        peer.update_routes(&stale, competing)
            .unwrap_err()
            .is::<ConfigConflict>()
    );
    assert!(Arc::ptr_eq(&stale, &peer.snapshot()));
    assert!(peer.reload_from_postgres().unwrap());
    let refreshed = peer.snapshot();
    assert_eq!(refreshed.routes, installed.routes);
    assert_eq!(stale.routes, old.routes);
    assert!(!peer.reload_from_postgres().unwrap());
    assert!(Arc::ptr_eq(&refreshed, &peer.snapshot()));
    let changes: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT resource_id,operation,resource_revision FROM config_changes WHERE generation=$1",
    )
    .bind(version)
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(changes, vec![(id, "update".into(), 2)]);
    let writes: (i64,i64,i64,i64,i64,i64,i64,i64,i64) = sqlx::query_as(
        "WITH tx AS (SELECT xmin FROM config_changes WHERE generation=$1)
         SELECT (SELECT count(*) FROM routes,tx WHERE routes.xmin=tx.xmin),
                (SELECT count(*) FROM route_retry_policies p,tx WHERE p.xmin=tx.xmin),
                (SELECT count(*) FROM route_feature_policies p,tx WHERE p.xmin=tx.xmin),
                (SELECT count(*) FROM admin_audit_logs l,tx WHERE l.xmin=tx.xmin AND config_generation=$1 AND resource_revision=2),
                (SELECT count(*) FROM route_sets s,tx WHERE s.kind='scenario' AND s.xmin=tx.xmin),
                (SELECT count(*) FROM scenario_target_policies p,tx WHERE p.xmin=tx.xmin),
                (SELECT count(*) FROM accounts a,tx WHERE a.xmin=tx.xmin),
                (SELECT count(*) FROM request_api_keys k,tx WHERE k.xmin=tx.xmin),
                (SELECT count(*) FROM request_api_key_secrets k,tx WHERE k.xmin=tx.xmin)")
        .bind(version).fetch_one(store.pool()).await.unwrap();
    assert_eq!(writes, (1, 1, 0, 1, 0, 0, 0, 0, 0));
    let frozen = store
        .get_route_scenario(scenario.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(frozen.content["routes"], json!(old.routes));
    sqlx::query(&format!("ALTER TABLE admin_audit_logs ADD CONSTRAINT reject_test_edit CHECK (config_generation IS NULL OR config_generation <= {version}) NOT VALID")).execute(store.pool()).await.unwrap();
    updated.routes[4].retry_max_attempts = Some(3);
    assert!(runtime.update_routes(&installed, updated).is_err());
    assert!(Arc::ptr_eq(&installed, &runtime.snapshot()));
    assert_eq!(
        store.load_runtime_config().await.unwrap().unwrap().routes,
        installed.routes
    );
    sqlx::query("ALTER TABLE admin_audit_logs DROP CONSTRAINT reject_test_edit")
        .execute(store.pool())
        .await
        .unwrap();
    let restored = serde_json::from_value(frozen.content["routes"].clone()).unwrap();
    assert_eq!(
        runtime.update_routes(&installed, restored).unwrap(),
        Some(version + 1)
    );
    assert_eq!(
        store.load_runtime_config().await.unwrap().unwrap().routes,
        old.routes
    );
    store.drop_test_schema().await.unwrap();
}
