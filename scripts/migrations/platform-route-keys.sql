-- 路由键迁移：把不带平台的旧路由键换成平台开头的写法（路由键就是客户端访问的地址前缀）。
--
--   ""（根入口，即 /v1/...）   ->  /claude
--   /cc、/ha、/na               ->  /claude/cc、/claude/ha、/claude/na
--   /dfcache/{name}             ->  /claude/{name}
--
-- 改动的数据：
--   1. runtime_config.config 的 routes[].prefix（名称照抄旧前缀或为空时一并换成新前缀）
--      与 requestApiKeyPolicies[].allowedRoutes
--   2. accounts.route_rules 或关系化后的 target_route_rules（账号路由规则）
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

CREATE OR REPLACE FUNCTION pg_temp.set_scenario_json_path(
    document jsonb,
    path_parts text[],
    part_index integer,
    replacement jsonb
) RETURNS jsonb
LANGUAGE plpgsql IMMUTABLE AS $fn$
DECLARE
    path_key text;
    child jsonb;
    array_index integer;
    expanded jsonb;
BEGIN
    IF part_index > cardinality(path_parts) THEN
        RETURN replacement;
    END IF;
    path_key := replace(replace(path_parts[part_index], '~1', '/'), '~0', '~');
    IF jsonb_typeof(document) = 'object' THEN
        child := document -> path_key;
        RETURN jsonb_set(
            document,
            ARRAY[path_key],
            pg_temp.set_scenario_json_path(child, path_parts, part_index + 1, replacement),
            true
        );
    ELSIF jsonb_typeof(document) = 'array' THEN
        array_index := path_key::integer;
        expanded := document;
        WHILE jsonb_array_length(expanded) <= array_index LOOP
            expanded := expanded || 'null'::jsonb;
        END LOOP;
        child := expanded -> array_index;
        RETURN jsonb_set(
            expanded,
            ARRAY[array_index::text],
            pg_temp.set_scenario_json_path(child, path_parts, part_index + 1, replacement),
            true
        );
    END IF;
    RAISE EXCEPTION 'scenario field parent is scalar at %', path_key;
END
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.scenario_snapshot_content(snapshot_set_id bigint)
RETURNS jsonb
LANGUAGE plpgsql STABLE AS $fn$
DECLARE
    field record;
    result jsonb := 'null'::jsonb;
    field_value jsonb;
    path_parts text[];
BEGIN
    FOR field IN EXECUTE $sql$
        SELECT field_path, value_kind, boolean_value, integer_value, numeric_value, text_value
        FROM route_scenario_fields WHERE set_id = $1
        ORDER BY length(field_path), field_path
    $sql$ USING snapshot_set_id
    LOOP
        field_value := CASE field.value_kind
            WHEN 'null' THEN 'null'::jsonb
            WHEN 'boolean' THEN to_jsonb(field.boolean_value)
            WHEN 'integer' THEN to_jsonb(field.integer_value)
            WHEN 'numeric' THEN field.numeric_value::jsonb
            WHEN 'text' THEN to_jsonb(field.text_value)
            WHEN 'array' THEN '[]'::jsonb
            WHEN 'object' THEN '{}'::jsonb
            ELSE NULL
        END;
        IF field_value IS NULL THEN
            RAISE EXCEPTION 'unknown scenario field kind %', field.value_kind;
        END IF;
        IF field.field_path = '' THEN
            result := field_value;
        ELSE
            path_parts := string_to_array(substr(field.field_path, 2), '/');
            result := pg_temp.set_scenario_json_path(result, path_parts, 1, field_value);
        END IF;
    END LOOP;
    RETURN result;
