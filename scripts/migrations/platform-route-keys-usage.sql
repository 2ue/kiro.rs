-- 可选：把历史用量里的入口地址换成平台开头的写法，让“按路由”的统计在迁移前后连续。
--
--   /v1/...                  ->  /claude/v1/...
--   /cc/v1/...（/ha、/na）   ->  /claude/cc/v1/...
--   /dfcache/{name}/v1/...   ->  /claude/{name}/v1/...
--
-- 不执行也不影响服务：历史记录仍按旧入口显示（/cc、/dfcache/{name}，根入口显示为 /），与新地址的统计分成两行。
--
-- 改动的数据：
--   1. usage_records 的 endpoint 列与 data.endpoint（只改 Claude 平台的记录）
--   2. 汇总表里 endpoint 维度的键：usage_rollup_totals、usage_rollup_time_buckets，以及按平台拆分的
--      usage_rollup_totals_p_claude、usage_rollup_time_buckets_p_claude
--
-- 注意：
--   - 请在新版本开始接请求之前执行（与 platform-route-keys.sql 同一个停机窗口）。汇总表里新键已经存在的行
--     不会合并，只会跳过并在末尾的查询里列出。
--   - usage_records 很大时这是一次全表更新，耗时与表膨胀都要考虑；可以只执行第 2 步（汇总表行数很少），
--     这样总览与趋势连续，只有明细列表里的历史记录还显示旧地址。
--   - 可以重复执行。
--
-- 用法：
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f scripts/migrations/platform-route-keys-usage.sql

BEGIN;

CREATE OR REPLACE FUNCTION pg_temp.new_endpoint(old_endpoint text) RETURNS text
LANGUAGE sql IMMUTABLE AS $fn$
    SELECT CASE
        WHEN old_endpoint ~ '^/(claude|gemini)(/|$)' THEN old_endpoint
        WHEN old_endpoint ~ '^/v1(/|$)' THEN '/claude' || old_endpoint
        WHEN old_endpoint ~ '^/(cc|ha|na)/v1(/|$)' THEN '/claude' || old_endpoint
        WHEN old_endpoint ~ '^/dfcache/[a-z0-9._-]+/v1(/|$)'
            THEN '/claude/' || substr(old_endpoint, length('/dfcache/') + 1)
        ELSE old_endpoint
    END
$fn$;

-- 1. 明细。
UPDATE usage_records
SET endpoint = pg_temp.new_endpoint(endpoint),
    data = CASE WHEN data ? 'endpoint'
        THEN jsonb_set(data, '{endpoint}', to_jsonb(pg_temp.new_endpoint(endpoint)))
        ELSE data END
WHERE platform = 'claude'
    AND endpoint <> pg_temp.new_endpoint(endpoint);

-- 2. 汇总表的 endpoint 维度。新键已经存在的行跳过（不合并）。
UPDATE usage_rollup_totals AS target
SET dimension_key = pg_temp.new_endpoint(target.dimension_key)
WHERE target.dimension = 'endpoint'
    AND target.dimension_key <> pg_temp.new_endpoint(target.dimension_key)
    AND NOT EXISTS (
        SELECT 1 FROM usage_rollup_totals AS taken
        WHERE taken.dimension = 'endpoint'
            AND taken.dimension_key = pg_temp.new_endpoint(target.dimension_key));

UPDATE usage_rollup_time_buckets AS target
SET dimension_key = pg_temp.new_endpoint(target.dimension_key)
WHERE target.dimension = 'endpoint'
    AND target.dimension_key <> pg_temp.new_endpoint(target.dimension_key)
    AND NOT EXISTS (
        SELECT 1 FROM usage_rollup_time_buckets AS taken
        WHERE taken.bucket_start = target.bucket_start
            AND taken.dimension = 'endpoint'
            AND taken.dimension_key = pg_temp.new_endpoint(target.dimension_key));

UPDATE usage_rollup_totals_p_claude AS target
SET dimension_key = pg_temp.new_endpoint(target.dimension_key)
WHERE target.dimension = 'endpoint'
    AND target.dimension_key <> pg_temp.new_endpoint(target.dimension_key)
    AND NOT EXISTS (
        SELECT 1 FROM usage_rollup_totals_p_claude AS taken
        WHERE taken.dimension = 'endpoint'
            AND taken.dimension_key = pg_temp.new_endpoint(target.dimension_key));

UPDATE usage_rollup_time_buckets_p_claude AS target
SET dimension_key = pg_temp.new_endpoint(target.dimension_key)
WHERE target.dimension = 'endpoint'
    AND target.dimension_key <> pg_temp.new_endpoint(target.dimension_key)
    AND NOT EXISTS (
        SELECT 1 FROM usage_rollup_time_buckets_p_claude AS taken
        WHERE taken.bucket_start = target.bucket_start
            AND taken.dimension = 'endpoint'
            AND taken.dimension_key = pg_temp.new_endpoint(target.dimension_key));

-- 检查：还留着旧入口地址的行数（应该都是 0；不是 0 的汇总表说明新键已经存在，被跳过了）。
SELECT 'usage_records' AS place, count(*) AS rows_left
FROM usage_records
WHERE platform = 'claude' AND endpoint <> pg_temp.new_endpoint(endpoint)
UNION ALL
SELECT 'usage_rollup_totals', count(*) FROM usage_rollup_totals
WHERE dimension = 'endpoint' AND dimension_key <> pg_temp.new_endpoint(dimension_key)
UNION ALL
SELECT 'usage_rollup_time_buckets', count(*) FROM usage_rollup_time_buckets
WHERE dimension = 'endpoint' AND dimension_key <> pg_temp.new_endpoint(dimension_key)
UNION ALL
SELECT 'usage_rollup_totals_p_claude', count(*) FROM usage_rollup_totals_p_claude
WHERE dimension = 'endpoint' AND dimension_key <> pg_temp.new_endpoint(dimension_key)
UNION ALL
SELECT 'usage_rollup_time_buckets_p_claude', count(*) FROM usage_rollup_time_buckets_p_claude
WHERE dimension = 'endpoint' AND dimension_key <> pg_temp.new_endpoint(dimension_key);

COMMIT;
