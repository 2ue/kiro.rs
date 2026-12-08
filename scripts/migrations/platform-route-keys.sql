-- 路由键迁移：把不带平台的旧路由键换成平台开头的写法（路由键就是客户端访问的地址前缀）。
--
--   ""（根入口，即 /v1/...）   ->  /claude
--   /cc、/ha、/na               ->  /claude/cc、/claude/ha、/claude/na
--   /dfcache/{name}             ->  /claude/{name}
--
-- 改动的数据：
--   1. runtime_config.config 的 routes[].prefix（名称照抄旧前缀或为空时一并换成新前缀）
--      与 requestApiKeyPolicies[].allowedRoutes
--   2. accounts.route_rules（账号路由规则）
--   3. route_scenarios.content 的 routes[] 与 externalAccounts[].routeRules
--
-- 账号路由规则以前按路径前缀匹配，现在写路由键、完全一致才匹配：
--   *、/                 ->  *（以前 / 匹配全部入口）
--   /v1                  ->  /claude
--   /cc、/cc/v1          ->  /claude/cc（/ha、/na 同理）
--   /dfcache/{name}      ->  /claude/{name}
--   /dfcache             ->  展开成迁移时已有的全部 Claude 命名路由（以后新建的路由不会自动算进去）
--   其它写法             ->  原样保留，由末尾的检查查询列出，需要手工处理
--
-- 已经带平台的值（/claude...、/gemini...）不动，脚本可以重复执行。
--
-- 用法（停掉服务、备份数据库之后）：
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f scripts/migrations/platform-route-keys.sql
-- 完整步骤见 docs/platform-refactor/08-平台维度.md 第 10 节。

BEGIN;