END
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.route_scenario_rows()
RETURNS TABLE(scenario_id bigint, revision bigint, content jsonb)
LANGUAGE plpgsql STABLE AS $fn$
DECLARE
    scenario_row record;
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'route_scenarios'
          AND column_name = 'content'
    ) THEN
        RETURN QUERY EXECUTE 'SELECT id, revision, content FROM route_scenarios';
    ELSIF to_regclass('route_scenario_versions') IS NOT NULL
       AND to_regclass('route_scenario_fields') IS NOT NULL
       AND EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = current_schema()
              AND table_name = 'route_scenario_fields'
              AND column_name = 'value_kind'
       ) THEN
        FOR scenario_row IN EXECUTE $sql$
            SELECT s.id, s.revision, v.set_id
            FROM route_scenarios s
            JOIN route_scenario_versions v
              ON v.scenario_id = s.id AND v.revision = s.revision
            ORDER BY s.id
        $sql$
        LOOP
            scenario_id := scenario_row.id;
            revision := scenario_row.revision;
            content := pg_temp.scenario_snapshot_content(scenario_row.set_id);
            RETURN NEXT;
        END LOOP;
    END IF;
END
$fn$;

CREATE OR REPLACE FUNCTION pg_temp.write_scenario_snapshot(
    target_scenario_id bigint,
    target_revision bigint,
    snapshot_content jsonb
) RETURNS void
LANGUAGE plpgsql AS $fn$
DECLARE
    snapshot_set_id bigint;
