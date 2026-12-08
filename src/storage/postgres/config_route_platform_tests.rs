//! 运行配置里的路由平台迁移：库里存的是旧形态时，启动流程读入、转换（Gemini 入口进 `/gemini` 命名空间）、
//! 回写一次；单平台 Claude 时期的配置（没有任何平台字段）读入后不改写。
use super::*;
use serde_json::{Value, json};

async fn store() -> Option<PostgresStore> {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL") else {
        eprintln!("跳过 PgSQL 集成测试：未设置 CLAUDE_POOL_TEST_POSTGRES_URL");
        return None;
    };
    let mut config = Config::default();
    config.postgres.url = Some(url);
    config.postgres.max_connections = 2;
    Some(PostgresStore::connect_test(&config).await.unwrap())
}

/// 直接把 JSON 写进库，不经过当前版本的序列化：模拟旧版本留下的配置。
async fn write_raw(store: &PostgresStore, value: &Value) {
    sqlx::query(
        r#"
        INSERT INTO runtime_config (id, config, updated_at) VALUES ('default', $1, now())
        ON CONFLICT (id) DO UPDATE SET config = EXCLUDED.config,
            version = runtime_config.version + 1, updated_at = now()
        "#,
    )
    .bind(value)
    .execute(&store.pool)
    .await
    .unwrap();
}

async fn read_raw(store: &PostgresStore) -> (Value, i64) {
    let row = sqlx::query("SELECT config, version FROM runtime_config WHERE id = 'default'")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    (
        row.try_get("config").unwrap(),
        row.try_get("version").unwrap(),
    )
}

fn raw_route<'a>(config: &'a Value, prefix: &str) -> &'a Value {
    config["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|route| route["prefix"] == prefix)
        .unwrap_or_else(|| panic!("库里没有路由 {prefix}"))
}