CREATE OR REPLACE FUNCTION pg_temp.new_route_key(old_key text) RETURNS text
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT CASE
        WHEN k ~ '^/(claude|gemini)(/|$)' THEN k
        WHEN k IN ('', '/v1') THEN '/claude'
        WHEN k IN ('/cc', '/ha', '/na') THEN '/claude' || k
        WHEN k ~ '^/dfcache/[a-z0-9._-]+$' THEN '/claude/' || substr(k, length('/dfcache/') + 1)
        ELSE k
    END
    FROM (
        SELECT regexp_replace('/' || btrim(btrim(COALESCE(old_key, '')), '/'), '^/$', '') AS k
    ) AS normalized
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.new_route_rule(old_rule text) RETURNS text
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT CASE
        WHEN r IN ('*', '/') THEN '*'
        WHEN r ~ '^/(claude|gemini)(/|$)' THEN r
        ELSE pg_temp.new_route_key(regexp_replace(r, '/v1$', ''))
    END
    FROM (
        SELECT CASE
            WHEN btrim(old_rule) = '*' THEN '*'
            ELSE '/' || btrim(lower(btrim(old_rule)), '/')
        END AS r
    ) AS normalized
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.is_claude_named_route(route_key text) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT route_key ~ '^/claude/[^/]+$'
        AND route_key NOT IN ('/claude/cc', '/claude/ha', '/claude/na')
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.migrate_routes(routes jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT COALESCE(jsonb_agg(
        route || jsonb_build_object(
            'prefix', pg_temp.new_route_key(route->>'prefix'),
            'name', CASE
                WHEN COALESCE(route->>'name', '') IN ('', COALESCE(route->>'prefix', ''))
                    THEN pg_temp.new_route_key(route->>'prefix')
                ELSE route->>'name'
            END)
        ORDER BY ord), '[]'::jsonb)
    FROM jsonb_array_elements(routes) WITH ORDINALITY AS item(route, ord)
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.migrate_key_policies(policies jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT COALESCE(jsonb_agg(
        CASE WHEN jsonb_typeof(policy->'allowedRoutes') = 'array'
            THEN policy || jsonb_build_object('allowedRoutes', (
                SELECT COALESCE(
                    jsonb_agg(DISTINCT to_jsonb(pg_temp.new_route_key(allowed))), '[]'::jsonb)
                FROM jsonb_array_elements_text(policy->'allowedRoutes') AS a(allowed)))
            ELSE policy
        END
        ORDER BY ord), '[]'::jsonb)
    FROM jsonb_array_elements(policies) WITH ORDINALITY AS item(policy, ord)
$fn$;

-- named_routes：规则 /dfcache 展开成的路由键（迁移时已有的 Claude 命名路由）。
CREATE OR REPLACE FUNCTION pg_temp.migrate_route_rules(rules jsonb, named_routes text[])
RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT COALESCE(jsonb_agg(DISTINCT to_jsonb(converted.new_rule)), '[]'::jsonb)
    FROM jsonb_array_elements_text(rules) AS old(rule)
    CROSS JOIN LATERAL (
        SELECT unnest(named_routes) AS new_rule
        WHERE '/' || btrim(lower(btrim(old.rule)), '/') = '/dfcache'
        UNION ALL
        SELECT pg_temp.new_route_rule(old.rule)
        WHERE '/' || btrim(lower(btrim(old.rule)), '/') <> '/dfcache'
    ) AS converted
    WHERE btrim(old.rule) <> ''
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.migrate_scenario(content jsonb) RETURNS jsonb
LANGUAGE sql IMMUTABLE AS $fn$
    WITH routes AS (
        SELECT CASE WHEN jsonb_typeof(content->'routes') = 'array'
            THEN pg_temp.migrate_routes(content->'routes') END AS migrated
    ), named AS (
        SELECT COALESCE(array_agg(route->>'prefix'), '{}') AS keys
        FROM routes, jsonb_array_elements(COALESCE(routes.migrated, '[]'::jsonb)) AS route
        WHERE pg_temp.is_claude_named_route(route->>'prefix')
    )
    SELECT content
        || CASE WHEN routes.migrated IS NOT NULL
            THEN jsonb_build_object('routes', routes.migrated) ELSE '{}'::jsonb END
        || CASE WHEN jsonb_typeof(content->'externalAccounts') = 'array'
            THEN jsonb_build_object('externalAccounts', (
                SELECT COALESCE(jsonb_agg(
                    CASE WHEN jsonb_typeof(account->'routeRules') = 'array'
                        THEN account || jsonb_build_object('routeRules',
                            pg_temp.migrate_route_rules(account->'routeRules', named.keys))
                        ELSE account
                    END
                    ORDER BY ord), '[]'::jsonb)
                FROM jsonb_array_elements(content->'externalAccounts')
                    WITH ORDINALITY AS item(account, ord)))
            ELSE '{}'::jsonb END
    FROM routes, named
$fn$;

-- 迁移前检查：换名后会撞上内置路由或保留名的自定义路由、开发阶段的中间形态，都不在脚本的处理范围内。
DO $check$
DECLARE
    conflicts text;
    transitional text;
BEGIN
    WITH all_routes AS (
        SELECT route
        FROM runtime_config,
            jsonb_array_elements(CASE WHEN jsonb_typeof(config->'routes') = 'array'
                THEN config->'routes' ELSE '[]'::jsonb END) AS route
        UNION ALL
        SELECT route
        FROM route_scenarios,
            jsonb_array_elements(CASE WHEN jsonb_typeof(content->'routes') = 'array'
                THEN content->'routes' ELSE '[]'::jsonb END) AS route
    )
    SELECT
        string_agg(DISTINCT route->>'prefix', '、')
            FILTER (WHERE route->>'prefix' ~ '^/dfcache/(cc|ha|na|v1|v1beta|api)$'),
        string_agg(DISTINCT route->>'prefix', '、')
            FILTER (WHERE route ? 'platforms'
                OR (route->>'platform' = 'gemini' AND route->>'prefix' !~ '^/gemini(/|$)'))
    INTO conflicts, transitional
    FROM all_routes;
    IF conflicts IS NOT NULL THEN
        RAISE EXCEPTION '以下自定义路由换成 /claude/{名字} 后会与内置路由或保留名冲突，请先在旧版本的控制台改名再迁移：%', conflicts;
    END IF;
    IF transitional IS NOT NULL THEN
        RAISE EXCEPTION '以下路由是开发阶段的中间形态（带 platforms，或 Gemini 路由不在 /gemini 下），脚本不处理，请按新写法重建这几条路由：%', transitional;
    END IF;
END
$check$;

-- 1. 运行配置：路由键、密钥的 allowedRoutes。
UPDATE runtime_config AS target
SET config = migrated.new_config, version = target.version + 1, updated_at = now()
FROM (
    SELECT id, config
        || CASE WHEN jsonb_typeof(config->'routes') = 'array'
            THEN jsonb_build_object('routes', pg_temp.migrate_routes(config->'routes'))
            ELSE '{}'::jsonb END
        || CASE WHEN jsonb_typeof(config->'requestApiKeyPolicies') = 'array'
            THEN jsonb_build_object('requestApiKeyPolicies',
                pg_temp.migrate_key_policies(config->'requestApiKeyPolicies'))
            ELSE '{}'::jsonb END AS new_config
    FROM runtime_config
) AS migrated
WHERE target.id = migrated.id AND target.config IS DISTINCT FROM migrated.new_config;

-- 2. 账号路由规则。
WITH named AS (
    SELECT COALESCE(array_agg(DISTINCT route->>'prefix'), '{}') AS keys
    FROM runtime_config,
        jsonb_array_elements(CASE WHEN jsonb_typeof(config->'routes') = 'array'
            THEN config->'routes' ELSE '[]'::jsonb END) AS route
    WHERE pg_temp.is_claude_named_route(route->>'prefix')
)
UPDATE accounts AS target
SET route_rules = pg_temp.migrate_route_rules(target.route_rules, named.keys),
    revision = target.revision + 1, updated_at = now()
FROM named
WHERE jsonb_typeof(target.route_rules) = 'array'
    AND target.route_rules <> '[]'::jsonb
    AND target.route_rules
        IS DISTINCT FROM pg_temp.migrate_route_rules(target.route_rules, named.keys);

-- 3. 路由场景。
UPDATE route_scenarios AS target
SET content = pg_temp.migrate_scenario(target.content), updated_at = now()
WHERE jsonb_typeof(target.content) = 'object'
    AND target.content IS DISTINCT FROM pg_temp.migrate_scenario(target.content);

-- 检查：下面的查询应该没有结果。有结果说明还有脚本不认识的写法：路由键（routes、allowedRoutes）不合法时
-- 服务启动会报错；账号规则不合法时不报错，但这条规则不匹配任何路由。请按结果手工改掉再启动。
WITH leftovers AS (
    SELECT 'runtime_config.routes[].prefix' AS place, id::text AS owner, route->>'prefix' AS value
    FROM runtime_config,
        jsonb_array_elements(CASE WHEN jsonb_typeof(config->'routes') = 'array'
            THEN config->'routes' ELSE '[]'::jsonb END) AS route
    UNION ALL
    SELECT 'runtime_config.requestApiKeyPolicies[].allowedRoutes',
        COALESCE(NULLIF(policy->>'name', ''), '(未命名密钥)'), allowed
    FROM runtime_config,
        jsonb_array_elements(CASE WHEN jsonb_typeof(config->'requestApiKeyPolicies') = 'array'
            THEN config->'requestApiKeyPolicies' ELSE '[]'::jsonb END) AS policy,
        jsonb_array_elements_text(CASE WHEN jsonb_typeof(policy->'allowedRoutes') = 'array'
            THEN policy->'allowedRoutes' ELSE '[]'::jsonb END) AS allowed
    UNION ALL
    SELECT 'accounts.route_rules', name, rule
    FROM accounts,
        jsonb_array_elements_text(CASE WHEN jsonb_typeof(route_rules) = 'array'
            THEN route_rules ELSE '[]'::jsonb END) AS rule
    WHERE rule <> '*'
    UNION ALL
    SELECT 'route_scenarios.content.routes[].prefix', name, route->>'prefix'
    FROM route_scenarios,
        jsonb_array_elements(CASE WHEN jsonb_typeof(content->'routes') = 'array'
            THEN content->'routes' ELSE '[]'::jsonb END) AS route
    UNION ALL
    SELECT 'route_scenarios.content.externalAccounts[].routeRules', name, rule
    FROM route_scenarios,
        jsonb_array_elements(CASE WHEN jsonb_typeof(content->'externalAccounts') = 'array'
            THEN content->'externalAccounts' ELSE '[]'::jsonb END) AS account,
        jsonb_array_elements_text(CASE WHEN jsonb_typeof(account->'routeRules') = 'array'
            THEN account->'routeRules' ELSE '[]'::jsonb END) AS rule
    WHERE rule <> '*'
)
SELECT place, owner, value
FROM leftovers
WHERE value IS NULL
    OR value !~ '^/(claude|gemini)(/[a-z0-9._-]+)?$'
    OR value ~ '^/(claude|gemini)/(v1|v1beta|api)$'
ORDER BY place, owner, value;

COMMIT;