BEGIN
    snapshot_set_id := nextval('route_scenario_set_ids');
    INSERT INTO route_sets (set_id, kind, revision)
    VALUES (snapshot_set_id, 'scenario', target_revision);
    INSERT INTO route_scenario_versions (scenario_id, revision, set_id)
    VALUES (target_scenario_id, target_revision, snapshot_set_id);

    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'route_scenario_fields'
          AND column_name = 'value_kind'
    ) THEN
        EXECUTE $sql$
            WITH RECURSIVE nodes(field_path, value) AS (
                SELECT ''::text, $1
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
                           CASE
                               WHEN value #>> '{}' ~ '^-?(0|[1-9][0-9]*)$'
                                    AND (value #>> '{}')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807
                                   THEN 'integer'
                               ELSE 'numeric'
                           END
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
        $sql$ USING snapshot_content, snapshot_set_id;
    ELSE
        EXECUTE $sql$
            WITH RECURSIVE nodes(field_path, value) AS (
                SELECT ''::text, $1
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
            INSERT INTO route_scenario_fields (set_id, field_path, value)
            SELECT $2, field_path,
                   CASE WHEN jsonb_typeof(value) = 'object' THEN '{}'::jsonb
                        WHEN jsonb_typeof(value) = 'array' THEN '[]'::jsonb
                        ELSE value END
            FROM nodes
        $sql$ USING snapshot_content, snapshot_set_id;
    END IF;
END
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
        FROM pg_temp.route_scenario_rows(),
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
--
-- 关系化账号迁移可能已经先于本脚本执行。此时旧 accounts.route_rules 已经
-- 清空，规则在 target_route_rules 中。先构造关系表的迁移结果，后面只对发生
-- 变化的目标重写明细和 revision，保证本脚本在两种升级顺序下都可重复执行。
CREATE TEMP TABLE pg_temp.platform_route_rules_migrated (
    target_id bigint NOT NULL,
    position integer NOT NULL,
    route_pattern text NOT NULL,
    enabled boolean NOT NULL,
    PRIMARY KEY (target_id, position)
) ON COMMIT DROP;

CREATE TEMP TABLE pg_temp.platform_route_rule_leftovers (
    target_id bigint NOT NULL,
    route_pattern text
) ON COMMIT DROP;

DO $relation_rules$
BEGIN
    -- 老库在执行本脚本时还没有关系化账号表。用动态 SQL 保持脚本可在
    -- 关系化迁移前执行，关系表存在时再迁移其中的规则。
    IF to_regclass('target_route_rules') IS NOT NULL
       AND to_regclass('upstream_targets') IS NOT NULL THEN
        EXECUTE $sql$
            WITH named AS (
                SELECT COALESCE(array_agg(DISTINCT route->>'prefix'), '{}') AS keys
                FROM runtime_config,
                    jsonb_array_elements(CASE WHEN jsonb_typeof(config->'routes') = 'array'
                        THEN config->'routes' ELSE '[]'::jsonb END) AS route
                WHERE pg_temp.is_claude_named_route(route->>'prefix')
            ), converted AS (
                SELECT target.target_id, target.enabled, target.position AS source_position,
                       mapped.new_rule
                FROM target_route_rules AS target
                CROSS JOIN named
                CROSS JOIN LATERAL (
                    SELECT unnest(named.keys) AS new_rule
                    WHERE '/' || btrim(lower(btrim(target.route_pattern)), '/') = '/dfcache'
                    UNION ALL
                    SELECT pg_temp.new_route_rule(target.route_pattern)
                    WHERE '/' || btrim(lower(btrim(target.route_pattern)), '/') <> '/dfcache'
                ) AS mapped
                WHERE btrim(mapped.new_rule) <> ''
            ), deduplicated AS (
                SELECT target_id, new_rule, bool_or(enabled) AS enabled,
                       min(source_position) AS source_position
                FROM converted
                GROUP BY target_id, new_rule
            ), numbered AS (
                SELECT target_id,
                       row_number() OVER (PARTITION BY target_id ORDER BY source_position, new_rule)::integer - 1 AS position,
                       new_rule AS route_pattern,
                       enabled
                FROM deduplicated
            )
            INSERT INTO pg_temp.platform_route_rules_migrated
                (target_id, position, route_pattern, enabled)
            SELECT target_id, position, route_pattern, enabled
            FROM numbered
        $sql$;
        EXECUTE $sql$
            INSERT INTO pg_temp.platform_route_rule_leftovers (target_id, route_pattern)
            SELECT target_id, route_pattern
            FROM pg_temp.platform_route_rules_migrated
            WHERE route_pattern IS NULL
               OR route_pattern !~ '^/(claude|gemini)(/[a-z0-9._-]+)?$'
               OR route_pattern ~ '^/(claude|gemini)/(v1|v1beta|api)$'
        $sql$;
    END IF;
END
$relation_rules$;

CREATE TEMP TABLE pg_temp.platform_route_rules_changed (
    target_id bigint PRIMARY KEY
) ON COMMIT DROP;

DO $relation_rules_apply$
BEGIN
    IF to_regclass('target_route_rules') IS NOT NULL
       AND to_regclass('upstream_targets') IS NOT NULL THEN
        EXECUTE $sql$
            WITH differences AS (
                (SELECT target_id, position, route_pattern, enabled
                 FROM target_route_rules
                 EXCEPT
                 SELECT target_id, position, route_pattern, enabled
                 FROM pg_temp.platform_route_rules_migrated)
                UNION
                (SELECT target_id, position, route_pattern, enabled
                 FROM pg_temp.platform_route_rules_migrated
                 EXCEPT
                 SELECT target_id, position, route_pattern, enabled
                 FROM target_route_rules)
            )
            INSERT INTO pg_temp.platform_route_rules_changed (target_id)
            SELECT DISTINCT target_id
            FROM differences
        $sql$;
        EXECUTE $sql$
            UPDATE upstream_targets AS target
            SET revision = target.revision + 1,
                updated_at = now()
            WHERE target.target_id IN (SELECT target_id FROM pg_temp.platform_route_rules_changed)
        $sql$;
        EXECUTE $sql$
            UPDATE accounts AS a
            SET revision = target.revision,
                updated_at = now()
            FROM upstream_targets AS target
            WHERE a.id = target.target_id
              AND a.id IN (SELECT target_id FROM pg_temp.platform_route_rules_changed)
              AND a.route_rules = '[]'::jsonb
        $sql$;
        EXECUTE $sql$
            DELETE FROM target_route_rules AS target
            USING pg_temp.platform_route_rules_changed AS changed
            WHERE target.target_id = changed.target_id
        $sql$;
        EXECUTE $sql$
            INSERT INTO target_route_rules (target_id, position, route_pattern, enabled, revision)
            SELECT migrated.target_id, migrated.position, migrated.route_pattern, migrated.enabled,
                   target.revision
            FROM pg_temp.platform_route_rules_migrated AS migrated
            JOIN upstream_targets AS target ON target.target_id = migrated.target_id
            WHERE migrated.target_id IN (
                SELECT target_id FROM pg_temp.platform_route_rules_changed
            )
        $sql$;
    END IF;
END
$relation_rules_apply$;

-- 旧账号列仍可能存在于尚未完成关系化的库，继续迁移它们。关系化后的账号
-- route_rules 为空，不会被重复增加 revision。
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

-- 3. 路由场景。保留旧版本，关系化快照存在时创建新的冻结版本。
CREATE TEMP TABLE pg_temp.platform_route_scenarios_migrated (
    scenario_id bigint PRIMARY KEY,
    old_revision bigint NOT NULL,
    content jsonb NOT NULL
) ON COMMIT DROP;

INSERT INTO pg_temp.platform_route_scenarios_migrated (scenario_id, old_revision, content)
SELECT scenario_id, revision, pg_temp.migrate_scenario(content)
FROM pg_temp.route_scenario_rows()
WHERE jsonb_typeof(content) = 'object'
  AND content IS DISTINCT FROM pg_temp.migrate_scenario(content);

DO $scenario_snapshots$
DECLARE
    scenario_row RECORD;
    next_revision bigint;
BEGIN
    IF to_regclass('route_sets') IS NOT NULL
       AND to_regclass('route_scenario_versions') IS NOT NULL
       AND to_regclass('route_scenario_fields') IS NOT NULL
       AND to_regclass('route_scenario_set_ids') IS NOT NULL THEN
        FOR scenario_row IN
            SELECT scenario_id, old_revision, content
            FROM pg_temp.platform_route_scenarios_migrated
            ORDER BY scenario_id
        LOOP
            next_revision := scenario_row.old_revision + 1;
            PERFORM pg_temp.write_scenario_snapshot(
                scenario_row.scenario_id, next_revision, scenario_row.content);
            IF EXISTS (
                SELECT 1 FROM information_schema.columns
                WHERE table_schema = current_schema()
                  AND table_name = 'route_scenarios'
                  AND column_name = 'content'
            ) THEN
                EXECUTE 'UPDATE route_scenarios SET content=$1, revision=$2, updated_at=now() WHERE id=$3'
                USING scenario_row.content, next_revision, scenario_row.scenario_id;
            ELSE
                UPDATE route_scenarios
                SET revision = next_revision, updated_at = now()
                WHERE id = scenario_row.scenario_id;
            END IF;
        END LOOP;
    ELSE
        IF EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = current_schema()
              AND table_name = 'route_scenarios'
              AND column_name = 'content'
        ) THEN
            EXECUTE $sql$
                UPDATE route_scenarios AS target
                SET content = migrated.content, updated_at = now()
                FROM pg_temp.platform_route_scenarios_migrated AS migrated
                WHERE target.id = migrated.scenario_id
            $sql$;
        ELSE
            RAISE EXCEPTION 'scenario snapshot storage is missing for route_scenarios';
        END IF;
    END IF;
END
$scenario_snapshots$;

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
    SELECT 'target_route_rules.route_pattern', target_id::text, route_pattern
    FROM pg_temp.platform_route_rule_leftovers
    UNION ALL
    SELECT 'route_scenarios.routes[].prefix', scenario.name, route->>'prefix'
    FROM pg_temp.route_scenario_rows() AS scenario_snapshot
    JOIN route_scenarios AS scenario ON scenario.id = scenario_snapshot.scenario_id,
        jsonb_array_elements(CASE WHEN jsonb_typeof(scenario_snapshot.content->'routes') = 'array'
            THEN scenario_snapshot.content->'routes' ELSE '[]'::jsonb END) AS route
    UNION ALL
    SELECT 'route_scenarios.externalAccounts[].routeRules', scenario.name, rule
    FROM pg_temp.route_scenario_rows() AS scenario_snapshot
    JOIN route_scenarios AS scenario ON scenario.id = scenario_snapshot.scenario_id,
        jsonb_array_elements(CASE WHEN jsonb_typeof(scenario_snapshot.content->'externalAccounts') = 'array'
            THEN scenario_snapshot.content->'externalAccounts' ELSE '[]'::jsonb END) AS account,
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