#[tokio::test]
async fn single_platform_claude_config_loads_as_claude_routes_and_is_not_rewritten() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        // 单平台 Claude 时期的运行配置：直接用平台化重构前冻结的默认配置快照，再按同样的字段形态
        // 加一条自定义路由。路由上没有 platform / platforms。
        let mut value: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/refactor_snapshots/config_default.json"
        )))?;
        let mut team = raw_route(&value, "/na").clone();
        team["id"] = json!(30);
        team["prefix"] = json!("/dfcache/team");
        team["name"] = json!("team");
        team["cachePolicy"]["cacheType"] = json!("prefix_tool");
        team["modelRule"] = json!({"mode": "allow_list", "rules": ["claude-sonnet-4-5"]});
        value["routes"].as_array_mut().unwrap().push(team);
        for route in value["routes"].as_array().unwrap() {
            assert!(route.get("platform").is_none() && route.get("platforms").is_none());
        }
        write_raw(&store, &value).await;
        let (before, version) = read_raw(&store).await;

        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (after, after_version) = read_raw(&store).await;
        assert_eq!(after_version, version, "没有旧形态就不回写");
        assert_eq!(after, before);

        let config = store.load_runtime_config().await?.unwrap();
        assert_eq!(
            config.runtime_config_migration_version,
            crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert_eq!(config.routes.routes.len(), 5);
        for route in &config.routes.routes {
            assert_eq!(route.platform, Platform::Claude, "{}", route.prefix);
        }
        let team = config.routes.route_by_id(30).unwrap();
        assert_eq!(team.prefix, "/dfcache/team");
        assert_eq!(team.model_rule.rules, vec!["claude-sonnet-4-5"]);

        // 新版本再保存一次：Claude 路由不写 platform 字段，旧版本仍能按原样读回。
        store.save_runtime_config(&config).await?;
        let (saved, _) = read_raw(&store).await;
        assert_eq!(saved["routes"], before["routes"]);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

#[tokio::test]
async fn legacy_platform_entries_are_converted_once_and_persisted_with_stable_ids() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let mut value = serde_json::to_value(Config::default())?;
        let routes = value["routes"].as_array_mut().unwrap();
        let cc = routes
            .iter_mut()
            .find(|route| route["prefix"] == "/cc")
            .unwrap();
        let cc_id = cc["id"].as_u64().unwrap();
        // /cc 两个平台都开，Gemini 有自己的模型规则；另有一条只开 Gemini 的自定义路由，
        // 和一条把 platform 写在 Claude 形态前缀上的路由（命名空间之前的单平台写法）。
        cc["platforms"] = json!({"claude": {"enabled": true},
            "gemini": {"enabled": true, "modelRule": {"mode": "allow_list", "rules": ["gemini-x"]}}});
        routes.push(json!({
            "id": 40, "prefix": "/dfcache/gonly", "name": "gonly",
            "cachePolicy": {"cacheType": "no_cache"},
            "platforms": {"claude": {"enabled": false}, "gemini": {"enabled": true}}
        }));
        routes.push(json!({
            "id": 41, "prefix": "/dfcache/mid", "name": "mid", "platform": "gemini",
            "cachePolicy": {"cacheType": "no_cache"}
        }));
        write_raw(&store, &value).await;
        let (_, version) = read_raw(&store).await;

        // 读入即转换；迁移版本被压低，启动流程据此回写一次。
        let loaded = store.load_runtime_config().await?.unwrap();
        assert!(
            loaded.runtime_config_migration_version
                < crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        let find = |config: &Config, prefix: &str| {
            config
                .routes
                .routes
                .iter()
                .find(|route| route.prefix == prefix)
                .cloned()
                .unwrap_or_else(|| panic!("没有路由 {prefix}"))
        };
        assert_eq!(find(&loaded, "/cc").platform, Platform::Claude);
        assert_eq!(find(&loaded, "/cc").id, cc_id);
        let split = find(&loaded, "/gemini/cc");
        assert_eq!(split.platform, Platform::Gemini);
        assert_eq!(split.model_rule.rules, vec!["gemini-x"]);
        // 自定义的 Gemini 路由整条挪进命名空间，id 不变。
        for (prefix, id) in [("/gemini/gonly", 40), ("/gemini/mid", 41)] {
            assert_eq!(find(&loaded, prefix).platform, Platform::Gemini);
            assert_eq!(find(&loaded, prefix).id, id);
        }
        for moved in ["/dfcache/gonly", "/dfcache/mid"] {
            assert!(
                loaded.routes.routes.iter().all(|route| route.prefix != moved),
                "{moved}"
            );
        }

        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (raw, migrated_version) = read_raw(&store).await;
        assert_eq!(migrated_version, version + 1, "旧形态只回写一次");
        assert_eq!(
            raw["runtimeConfigMigrationVersion"],
            crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        for route in raw["routes"].as_array().unwrap() {
            assert!(route.get("platforms").is_none(), "{route}");
        }
        assert!(raw_route(&raw, "/cc").get("platform").is_none());
        assert_eq!(raw_route(&raw, "/cc")["id"], cc_id);
        for (prefix, id) in [("/gemini/gonly", 40), ("/gemini/mid", 41)] {
            assert_eq!(raw_route(&raw, prefix)["platform"], "gemini");
            assert_eq!(raw_route(&raw, prefix)["id"], id);
        }
        let split = raw_route(&raw, "/gemini/cc");
        assert_eq!(split["platform"], "gemini");
        // /cc 的名称只是照抄了前缀，拆出的路由就用新前缀做名称。
        assert_eq!(split["name"], "/gemini/cc");
        assert_eq!(split["modelRule"]["rules"], json!(["gemini-x"]));
        let split_id = split["id"].as_u64().unwrap();
        let mut ids = raw["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| route["id"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert!(ids.iter().all(|id| *id > 0));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), raw["routes"].as_array().unwrap().len());

        // 再启动一次：已经是新形态，不再回写，拆出来的路由 id 不变。
        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (again, again_version) = read_raw(&store).await;
        assert_eq!(again_version, migrated_version);
        assert_eq!(again, raw);
        let reloaded = store.load_runtime_config().await?.unwrap();
        assert_eq!(
            reloaded.runtime_config_migration_version,
            crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert_eq!(find(&reloaded, "/gemini/cc").id, split_id);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}
