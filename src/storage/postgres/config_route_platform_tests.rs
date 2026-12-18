//! 运行配置里的路由键：库里是平台开头的写法时读入后不改写；不带平台的旧写法不做转换，启动时报错并指向迁移
//! 文档，按 `scripts/migrations/platform-route-keys.sql` 迁移之后才能启动。这里直接执行那份脚本。
use super::*;
use serde_json::{Value, json};

const MIGRATION_SQL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/migrations/platform-route-keys.sql"
));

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

/// 直接把 JSON 写进库，不经过当前版本的序列化：模拟别的版本留下的配置。
async fn write_raw(store: &PostgresStore, value: &Value) {
    sqlx::query("DELETE FROM configuration_resources")
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE configuration_storage_state SET migrated=false WHERE singleton=true")
        .execute(&store.pool)
        .await
        .unwrap();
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
    let mut tx = store.pool.begin().await.unwrap();
    let row = sqlx::query("SELECT config, version FROM runtime_config WHERE id = 'default'")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let legacy: Option<Value> = row.try_get("config").unwrap();
    let value = match legacy {
        Some(value) => value,
        None => super::configuration_fields::load_config_value_in_tx(&mut tx)
            .await
            .unwrap()
            .unwrap_or(Value::Null),
    };
    let version = row.try_get("version").unwrap();
    tx.commit().await.unwrap();
    (value, version)
}

