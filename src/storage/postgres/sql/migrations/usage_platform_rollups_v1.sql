ALTER TABLE usage_records ADD COLUMN IF NOT EXISTS platform_rollup_generation BIGINT NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS usage_platform_coverage (
    platform TEXT PRIMARY KEY CHECK(platform IN ('claude','gemini')),
    generation BIGINT NOT NULL DEFAULT 1,
    totals_exact BOOLEAN NOT NULL DEFAULT FALSE,
    exact_from TIMESTAMPTZ NOT NULL DEFAULT now(),
    detail_available_from TIMESTAMPTZ NOT NULL DEFAULT now(),
    r6_source_exact BOOLEAN NOT NULL DEFAULT FALSE,
    source TEXT NOT NULL DEFAULT 'uninitialized',
    proof TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS usage_rollup_totals_p_claude (LIKE usage_rollup_totals INCLUDING ALL);
CREATE TABLE IF NOT EXISTS usage_rollup_totals_p_gemini (LIKE usage_rollup_totals INCLUDING ALL);
CREATE OR REPLACE VIEW usage_platform_rollup_totals AS SELECT 'claude'::text AS platform, * FROM usage_rollup_totals_p_claude UNION ALL SELECT 'gemini'::text AS platform, * FROM usage_rollup_totals_p_gemini;
CREATE TABLE IF NOT EXISTS usage_rollup_time_buckets_p_claude (LIKE usage_rollup_time_buckets INCLUDING ALL);
CREATE TABLE IF NOT EXISTS usage_rollup_time_buckets_p_gemini (LIKE usage_rollup_time_buckets INCLUDING ALL);
CREATE OR REPLACE VIEW usage_platform_rollup_time_buckets AS SELECT 'claude'::text AS platform, * FROM usage_rollup_time_buckets_p_claude UNION ALL SELECT 'gemini'::text AS platform, * FROM usage_rollup_time_buckets_p_gemini;
CREATE TABLE IF NOT EXISTS usage_cache_read_totals_p_claude (LIKE usage_cache_read_totals INCLUDING ALL);
CREATE TABLE IF NOT EXISTS usage_cache_read_totals_p_gemini (LIKE usage_cache_read_totals INCLUDING ALL);
CREATE OR REPLACE VIEW usage_platform_cache_read_totals AS SELECT 'claude'::text AS platform, * FROM usage_cache_read_totals_p_claude UNION ALL SELECT 'gemini'::text AS platform, * FROM usage_cache_read_totals_p_gemini;
CREATE TABLE IF NOT EXISTS usage_cache_read_rollup_time_buckets_p_claude (LIKE usage_cache_read_rollup_time_buckets INCLUDING ALL);
CREATE TABLE IF NOT EXISTS usage_cache_read_rollup_time_buckets_p_gemini (LIKE usage_cache_read_rollup_time_buckets INCLUDING ALL);
CREATE OR REPLACE VIEW usage_platform_cache_read_time_buckets AS SELECT 'claude'::text AS platform, * FROM usage_cache_read_rollup_time_buckets_p_claude UNION ALL SELECT 'gemini'::text AS platform, * FROM usage_cache_read_rollup_time_buckets_p_gemini;
CREATE TABLE IF NOT EXISTS usage_duration_rollup_time_buckets_p_claude (LIKE usage_duration_rollup_time_buckets INCLUDING ALL);
CREATE TABLE IF NOT EXISTS usage_duration_rollup_time_buckets_p_gemini (LIKE usage_duration_rollup_time_buckets INCLUDING ALL);
CREATE OR REPLACE VIEW usage_platform_duration_time_buckets AS SELECT 'claude'::text AS platform, * FROM usage_duration_rollup_time_buckets_p_claude UNION ALL SELECT 'gemini'::text AS platform, * FROM usage_duration_rollup_time_buckets_p_gemini;
INSERT INTO usage_platform_coverage(platform) VALUES ('claude'),('gemini') ON CONFLICT DO NOTHING;
UPDATE usage_platform_coverage AS coverage SET exact_from=GREATEST(exact_from,COALESCE(
    (SELECT created_at + interval '1 microsecond' FROM usage_records WHERE platform=coverage.platform ORDER BY created_at DESC LIMIT 1),exact_from))
WHERE source='uninitialized';
UPDATE usage_platform_coverage SET totals_exact=TRUE, r6_source_exact=TRUE,
    exact_from='1970-01-01'::timestamptz, detail_available_from='1970-01-01'::timestamptz,
    source='empty_authority', proof='all legacy rollup and detail authorities empty', updated_at=now()
WHERE NOT EXISTS(SELECT 1 FROM usage_rollup_totals)
  AND NOT EXISTS(SELECT 1 FROM usage_rollup_time_buckets)
  AND NOT EXISTS(SELECT 1 FROM usage_cache_read_totals)
  AND NOT EXISTS(SELECT 1 FROM usage_cache_read_rollup_time_buckets)
  AND NOT EXISTS(SELECT 1 FROM usage_duration_rollup_time_buckets)
  AND NOT EXISTS(SELECT 1 FROM usage_records);

CREATE OR REPLACE VIEW usage_records_p_claude AS SELECT * FROM usage_records WHERE platform='claude';
CREATE OR REPLACE VIEW usage_records_p_gemini AS SELECT * FROM usage_records WHERE platform='gemini';