async fn insert_legacy_route_scenario(store: &PostgresStore, name: &str, content: &Value) {
    let scenario_id: i64 = sqlx::query_scalar(
        "INSERT INTO route_scenarios (name, revision) VALUES ($1, 1) RETURNING id",
    )
    .bind(name)
    .fetch_one(&store.pool)
    .await
    .unwrap();
    let set_id: i64 = sqlx::query_scalar("SELECT nextval('route_scenario_set_ids')")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO route_sets (set_id, kind, revision) VALUES ($1, 'scenario', 1)")
        .bind(set_id)
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO route_scenario_versions (scenario_id, revision, set_id) VALUES ($1, 1, $2)",
    )
    .bind(scenario_id)
    .bind(set_id)
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        WITH RECURSIVE nodes(field_path, value) AS (
            SELECT ''::text, $1::jsonb
            UNION ALL
            SELECT nodes.field_path || '/' || child.field_key, child.field_value
            FROM nodes
            CROSS JOIN LATERAL (
                SELECT replace(replace(entry.key, '~', '~0'), '/', '~1') AS field_key,
                       entry.value AS field_value
                FROM jsonb_each(CASE WHEN jsonb_typeof(nodes.value) = 'object'
                    THEN nodes.value ELSE '{}'::jsonb END) AS entry(key, value)
                UNION ALL
                SELECT (entry.ordinality - 1)::text, entry.value
                FROM jsonb_array_elements(CASE WHEN jsonb_typeof(nodes.value) = 'array'
                    THEN nodes.value ELSE '[]'::jsonb END)
                    WITH ORDINALITY AS entry(value, ordinality)
            ) AS child
        )
        INSERT INTO route_scenario_fields
            (set_id, field_path, value_kind, boolean_value, integer_value, numeric_value, text_value)
        SELECT $2, field_path,
               CASE
                   WHEN jsonb_typeof(value) = 'number' THEN
                       CASE WHEN value #>> '{}' ~ '^-?(0|[1-9][0-9]*)$'
                                  AND (value #>> '{}')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807
                            THEN 'integer' ELSE 'numeric' END
                   WHEN jsonb_typeof(value) = 'string' THEN 'text'
                   ELSE jsonb_typeof(value)
               END,
               CASE WHEN jsonb_typeof(value) = 'boolean' THEN (value #>> '{}')::boolean END,
               CASE WHEN jsonb_typeof(value) = 'number'
                         AND value #>> '{}' ~ '^-?(0|[1-9][0-9]*)$'
                         AND (value #>> '{}')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807
                    THEN (value #>> '{}')::bigint END,
               CASE WHEN jsonb_typeof(value) = 'number'
                         AND NOT (value #>> '{}' ~ '^-?(0|[1-9][0-9]*)$'
                             AND (value #>> '{}')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807)
                    THEN value #>> '{}' END,
               CASE WHEN jsonb_typeof(value) = 'string' THEN value #>> '{}' END
        FROM nodes
        "#,
    )
    .bind(content)
    .bind(set_id)
    .execute(&store.pool)
    .await
    .unwrap();
}

fn raw_route<'a>(config: &'a Value, prefix: &str) -> &'a Value {
    config["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|route| route["prefix"] == prefix)
        .unwrap_or_else(|| panic!("库里没有路由 {prefix}"))
}

/// 字符串数组按集合比较（脚本写出的顺序取决于数据库的排序规则）。
fn sorted_strings(value: &Value) -> Vec<String> {
    let mut items = value
        .as_array()
        .unwrap_or_else(|| panic!("不是数组：{value}"))
        .iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    items.sort();
    items
}

async fn account_rules(store: &PostgresStore, name: &str) -> (Vec<String>, i64) {
    let row = sqlx::query(
        "SELECT COALESCE(array_agg(r.route_pattern ORDER BY r.position) FILTER (WHERE r.enabled), ARRAY[]::text[]) AS route_rules, t.revision \
         FROM accounts a \
         JOIN upstream_targets t ON t.target_id = a.id \
         LEFT JOIN target_route_rules r ON r.target_id = t.target_id \
         WHERE a.name = $1 \
         GROUP BY t.revision",
    )
        .bind(name)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    let mut rules: Vec<String> = row.try_get("route_rules").unwrap();
    rules.sort();
    (rules, row.try_get("revision").unwrap())
}

/// 把当前写法的 Claude 路由键换回升级前的写法，用来构造单平台 Claude 时期留在库里的数据。
fn old_route_key(key: &str) -> String {
    match key {
        "/claude" => String::new(),
        "/claude/cc" | "/claude/ha" | "/claude/na" => key["/claude".len()..].to_string(),
        other => format!("/dfcache/{}", other.strip_prefix("/claude/").unwrap()),
    }
}

/// 升级前的运行配置：内置四条路由加两条自定义路由，路由键与密钥的 allowedRoutes 都不带平台。
fn config_with_old_route_keys() -> Value {
    let mut config = Config::default();
    for (id, name, display) in [(30, "team", Some("团队路由")), (31, "plain", None)] {
        let mut route = crate::config::routes::RouteConfig::new(format!("/claude/{name}"));
        route.id = id;
        route.cache_policy.cache_type = Some(crate::config::PromptCacheStrategyType::PrefixTool);
        route.account_rule = crate::config::routes::RouteRule {
            mode: RouteRuleMode::AllowList,
            rules: vec!["7".to_string()],
        };
        if let Some(display) = display {
            route.name = display.to_string();
        }
        config.routes.routes.push(route);
    }
    config.set_request_api_key_policies([crate::config::RequestApiKeyPolicy {
        api_key: "sk-old-team-12345678".into(),
        name: "team key".into(),
        enabled: true,
        request_admission: None,
        usage_limits: Vec::new(),
        allowed_routes: vec!["/claude".into(), "/claude/cc".into(), "/claude/team".into()],
    }]);
    let mut value = serde_json::to_value(&config).unwrap();
    for route in value["routes"].as_array_mut().unwrap() {
        let new_key = route["prefix"].as_str().unwrap().to_string();
        let old_key = old_route_key(&new_key);
        // 没有另起名称的路由，名称就是照抄的前缀。
        if route["name"] == new_key {
            route["name"] = json!(old_key);
        }
        route["prefix"] = json!(old_key);
    }
    for policy in value["requestApiKeyPolicies"].as_array_mut().unwrap() {
        let allowed = policy["allowedRoutes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| json!(old_route_key(key.as_str().unwrap())))
            .collect();
        policy["allowedRoutes"] = Value::Array(allowed);
    }
    value
}

#[tokio::test]
async fn platform_prefixed_config_loads_and_is_not_rewritten() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        // 冻结的默认配置快照（内置四条 Claude 路由），再按同样的字段形态加一条 Claude 命名路由和 Gemini 的默认路由。
        let mut value: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/refactor_snapshots/config_default.json"
        )))?;
        value["runtimeConfigMigrationVersion"] =
            json!(crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION);
        let mut team = raw_route(&value, "/claude/na").clone();
        team["id"] = json!(30);
        team["prefix"] = json!("/claude/team");
        team["name"] = json!("team");
        team["cachePolicy"]["cacheType"] = json!("prefix_tool");
        team["modelRule"] = json!({"mode": "allow_list", "rules": ["claude-sonnet-4-5"]});
        let mut gemini = raw_route(&value, "/claude/na").clone();
        gemini["id"] = json!(31);
        gemini["prefix"] = json!("/gemini");
        gemini["name"] = json!("gemini default");
        gemini["platform"] = json!("gemini");
        value["routes"]
            .as_array_mut()
            .unwrap()
            .extend([team, gemini]);
        write_raw(&store, &value).await;
        let (before, version) = read_raw(&store).await;

        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (after, after_version) = read_raw(&store).await;
        assert_eq!(after_version, version + 1, "首次启动将旧配置行迁入关系表");
        assert_eq!(after, before);
        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (stable, stable_version) = read_raw(&store).await;
        assert_eq!(stable_version, after_version, "当前关系化配置不重复写入");
        assert_eq!(stable, after);

        let config = store.load_runtime_config().await?.unwrap();
        assert_eq!(
            config.runtime_config_migration_version,
            crate::config::CURRENT_RUNTIME_CONFIG_MIGRATION_VERSION
        );
        assert_eq!(config.routes.routes.len(), 6);
        for route in &config.routes.routes {
            let expected = if route.prefix.starts_with("/gemini") {
                Platform::Gemini
            } else {
                Platform::Claude
            };
            assert_eq!(route.platform, expected, "{}", route.prefix);
        }
        let team = config.routes.route_by_id(30).unwrap();
        assert_eq!(team.prefix, "/claude/team");
        assert_eq!(team.model_rule.rules, vec!["claude-sonnet-4-5"]);
        assert_eq!(config.routes.route_by_id(31).unwrap().prefix, "/gemini");

        // 再保存一次：Claude 路由不写 platform 字段，Gemini 路由写，落库的路由与原来一致。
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
async fn route_keys_without_a_platform_block_startup_until_the_migration_script_runs() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let old_config = config_with_old_route_keys();
        write_raw(&store, &old_config).await;
        // 账号路由规则与路由场景也是旧写法（规则按路径前缀匹配的年代）。
        for (name, mode, rules) in [
            (
                "old-allow",
                "allow_list",
                json!(["/cc", "/dfcache/team", "/v1"]),
            ),
            ("old-deny", "deny_list", json!(["/dfcache", "/ha/v1"])),
            ("old-star", "allow_list", json!(["*"])),
            ("old-slash", "deny_list", json!(["/"])),
            ("old-unknown", "allow_list", json!(["/elsewhere", "/na"])),
            ("no-rules", "allow_all", json!([])),
        ] {
            sqlx::query(
                "INSERT INTO accounts (name, base_url, api_key, route_mode, route_rules) \
                 VALUES ($1, 'https://example.com', 'sk-test', $2, $3)",
            )
            .bind(name)
            .bind(mode)
            .bind(rules)
            .execute(&store.pool)
            .await?;
        }
        insert_legacy_route_scenario(
            &store,
            "旧场景",
            &json!({
                "routes": old_config["routes"],
                "externalAccounts": [
                    {"id": 1, "routeMode": "allow_list", "routeRules": ["/cc", "/dfcache"]},
                    {"id": 2, "routeMode": "allow_all", "routeRules": []}
                ]
            }),
        )
        .await;
        let (before, version) = read_raw(&store).await;

        // 1. 不迁移：启动失败，报错指向迁移文档；库里的配置原样不动。
        let error = store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("必须以平台开头"), "{error}");
        assert!(
            error.contains("docs/platform-refactor/08-平台维度.md"),
            "{error}"
        );
        let (untouched, untouched_version) = read_raw(&store).await;
        assert_eq!(untouched_version, version);
        assert_eq!(untouched, before);

        // 2. 执行迁移脚本。
        sqlx::raw_sql(MIGRATION_SQL).execute(&store.pool).await?;
        let (migrated, migrated_version) = read_raw(&store).await;
        assert_eq!(migrated_version, version + 1);
        let routes = migrated["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| {
                (
                    route["id"].as_u64().unwrap(),
                    route["prefix"].as_str().unwrap().to_string(),
                    route["name"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            routes,
            [
                (1, "/claude", "/claude"),
                (2, "/claude/cc", "/claude/cc"),
                (3, "/claude/ha", "/claude/ha"),
                (4, "/claude/na", "/claude/na"),
                (30, "/claude/team", "团队路由"),
                (31, "/claude/plain", "/claude/plain"),
            ]
            .map(|(id, prefix, name)| (id, prefix.to_string(), name.to_string()))
        );
        // 路由的其它设置、配置的其它字段原样保留。
        for (old, new) in before["routes"]
            .as_array()
            .unwrap()
            .iter()
            .zip(migrated["routes"].as_array().unwrap())
        {
            let strip = |route: &Value| {
                let mut route = route.clone();
                let fields = route.as_object_mut().unwrap();
                fields.remove("prefix");
                fields.remove("name");
                route
            };
            assert_eq!(strip(old), strip(new));
        }
        let strip_migrated_fields = |config: &Value| {
            let mut config = config.clone();
            let fields = config.as_object_mut().unwrap();
            fields.remove("routes");
            fields.remove("requestApiKeyPolicies");
            config
        };
        assert_eq!(
            strip_migrated_fields(&before),
            strip_migrated_fields(&migrated)
        );
        let policy = &migrated["requestApiKeyPolicies"][0];
        assert_eq!(policy["name"], "team key");
        assert_eq!(policy["apiKey"], "sk-old-team-12345678");
        assert_eq!(
            sorted_strings(&policy["allowedRoutes"]),
            ["/claude", "/claude/cc", "/claude/team"]
        );

        // 旧账号规则先由平台键脚本改写，再回填到关系表。后续运行时查询只读关系表。
        assert_eq!(store.sync_accounts_to_normalized_storage().await?, 6);

        // 账号路由规则：片段换成路由键，/dfcache 展开成已有的命名路由，* 与 / 换成 *，不认识的保留。
        for (name, expected, revision) in [
            (
                "old-allow",
                vec!["/claude", "/claude/cc", "/claude/team"],
                2,
            ),
            (
                "old-deny",
                vec!["/claude/ha", "/claude/plain", "/claude/team"],
                2,
            ),
            ("old-star", vec!["*"], 1),
            ("old-slash", vec!["*"], 2),
            ("old-unknown", vec!["/claude/na", "/elsewhere"], 2),
            ("no-rules", vec![], 1),
        ] {
            let (rules, actual_revision) = account_rules(&store, name).await;
            assert_eq!(rules, expected, "{name}");
            assert_eq!(actual_revision, revision, "{name}");
        }
        let scenario = store.list_route_scenarios().await?.remove(0);
        assert_eq!(scenario.content["routes"], migrated["routes"]);
        assert_eq!(
            sorted_strings(&scenario.content["externalAccounts"][0]["routeRules"]),
            ["/claude/cc", "/claude/plain", "/claude/team"]
        );
        assert_eq!(
            scenario.content["externalAccounts"][1],
            json!({"id": 2, "routeMode": "allow_all", "routeRules": []})
        );

        // 3. 迁移后正常启动，不再改写；读出的配置过得了校验，路由 id 与设置没变。
        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (after, after_version) = read_raw(&store).await;
        assert_eq!(after_version, migrated_version + 1);
        assert_eq!(after, migrated);
        store
            .bootstrap_runtime_config_from_file(&Config::default())
            .await?;
        let (stable, stable_version) = read_raw(&store).await;
        assert_eq!(stable_version, after_version);
        assert_eq!(stable, after);
        let loaded = store.load_runtime_config().await?.unwrap();
        loaded
            .routes
            .validate_with_config(&loaded)
            .map_err(anyhow::Error::msg)?;
        let team = loaded.routes.route_by_id(30).unwrap();
        assert_eq!(team.prefix, "/claude/team");
        assert_eq!(team.platform, Platform::Claude);
        assert_eq!(
            team.cache_strategy_type(),
            crate::config::PromptCacheStrategyType::PrefixTool
        );
        assert_eq!(team.account_rule.rules, vec!["7"]);
        let compiled = loaded.routes.compile_with_config(&loaded);
        for endpoint in [
            "/claude/v1/messages",
            "/claude/cc/v1/messages",
            "/claude/team/v1/messages",
            "/claude/plain/v1/messages",
        ] {
            assert!(compiled.endpoint_enabled(endpoint), "{endpoint}");
        }
        for endpoint in [
            "/v1/messages",
            "/cc/v1/messages",
            "/dfcache/team/v1/messages",
        ] {
            assert!(!compiled.endpoint_enabled(endpoint), "{endpoint}");
        }

        // 4. 脚本可以重复执行：第二次不改任何数据。
        sqlx::raw_sql(MIGRATION_SQL).execute(&store.pool).await?;
        let (again, again_version) = read_raw(&store).await;
        assert_eq!(again_version, after_version);
        assert_eq!(again, migrated);
        for (name, revision) in [("old-allow", 2), ("old-deny", 2), ("old-star", 1)] {
            assert_eq!(account_rules(&store, name).await.1, revision, "{name}");
        }
        let scenario_again = store.list_route_scenarios().await?.remove(0);
        assert_eq!(scenario_again.content, scenario.content);
        assert_eq!(scenario_again.updated_at, scenario.updated_at);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

#[tokio::test]
async fn platform_route_key_migration_updates_normalized_account_rules_after_account_migration() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        let old_config = config_with_old_route_keys();
        write_raw(&store, &old_config).await;
        for (name, mode, rules) in [
            (
                "normalized-old-allow",
                "allow_list",
                json!(["/cc", "/dfcache/team", "/v1"]),
            ),
            (
                "normalized-old-deny",
                "deny_list",
                json!(["/dfcache", "/ha/v1"]),
            ),
            ("normalized-old-star", "allow_list", json!(["*"])),
        ] {
            sqlx::query(
                "INSERT INTO accounts (name, base_url, api_key, route_mode, route_rules) \
                 VALUES ($1, 'https://example.com', 'sk-test', $2, $3)",
            )
            .bind(name)
            .bind(mode)
            .bind(rules)
            .execute(&store.pool)
            .await?;
        }

        // 模拟真实升级顺序：账号先关系化，平台键脚本随后执行。
        assert_eq!(store.sync_accounts_to_normalized_storage().await?, 3);
        let (before, version) = read_raw(&store).await;
        assert_eq!(before["routes"][0]["prefix"], "");

        sqlx::raw_sql(MIGRATION_SQL).execute(&store.pool).await?;
        let (after, after_version) = read_raw(&store).await;
        assert_eq!(after_version, version + 1);
        assert_eq!(
            account_rules(&store, "normalized-old-allow").await,
            (
                vec![
                    "/claude".to_string(),
                    "/claude/cc".to_string(),
                    "/claude/team".to_string(),
                ],
                2,
            )
        );
        assert_eq!(
            account_rules(&store, "normalized-old-deny").await,
            (
                vec![
                    "/claude/ha".to_string(),
                    "/claude/plain".to_string(),
                    "/claude/team".to_string(),
                ],
                2,
            )
        );
        assert_eq!(
            account_rules(&store, "normalized-old-star").await,
            (vec!["*".to_string()], 1)
        );
        let cleared: Vec<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT name, route_rules FROM accounts WHERE name LIKE 'normalized-old-%' ORDER BY name",
        )
        .fetch_all(&store.pool)
        .await?;
        assert!(cleared.iter().all(|(_, rules)| rules == &json!([])));

        // 第二次执行不重复增加 revision，也不重复写关系明细。
        sqlx::raw_sql(MIGRATION_SQL).execute(&store.pool).await?;
        let (repeated, repeated_version) = read_raw(&store).await;
        assert_eq!(repeated, after);
        assert_eq!(repeated_version, after_version);
        assert_eq!(account_rules(&store, "normalized-old-allow").await.1, 2);
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}

#[tokio::test]
async fn migration_script_refuses_names_that_would_collide_and_transitional_shapes() {
    let Some(store) = store().await else {
        return;
    };
    let result: anyhow::Result<()> = async {
        for (extra, expected) in [
            // 换成 /claude/cc 会撞上内置路由；换成 /claude/v1 是保留名。
            (
                json!({"id": 40, "prefix": "/dfcache/cc", "name": "x"}),
                "/dfcache/cc",
            ),
            (
                json!({"id": 40, "prefix": "/dfcache/v1", "name": "x"}),
                "/dfcache/v1",
            ),
            // 开发阶段的中间形态：按平台的入口开关，或 Gemini 路由不在 /gemini 下。
            (
                json!({"id": 40, "prefix": "/dfcache/both", "name": "x",
                    "platforms": {"gemini": {"enabled": true}}}),
                "/dfcache/both",
            ),
            (
                json!({"id": 40, "prefix": "/dfcache/g", "name": "x", "platform": "gemini"}),
                "/dfcache/g",
            ),
        ] {
            let mut value = config_with_old_route_keys();
            value["routes"].as_array_mut().unwrap().push(extra);
            write_raw(&store, &value).await;
            let (before, version) = read_raw(&store).await;
            // 脚本在事务里报错：用单独的连接执行，再显式回滚（psql 会在退出时回滚）。
            let mut connection = store.pool.acquire().await?;
            let error = sqlx::raw_sql(MIGRATION_SQL)
                .execute(&mut *connection)
                .await
                .unwrap_err()
                .to_string();
            sqlx::raw_sql("ROLLBACK").execute(&mut *connection).await?;
            drop(connection);
            assert!(error.contains(expected), "{expected}: {error}");
            let (after, after_version) = read_raw(&store).await;
            assert_eq!(after_version, version, "{expected}");
            assert_eq!(after, before, "{expected}");
        }
        Ok(())
    }
    .await;
    store.drop_test_schema().await.unwrap();
    result.unwrap();
}
