#[allow(unused_imports)]
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RequiredPostgresColumn {
    pub(super) table_name: &'static str,
    pub(super) column_name: &'static str,
}

pub(super) const REQUIRED_POSTGRES_SCHEMA_COLUMNS: &[RequiredPostgresColumn] = &[
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "platform_rollup_generation",
    },
    RequiredPostgresColumn {
        table_name: "usage_platform_coverage",
        column_name: "generation",
    },
    RequiredPostgresColumn {
        table_name: "usage_cleanup_jobs",
        column_name: "platform",
    },
    RequiredPostgresColumn {
        table_name: "model_capabilities",
        column_name: "platform",
    },
    RequiredPostgresColumn {
        table_name: "model_pricing",
        column_name: "platform",
    },
    RequiredPostgresColumn {
        table_name: "model_pricing",
        column_name: "tier_threshold_tokens",
    },
    RequiredPostgresColumn {
        table_name: "model_pricing",
        column_name: "input_cost_per_token_above_threshold",
    },
    RequiredPostgresColumn {
        table_name: "model_pricing",
        column_name: "output_cost_per_token_above_threshold",
    },
    RequiredPostgresColumn {
        table_name: "model_pricing",
        column_name: "cache_read_input_token_cost_above_threshold",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "platform",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "platform",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "model_filter_mode",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "raw_usage_source",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "tags",
    },
    // 1.0.8 新表：migrate_on_start=false 时缺表要在启动时报出来，而不是采样写入静默失败。
    RequiredPostgresColumn {
        table_name: "account_quality_samples",
        column_name: "sample_count",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "proxy_url",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "cost_multiplier",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "overrides",
    },
    RequiredPostgresColumn {
        table_name: "model_capabilities",
        column_name: "listed",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "account_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "total_compat_input_tokens",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "total_compat_input_tokens",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_raw_tokens",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "revision",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "pre_output_stream_retry_mode",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "route_mode",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "route_rules",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "header_profile",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "append_beta_query",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "header_overrides",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "wire_profile",
    },
    RequiredPostgresColumn {
        table_name: "accounts",
        column_name: "tls_profile",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "deleted_at",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "rollup_active",
    },
    RequiredPostgresColumn {
        table_name: "usage_cleanup_jobs",
        column_name: "batch_size",
    },
    RequiredPostgresColumn {
        table_name: "usage_cleanup_jobs",
        column_name: "include_summary",
    },
    RequiredPostgresColumn {
        table_name: "usage_cleanup_jobs",
        column_name: "max_rows",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "original_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "pricing_available",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "duration_ms",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "data",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "request_api_key_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "credential_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "target_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "target_name",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "route_prefix",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "upstream_model",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "first_token_latency_ms",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "response_latency_ms",
    },
    RequiredPostgresColumn {
        table_name: "usage_records",
        column_name: "structured_version",
    },
    RequiredPostgresColumn {
        table_name: "usage_attempts",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_billing",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_token_snapshots",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_latency_details",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_error_details",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "usage_artifacts",
        column_name: "request_id",
    },
    RequiredPostgresColumn {
        table_name: "upstream_targets",
        column_name: "adapter_id",
    },
    RequiredPostgresColumn {
        table_name: "target_credentials",
        column_name: "secret_value",
    },
    RequiredPostgresColumn {
        table_name: "target_headers",
        column_name: "normalized_name",
    },
    RequiredPostgresColumn {
        table_name: "target_model_mappings",
        column_name: "target_model",
    },
    RequiredPostgresColumn {
        table_name: "target_route_rules",
        column_name: "route_pattern",
    },
    RequiredPostgresColumn {
        table_name: "coordination_epochs",
        column_name: "coordination_epoch",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "total_original_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "upstream_metadata_requests",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_raw_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_shaped_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_uplifted_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_reported_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_billable_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "account_cost_floor_delta_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "duration_ms_sum",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "duration_ms_count",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_totals",
        column_name: "duration_ms_max",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "total_original_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "upstream_metadata_requests",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_raw_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_shaped_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_uplifted_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_reported_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_billable_cost_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "account_cost_floor_delta_usd",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "duration_ms_sum",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "duration_ms_count",
    },
    RequiredPostgresColumn {
        table_name: "usage_rollup_time_buckets",
        column_name: "duration_ms_max",
    },
    RequiredPostgresColumn {
        table_name: "usage_duration_rollup_time_buckets",
        column_name: "duration_ms",
    },
];

pub(super) fn required_postgres_schema_missing_columns(
    present: &HashSet<(String, String)>,
) -> Vec<String> {
    REQUIRED_POSTGRES_SCHEMA_COLUMNS
        .iter()
        .filter(|required| {
            !present.contains(&(
                required.table_name.to_string(),
                required.column_name.to_string(),
            ))
        })
        .map(|required| format!("{}.{}", required.table_name, required.column_name))
        .collect()
}

pub(super) struct UsageIndexDefinition {
    pub(super) table: &'static str,
    pub(super) name: &'static str,
    pub(super) sql: &'static str,
}

pub(super) const USAGE_INDEX_DEFINITIONS: &[UsageIndexDefinition] = &[
    UsageIndexDefinition {
        table: "usage_records",
        name: "usage_records_platform_created_at_idx",
        sql: "CREATE INDEX IF NOT EXISTS usage_records_platform_created_at_idx ON usage_records (platform, created_at)",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_created_at",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_created_at ON usage_records (created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_soft_cleanup_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_soft_cleanup_created ON usage_records (created_at ASC, id ASC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_rollup_active_created_at",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_rollup_active_created_at ON usage_records (created_at DESC) WHERE deleted_at IS NULL AND rollup_active",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_credential_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_credential_created ON usage_records (credential_id, created_at DESC, id DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_pending",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_pending ON usage_records (id) WHERE structured_version=0",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_model_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_model_created ON usage_records (model, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_upstream_model_created_v2",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_upstream_model_created_v2 ON usage_records (upstream_model, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_external_outbound_model_created_v2",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_external_outbound_model_created_v2 ON usage_records (external_outbound_model, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_target_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_target_created ON usage_records (target_id, created_at DESC, id DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_status_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_status_created ON usage_records (status, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_conversation",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_conversation ON usage_records (conversation_id) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_request_api_key_created_v2",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_request_api_key_created_v2 ON usage_records (request_api_key_id, created_at DESC, id DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_route_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_route_created ON usage_records (route_prefix, created_at DESC, id DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_attempts",
        name: "idx_usage_attempts_target",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_attempts_target ON usage_attempts (target_id, request_id)",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_deleted_at",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_deleted_at ON usage_records (deleted_at ASC, id ASC) WHERE deleted_at IS NOT NULL",
    },
    UsageIndexDefinition {
        table: "usage_rollup_totals",
        name: "idx_usage_rollup_totals_dimension_cost",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_rollup_totals_dimension_cost ON usage_rollup_totals (dimension, total_estimated_cost_usd DESC, requests DESC)",
    },
    UsageIndexDefinition {
        table: "usage_rollup_time_buckets",
        name: "idx_usage_rollup_time_dimension_bucket",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_rollup_time_dimension_bucket ON usage_rollup_time_buckets (dimension, bucket_start)",
    },
    UsageIndexDefinition {
        table: "usage_rollup_time_buckets",
        name: "idx_usage_rollup_time_dimension_key_bucket",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_rollup_time_dimension_key_bucket ON usage_rollup_time_buckets (dimension, dimension_key, bucket_start)",
    },
    UsageIndexDefinition {
        table: "usage_cache_read_rollup_time_buckets",
        name: "idx_usage_cache_read_rollup_time_bucket",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_cache_read_rollup_time_bucket ON usage_cache_read_rollup_time_buckets (bucket_start, cache_read_input_tokens)",
    },
    UsageIndexDefinition {
        table: "usage_duration_rollup_time_buckets",
        name: "idx_usage_duration_rollup_time_bucket",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_duration_rollup_time_bucket ON usage_duration_rollup_time_buckets (bucket_start, duration_ms)",
    },
    UsageIndexDefinition {
        table: "usage_duration_rollup_time_buckets",
        name: "idx_usage_duration_rollup_positive_max",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_duration_rollup_positive_max ON usage_duration_rollup_time_buckets (duration_ms DESC) WHERE requests > 0",
    },
    // Account change view on the audit page: filter by account and by event kind. Built like the
    // usage indexes so a large audit table never stalls startup.
    UsageIndexDefinition {
        table: "admin_audit_logs",
        name: "idx_admin_audit_logs_object_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_object_created ON admin_audit_logs (object_type, object_id, created_at DESC)",
    },
    UsageIndexDefinition {
        table: "admin_audit_logs",
        name: "idx_admin_audit_logs_account_event_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_account_event_created ON admin_audit_logs (account_event, created_at DESC) WHERE account_event IS NOT NULL",
    },
];

fn canonical_platform_check_expression(expression: &str) -> String {
    expression
        .replace("::text", "")
        .chars()
        .filter(|character| !character.is_whitespace() && !matches!(character, '(' | ')'))
        .collect()
}

const TWO_PLATFORM_CHECK_EXPRESSION: &str =
    "platform = ANY (ARRAY['claude'::text, 'gemini'::text])";
const PLATFORM_ACCOUNT_AUTH_CHECK_EXPRESSION: &str = "CASE platform
    WHEN 'claude'::text THEN auth_type = ANY (ARRAY['bearer'::text, 'x_api_key'::text])
        AND header_profile = ANY (ARRAY['generic'::text, 'anthropic_passthrough'::text, 'claude_code_mimic'::text])
    WHEN 'gemini'::text THEN auth_type = ANY (ARRAY['x_goog_api_key'::text, 'query_key'::text, 'bearer'::text])
        AND header_profile = 'generic'::text AND NOT append_beta_query
    ELSE false END";

impl PostgresStore {
    pub(super) async fn verify_required_schema_compatibility(
        &self,
        migrate_on_start: bool,
    ) -> anyhow::Result<()> {
        let mut table_names: Vec<String> = REQUIRED_POSTGRES_SCHEMA_COLUMNS
            .iter()
            .map(|required| required.table_name.to_string())
            .collect();
        table_names.sort();
        table_names.dedup();

        let mut column_names: Vec<String> = REQUIRED_POSTGRES_SCHEMA_COLUMNS
            .iter()
            .map(|required| required.column_name.to_string())
            .collect();
        column_names.sort();
        column_names.dedup();

        let rows = sqlx::query(
            r#"
            SELECT table_name, column_name
            FROM information_schema.columns
            WHERE table_schema = current_schema()
              AND table_name = ANY($1)
              AND column_name = ANY($2)
            "#,
        )
        .bind(&table_names)
        .bind(&column_names)
        .fetch_all(&self.pool)
        .await
        .map_err(|err| {
            anyhow::anyhow!("failed to verify PostgreSQL schema compatibility: {err}")
        })?;

        let present: HashSet<(String, String)> = rows
            .into_iter()
            .map(|row| {
                (
                    row.get::<String, _>("table_name"),
                    row.get::<String, _>("column_name"),
                )
            })
            .collect();

        let mut missing = required_postgres_schema_missing_columns(&present);
        let raw_source_constraint_current: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'accounts'::regclass AND conname = 'accounts_raw_usage_source_check' AND pg_get_constraintdef(oid) LIKE '%upstream_last_max_cost%')"
        ).fetch_one(&self.pool).await?;
        if !raw_source_constraint_current {
            missing.push("accounts.raw_usage_source_check".to_string());
        }
        missing.extend(self.platform_catalog_schema_issues().await?);
        missing.extend(self.usage_platform_schema_issues().await?);

        if !self
            .usage_cleanup_batch_size_constraint_is_current()
            .await?
        {
            missing.push("usage_cleanup_jobs.batch_size_check<=10000".to_string());
        }
        if missing.is_empty() {
            return Ok(());
        }

        let migration_state = if migrate_on_start {
            "startup migration was enabled but did not produce the required schema"
        } else {
            "startup migration is disabled"
        };
        anyhow::bail!(
            "PostgreSQL schema is not compatible with this claude-pool binary; missing required tables/columns: {}. {}. Set CLAUDE_POOL_POSTGRES_MIGRATE_ON_START=true or postgres.migrateOnStart=true, restart once to migrate the database, and do not run the service with an old or partial schema.",
            missing.join(", "),
            migration_state
        );
    }

    async fn platform_catalog_schema_issues(&self) -> anyhow::Result<Vec<String>> {
        let mut issues = Vec::new();
        let columns = sqlx::query(
            "SELECT table_name, column_name, data_type, is_nullable, column_default
             FROM information_schema.columns WHERE table_schema = current_schema()
             AND table_name = ANY($1::text[])",
        )
        .bind(vec![
            "accounts",
            "usage_records",
            "model_capabilities",
            "model_pricing",
        ])
        .fetch_all(&self.pool)
        .await?;
        let column_specs = [
            ("accounts", "platform", "text", false, Some("'claude'")),
            ("usage_records", "platform", "text", false, Some("'claude'")),
            (
                "model_capabilities",
                "platform",
                "text",
                false,
                Some("'claude'"),
            ),
            ("model_pricing", "platform", "text", false, Some("'claude'")),
            ("accounts", "auth_type", "text", false, Some("'bearer'")),
            (
                "accounts",
                "header_profile",
                "text",
                false,
                Some("'generic'"),
            ),
            (
                "accounts",
                "append_beta_query",
                "boolean",
                false,
                Some("false"),
            ),
            (
                "model_pricing",
                "tier_threshold_tokens",
                "integer",
                true,
                None,
            ),
            (
                "model_pricing",
                "input_cost_per_token_above_threshold",
                "double precision",
                true,
                None,
            ),
            (
                "model_pricing",
                "output_cost_per_token_above_threshold",
                "double precision",
                true,
                None,
            ),
            (
                "model_pricing",
                "cache_read_input_token_cost_above_threshold",
                "double precision",
                true,
                None,
            ),
        ];
        for (table, column, data_type, nullable, default) in column_specs {
            let row = columns.iter().find(|row| {
                row.get::<String, _>("table_name") == table
                    && row.get::<String, _>("column_name") == column
            });
            let matches = row.is_some_and(|row| {
                row.get::<String, _>("data_type") == data_type
                    && (row.get::<String, _>("is_nullable") == "YES") == nullable
                    && row
                        .get::<Option<String>, _>("column_default")
                        .map(|value| canonical_platform_check_expression(&value))
                        == default.map(canonical_platform_check_expression)
            });
            if !matches {
                issues.push(format!("{table}.{column}.type/default/nullability"));
            }
        }
        let constraints = sqlx::query(
            "SELECT t.relname AS table_name, c.conname, c.convalidated,
                    pg_get_expr(c.conbin, c.conrelid) AS expression
             FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid
             JOIN pg_namespace n ON n.oid = t.relnamespace
             WHERE n.nspname = current_schema() AND c.contype = 'c'
             AND t.relname = ANY($1::text[])",
        )
        .bind(vec![
            "accounts",
            "usage_records",
            "model_capabilities",
            "model_pricing",
        ])
        .fetch_all(&self.pool)
        .await?;
        let check_specs = [
            (
                "accounts",
                "accounts_platform_check",
                TWO_PLATFORM_CHECK_EXPRESSION,
                true,
            ),
            (
                "accounts",
                "accounts_platform_auth_check",
                PLATFORM_ACCOUNT_AUTH_CHECK_EXPRESSION,
                true,
            ),
            (
                "usage_records",
                "usage_records_platform_check",
                TWO_PLATFORM_CHECK_EXPRESSION,
                false,
            ),
            (
                "model_capabilities",
                "model_capabilities_platform_check",
                TWO_PLATFORM_CHECK_EXPRESSION,
                true,
            ),
            (
                "model_pricing",
                "model_pricing_platform_check",
                TWO_PLATFORM_CHECK_EXPRESSION,
                true,
            ),
        ];
        for (table, name, expression, validated) in check_specs {
            let matches = constraints.iter().any(|row| {
                row.get::<String, _>("table_name") == table
                    && row.get::<String, _>("conname") == name
                    && (!validated || row.get::<bool, _>("convalidated"))
                    && canonical_platform_check_expression(&row.get::<String, _>("expression"))
                        == canonical_platform_check_expression(expression)
            });
            if !matches {
                issues.push(format!("{table}.{name}.definition/validation"));
            }
        }
        for table in ["model_capabilities", "model_pricing"] {
            let keys: Option<Vec<String>> = sqlx::query_scalar(
                "SELECT array_agg(a.attname::text ORDER BY k.ordinality)
                 FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid
                 JOIN pg_namespace n ON n.oid = t.relnamespace
                 CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS k(attnum, ordinality)
                 JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum
                 WHERE n.nspname = current_schema() AND t.relname = $1 AND c.contype = 'p'",
            )
            .bind(table)
            .fetch_one(&self.pool)
            .await?;
            if keys.as_deref() != Some(["platform".to_string(), "model".to_string()].as_slice()) {
                issues.push(format!("{table}.primary_key=(platform,model)"));
            }
        }
        Ok(issues)
    }

    pub(super) async fn usage_cleanup_batch_size_constraint_is_current(
        &self,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            r#"
            SELECT COALESCE(bool_or(pg_get_constraintdef(c.oid) LIKE '%<= 10000%'), false)
            FROM pg_constraint c
            JOIN pg_class t ON t.oid = c.conrelid
            JOIN pg_namespace n ON n.oid = t.relnamespace
            WHERE n.nspname = current_schema()
              AND t.relname = 'usage_cleanup_jobs'
              AND c.conname = 'usage_cleanup_jobs_batch_size_check'
            "#,
        )
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn migrate_with_options(&self, compress_usage_rollups: bool) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        let migration_lock_id = postgres_migration_lock_id(&mut conn).await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await?;

        let migration_result = async {
            let mut tx = conn.begin().await?;
            let startup_result = async {
                sqlx::query(
                    r#"
                    CREATE TABLE IF NOT EXISTS schema_migrations (
                        version TEXT PRIMARY KEY,
                        checksum TEXT NOT NULL,
                        applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
                    )
                    "#,
                )
                .execute(&mut *tx)
                .await?;

                // Keep the default startup path bounded: schema expansion, small authority-table
                // repair, and explicitly versioned non-usage migrations only. Historical
                // usage_records backfills and rollup rebuilds must stay behind explicit
                // maintenance commands, otherwise a normal docker compose upgrade can block on
                // multi-GB production usage history before the service becomes available.
                execute_sql_statements_in_tx(&mut tx, SCHEMA_SQL).await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "platform-columns-v1",
                    PLATFORM_COLUMNS_V1_SQL,
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    PLATFORM_GEMINI_CATALOG_V1_VERSION,
                    PLATFORM_GEMINI_CATALOG_V1_SQL,
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "accounts-normalized-v1",
                    include_str!("sql/migrations/accounts_normalized_v1.sql"),
                )
                .await?;
                // 先把旧账号 JSON 配置和凭据迁入关系表，再验证旧列已清空。
                super::account_storage::sync_accounts_in_tx(&mut tx).await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "routes-relational-v1",
                    include_str!("sql/migrations/routes_relational_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "configuration-fields-v1",
                    include_str!("sql/migrations/configuration_fields_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "route-scenarios-fields-v1",
                    include_str!("sql/migrations/route_scenarios_fields_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "route-scenarios-typed-fields-v2",
                    include_str!("sql/migrations/route_scenarios_typed_fields_v2.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "admin-audit-structured-v1",
                    include_str!("sql/migrations/admin_audit_structured_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "global-settings-v1",
                    include_str!("sql/migrations/global_settings_v1.sql"),
                )
                .await?;
                super::configuration_fields::upgrade_fields(&mut tx).await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "scenario-targets-v1",
                    include_str!("sql/migrations/scenario_targets_v1.sql"),
                )
                .await?;
                // The offline platform migration may have created new legacy snapshots.
                super::scenario_storage::backfill_relational_route_sets_in_tx(&mut tx).await?;
                if let Some(mut legacy) = sqlx::query_scalar::<_, Option<serde_json::Value>>(
                    "SELECT config FROM runtime_config WHERE id='default'",
                )
                .fetch_optional(&mut *tx)
                .await?
                .flatten()
                {
                    if !legacy.is_null() {
                        crate::config::routes::migrate_path_overrides_to_routes(&mut legacy);
                        let config: Config = serde_json::from_value(legacy)?;
                        config
                            .routes
                            .validate_with_config(&config)
                            .map_err(anyhow::Error::msg)?;
                        super::configuration_fields::save_config_in_tx(&mut tx, &config).await?;
                    }
                }
                run_versioned_migration_in_tx(
                    &mut tx,
                    "coordination-epochs-v1",
                    include_str!("sql/migrations/coordination_epochs.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-platform-cleanup-v1",
                    include_str!("sql/migrations/usage_platform_cleanup_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-platform-rollups-v1",
                    include_str!("sql/migrations/usage_platform_rollups_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-structured-storage-v1",
                    include_str!("sql/migrations/usage_structured_storage_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-structured-metadata-v2",
                    include_str!("sql/migrations/usage_structured_metadata_v2.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-structured-payload-retirement-v1",
                    include_str!("sql/migrations/usage_structured_payload_retirement_v1.sql"),
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-detail-digest-v1",
                    include_str!("sql/migrations/usage_detail_digest_v1.sql"),
                )
                .await?;
                ensure_usage_indexes_if_startup_safe(&mut tx).await?;
                backfill_usage_overview_totals_if_startup_safe(&mut tx).await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-cleanup-batch-size-limit-v1",
                    USAGE_CLEANUP_BATCH_SIZE_LIMIT_SQL,
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-cleanup-batch-size-limit-v2",
                    USAGE_CLEANUP_BATCH_SIZE_LIMIT_V2_SQL,
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "usage-cleanup-semantics-v2",
                    USAGE_CLEANUP_SEMANTICS_SQL,
                )
                .await?;
                run_versioned_migration_in_tx(
                    &mut tx,
                    "account-default-model-mapping-passthrough-v1",
                    ACCOUNT_DEFAULT_MODEL_MAPPING_PASSTHROUGH_SQL,
                )
                .await?;

                sqlx::query(
                    r#"
                    INSERT INTO schema_migrations (version, checksum, applied_at)
                    VALUES ('inline-schema', $1, now())
                    ON CONFLICT (version) DO UPDATE
                    SET checksum = EXCLUDED.checksum,
                        applied_at = now()
                    WHERE schema_migrations.checksum IS DISTINCT FROM EXCLUDED.checksum
                    "#,
                )
                .bind(sha256_hex(SCHEMA_SQL))
                .execute(&mut *tx)
                .await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;

            match startup_result {
                Ok(()) => tx.commit().await?,
                Err(error) => {
                    if let Err(rollback_error) = tx.rollback().await {
                        anyhow::bail!(
                            "startup migration failed: {error:#}; rollback failed: {rollback_error}"
                        );
                    }
                    return Err(error);
                }
            }

            // Compression is an explicit, potentially large maintenance operation. Keep it out
            // of the bounded default startup transaction while retaining the session lock.
            if compress_usage_rollups && !usage_rollup_hour_compression_applied(&mut conn).await? {
                run_usage_exclusive_versioned_migration(
                    &mut conn,
                    "usage-rollup-hour-bucket-compression-v3",
                    USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL,
                )
                .await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;

        let unlock_result = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await;
        migration_result?;
        unlock_result?;
        Ok(())
    }

    pub async fn compress_usage_rollups_to_hour_buckets(&self) -> anyhow::Result<()> {
        self.migrate_with_options(true).await
    }

    pub async fn create_usage_indexes_concurrently(&self) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        let migration_lock_id = postgres_migration_lock_id(&mut conn).await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await?;

        let result = async {
            for definition in USAGE_INDEX_DEFINITIONS {
                let sql = definition.sql.replacen(
                    "CREATE INDEX IF NOT EXISTS",
                    "CREATE INDEX CONCURRENTLY IF NOT EXISTS",
                    1,
                );
                sqlx::query(&sql).execute(&mut *conn).await?;
            }
            for name in [
                "idx_usage_records_upstream_model_created",
                "idx_usage_records_external_outbound_model_created",
                "idx_usage_records_account_json_created",
                "idx_usage_records_request_api_key_created",
            ] {
                sqlx::query(&format!("DROP INDEX CONCURRENTLY IF EXISTS {name}"))
                    .execute(&mut *conn)
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;

        let unlock_result = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await;
        result?;
        unlock_result?;
        Ok(())
    }

    pub async fn backfill_usage_legacy_cost_fields(&self) -> anyhow::Result<()> {
        let mut conn = self.pool.acquire().await?;
        let migration_lock_id = postgres_migration_lock_id(&mut conn).await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await?;

        let result = async {
            sqlx::query(
                r#"
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version TEXT PRIMARY KEY,
                    checksum TEXT NOT NULL,
                    applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
                )
                "#,
            )
            .execute(&mut *conn)
            .await?;
            execute_sql_statements(&mut conn, SCHEMA_SQL).await?;
            run_usage_exclusive_versioned_migration(
                &mut conn,
                "usage-legacy-cost-field-backfill-v1",
                USAGE_LEGACY_COST_FIELD_BACKFILL_SQL,
            )
            .await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;

        let unlock_result = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(migration_lock_id)
            .execute(&mut *conn)
            .await;
        result?;
        unlock_result?;
        Ok(())
    }
}

pub(super) async fn execute_sql_statements(
    conn: &mut sqlx::pool::PoolConnection<Postgres>,
    sql: &str,
) -> anyhow::Result<()> {
    for statement in split_sql_statements(sql) {
        sqlx::query(&statement).execute(&mut **conn).await?;
    }
    Ok(())
}

pub(super) async fn usage_index_exists(
    tx: &mut Transaction<'_, Postgres>,
    definition: &UsageIndexDefinition,
) -> anyhow::Result<bool> {
    let exists: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM pg_indexes
            WHERE schemaname = current_schema()
              AND tablename = $1
              AND indexname = $2
        )
        "#,
    )
    .bind(definition.table)
    .bind(definition.name)
    .fetch_one(&mut **tx)
    .await?;
    Ok(exists)
}

pub(super) async fn relation_size_bytes(
    tx: &mut Transaction<'_, Postgres>,
    table: &str,
) -> anyhow::Result<i64> {
    let size: i64 = sqlx::query_scalar("SELECT pg_total_relation_size($1::regclass)::bigint")
        .bind(table)
        .fetch_one(&mut **tx)
        .await?;
    Ok(size)
}

pub(super) async fn ensure_usage_indexes_if_startup_safe(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    let mut skipped = Vec::new();
    let mut sizes = HashMap::new();

    for definition in USAGE_INDEX_DEFINITIONS {
        if usage_index_exists(tx, definition).await? {
            continue;
        }

        let table_size = if let Some(size) = sizes.get(definition.table) {
            *size
        } else {
            let size = relation_size_bytes(tx, definition.table).await?;
            sizes.insert(definition.table, size);
            size
        };

        if table_size > USAGE_INDEX_STARTUP_MAX_BYTES {
            skipped.push(format!(
                "{} on {} ({} bytes)",
                definition.name, definition.table, table_size
            ));
            continue;
        }

        sqlx::query(definition.sql).execute(&mut **tx).await?;
    }

    if !skipped.is_empty() {
        tracing::warn!(
            skipped_indexes = ?skipped,
            max_startup_bytes = USAGE_INDEX_STARTUP_MAX_BYTES,
            "跳过 usage 大表索引启动创建；如需补齐索引，请低峰期显式执行 maintenance usage-indexes"
        );
    }

    Ok(())
}

/// Scans active rollup-bearing detail rows and rewrites the two overview total columns.
pub(super) async fn backfill_usage_overview_totals_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<u64> {
    super::usage_storage::require_structured_rollup_records(tx, None).await?;
    for table in ["usage_rollup_time_buckets", "usage_rollup_totals"] {
        sqlx::query(&format!(
            "UPDATE {table} SET account_cost_usd = 0, account_raw_tokens = 0 WHERE account_cost_usd <> 0 OR account_raw_tokens <> 0"
        ))
        .execute(&mut **tx)
        .await?;
    }
    let mut backfill = UsageOverviewTotalsBackfill::default();
    let mut scanned = 0_u64;
    let mut last_id: Option<String> = None;
    loop {
        let rows = super::usage_storage::load_rollup_records(tx, None, last_id.as_deref()).await?;
        if rows.is_empty() {
            break;
        }
        for (id, record, include_platform, _) in rows {
            last_id = Some(id);
            backfill.add_record(&record, include_platform);
            scanned += 1;
        }
    }
    backfill.apply(tx).await?;
    if scanned > 0 {
        invalidate_platform_rollup_coverage_in_tx(tx, "overview_totals_maintenance").await?;
    }
    Ok(scanned)
}

/// Marks the overview totals backfill as applied so startup does not repeat it.
pub(super) async fn mark_usage_overview_totals_backfilled(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    sqlx::query(
        r#"
        INSERT INTO schema_migrations (version, checksum, applied_at)
        VALUES ($1, $2, now())
        ON CONFLICT (version) DO NOTHING
        "#,
    )
    .bind(USAGE_OVERVIEW_TOTALS_BACKFILL_VERSION)
    .bind(sha256_hex(USAGE_OVERVIEW_TOTALS_BACKFILL_VERSION))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Startup path for the overview totals backfill: bounded like the index creation. Small
/// detail tables are backfilled in place; large ones are skipped with a pointer to the
/// maintenance command so a routine upgrade never blocks on multi-GB usage history.
/// 汇总表里的记录数是否多于现存明细：明细保留任务删明细时保留汇总，所以汇总可能
/// 覆盖了明细里已经没有的历史。这时"清零后从明细重算"会把那部分历史永久抹掉。
/// 返回 `(汇总条数, 现存明细条数)`，前者大于后者即不能从明细重建。
pub(super) async fn usage_rollups_exceed_live_records(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<Option<(i64, i64)>> {
    let row = sqlx::query(
        r#"
        SELECT
            COALESCE((
                SELECT requests FROM usage_rollup_totals
                WHERE dimension = 'global' AND dimension_key = 'all'
            ), 0)::bigint AS summarized,
            (
                SELECT COUNT(*) FROM usage_records
                WHERE deleted_at IS NULL AND rollup_active
            )::bigint AS live
        "#,
    )
    .fetch_one(&mut **tx)
    .await?;
    let summarized: i64 = row.try_get("summarized")?;
    let live: i64 = row.try_get("live")?;
    Ok((summarized > live).then_some((summarized, live)))
}

pub(super) fn rebuild_refused_after_retention(
    command: &str,
    summarized: i64,
    live: i64,
) -> anyhow::Error {
    anyhow::anyhow!(
        "{command} 已拒绝执行：汇总表覆盖 {summarized} 条请求，现存明细只有 {live} 条\
         （明细保留任务删掉了更早的明细但保留了汇总）。从明细重建会永久丢失这部分历史统计。"
    )
}

pub(super) async fn backfill_usage_overview_totals_if_startup_safe(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    let applied: Option<String> =
        sqlx::query_scalar("SELECT version FROM schema_migrations WHERE version = $1")
            .bind(USAGE_OVERVIEW_TOTALS_BACKFILL_VERSION)
            .fetch_optional(&mut **tx)
            .await?;
    if applied.is_some() {
        return Ok(());
    }
    let size = relation_size_bytes(tx, "usage_records").await?;
    if size > USAGE_OVERVIEW_TOTALS_STARTUP_MAX_BYTES {
        tracing::warn!(
            usage_records_bytes = size,
            max_startup_bytes = USAGE_OVERVIEW_TOTALS_STARTUP_MAX_BYTES,
            "usage_records 过大，启动时跳过总览合计列回填；总览的账号成本/原始 token 在回填前只统计新记录，请低峰期执行 maintenance usage-overview-totals-backfill"
        );
        return Ok(());
    }
    let structured_pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM usage_records WHERE rollup_active AND structured_version=0)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if structured_pending {
        tracing::warn!(
            "旧用量明细尚未结构化回填，跳过总览合计回填；先执行 maintenance usage-structured-backfill，再执行 maintenance usage-overview-totals-backfill"
        );
        return Ok(());
    }
    if let Some((summarized, live)) = usage_rollups_exceed_live_records(tx).await? {
        tracing::warn!(
            summarized,
            live,
            "汇总表覆盖的历史多于现存明细，启动时跳过总览合计列回填，避免抹掉已删明细对应的统计"
        );
        return Ok(());
    }
    let scanned = backfill_usage_overview_totals_in_tx(tx).await?;
    mark_usage_overview_totals_backfilled(tx).await?;
    tracing::info!(scanned, "已从明细回填总览合计列（账号成本、原始 token）");
    Ok(())
}

/// 任何一个版本的小时桶压缩执行过，数据就已经是小时粒度，不再重复压缩。
pub(super) async fn usage_rollup_hour_compression_applied(
    conn: &mut sqlx::pool::PoolConnection<Postgres>,
) -> anyhow::Result<bool> {
    let applied: Option<String> = sqlx::query_scalar(
        "SELECT version FROM schema_migrations WHERE version = ANY($1::text[]) LIMIT 1",
    )
    .bind(vec![
        "usage-rollup-hour-bucket-compression-v1".to_string(),
        "usage-rollup-hour-bucket-compression-v2".to_string(),
        "usage-rollup-hour-bucket-compression-v3".to_string(),
    ])
    .fetch_optional(&mut **conn)
    .await?;
    Ok(applied.is_some())
}

pub(super) async fn run_usage_exclusive_versioned_migration(
    conn: &mut sqlx::pool::PoolConnection<Postgres>,
    version: &str,
    sql: &str,
) -> anyhow::Result<()> {
    let mut tx = conn.begin().await?;
    acquire_usage_cleanup_commit_guard(&mut tx).await?;
    let already_applied: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=$1)")
            .bind(version)
            .fetch_one(&mut *tx)
            .await?;
    run_versioned_migration_in_tx(&mut tx, version, sql).await?;
    if !already_applied {
        invalidate_platform_rollup_coverage_in_tx(&mut tx, version).await?;
    }
    tx.commit().await?;
    Ok(())
}

// Only these frozen files shipped before Git enforced LF for checksummed SQL.
fn legacy_crlf_checksum_matches(version: &str, sql: &str, applied: &str) -> bool {
    matches!(
        version,
        PLATFORM_GEMINI_CATALOG_V1_VERSION
            | "usage-platform-cleanup-v1"
            | "usage-platform-rollups-v1"
    ) && !sql.contains('\r')
        && sha256_hex(&sql.replace('\n', "\r\n")) == applied
}

pub(super) async fn run_versioned_migration_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    version: &str,
    sql: &str,
) -> anyhow::Result<()> {
    let checksum = sha256_hex(sql);
    let applied_checksum: Option<String> =
        sqlx::query_scalar("SELECT checksum FROM schema_migrations WHERE version = $1")
            .bind(version)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(applied_checksum) = applied_checksum {
        if applied_checksum != checksum
            && !legacy_crlf_checksum_matches(version, sql, &applied_checksum)
        {
            anyhow::bail!("schema migration {version} checksum mismatch");
        }
        return Ok(());
    }

    execute_sql_statements_in_tx(tx, sql).await?;
    sqlx::query(
        r#"
        INSERT INTO schema_migrations (version, checksum, applied_at)
        VALUES ($1, $2, now())
        "#,
    )
    .bind(version)
    .bind(checksum)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn execute_sql_statements_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
) -> anyhow::Result<()> {
    for statement in split_sql_statements(sql) {
        sqlx::query(&statement).execute(&mut **tx).await?;
    }
    Ok(())
}

fn split_sql_statements(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut statements = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut single_quote = false;
    let mut double_quote = false;
    let mut line_comment = false;
    let mut block_comment_depth = 0usize;
    let mut dollar_tag: Option<Vec<u8>> = None;

    while index < bytes.len() {
        if line_comment {
            if bytes[index] == b'\n' {
                line_comment = false;
            }
            index += 1;
            continue;
        }
        if block_comment_depth > 0 {
            if bytes[index..].starts_with(b"/*") {
                block_comment_depth += 1;
                index += 2;
            } else if bytes[index..].starts_with(b"*/") {
                block_comment_depth -= 1;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(tag) = dollar_tag.as_ref() {
            if bytes[index..].starts_with(tag) {
                index += tag.len();
                dollar_tag = None;
            } else {
                index += 1;
            }
            continue;
        }
        if single_quote {
            if bytes[index] == b'\'' {
                if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                    index += 2;
                } else {
                    single_quote = false;
                    index += 1;
                }
            } else {
                index += 1;
            }
            continue;
        }
        if double_quote {
            if bytes[index] == b'"' {
                if index + 1 < bytes.len() && bytes[index + 1] == b'"' {
                    index += 2;
                } else {
                    double_quote = false;
                    index += 1;
                }
            } else {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"--") {
            line_comment = true;
            index += 2;
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            block_comment_depth = 1;
            index += 2;
            continue;
        }
        match bytes[index] {
            b'\'' => {
                single_quote = true;
                index += 1;
            }
            b'"' => {
                double_quote = true;
                index += 1;
            }
            b'$' => {
                if let Some(end) = bytes[index + 1..].iter().position(|byte| *byte == b'$') {
                    let end = index + 1 + end;
                    let tag = &bytes[index..=end];
                    let valid = tag.len() == 2
                        || tag[1..tag.len() - 1]
                            .iter()
                            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
                    if valid {
                        dollar_tag = Some(tag.to_vec());
                        index = end + 1;
                        continue;
                    }
                }
                index += 1;
            }
            b';' => {
                let statement = sql[start..index].trim();
                if !statement.is_empty() {
                    statements.push(statement.to_owned());
                }
                start = index + 1;
                index += 1;
            }
            _ => index += 1,
        }
    }
    let statement = sql[start..].trim();
    if !statement.is_empty() {
        statements.push(statement.to_owned());
    }
    statements
}

pub(super) const SCHEMA_SQL: &str = include_str!("sql/schema.sql");

pub(super) const PLATFORM_GEMINI_CATALOG_V1_VERSION: &str = "platform-gemini-catalog-v1";
pub(super) const PLATFORM_GEMINI_CATALOG_V1_SQL: &str =
    include_str!("sql/migrations/platform_gemini_catalog_v1.sql");

// Explicit maintenance-only backfill. Do not call this from the default startup
// migration path; it can scan/update historical usage tables on large installs.
pub(super) const USAGE_LEGACY_COST_FIELD_BACKFILL_SQL: &str = r#"
UPDATE usage_records
SET original_cost_usd = COALESCE(
    NULLIF(data #>> '{accountBilling,rawCostUsd}', '')::double precision,
    NULLIF(data #>> '{originalCostUsd}', '')::double precision,
    estimated_cost_usd,
    0
)
WHERE original_cost_usd = 0
  AND (
      estimated_cost_usd <> 0
      OR NULLIF(data #>> '{accountBilling,rawCostUsd}', '') IS NOT NULL
      OR NULLIF(data #>> '{originalCostUsd}', '') IS NOT NULL
  );

UPDATE usage_rollup_totals
SET total_original_cost_usd = CASE
    WHEN dimension = 'account' AND account_raw_cost_usd <> 0
    THEN account_raw_cost_usd
    ELSE total_estimated_cost_usd
END
WHERE total_original_cost_usd = 0
  AND (total_estimated_cost_usd <> 0 OR account_raw_cost_usd <> 0);

UPDATE usage_rollup_time_buckets
SET total_original_cost_usd = CASE
    WHEN dimension = 'account' AND account_raw_cost_usd <> 0
    THEN account_raw_cost_usd
    ELSE total_estimated_cost_usd
END
WHERE total_original_cost_usd = 0
  AND (total_estimated_cost_usd <> 0 OR account_raw_cost_usd <> 0);

UPDATE usage_rollup_totals
SET account_shaped_cost_usd = account_reported_cost_usd,
    account_uplifted_cost_usd = account_reported_cost_usd,
    account_profit_usd = account_reported_cost_usd - account_raw_cost_usd
WHERE account_requests > 0
  AND account_reported_cost_usd <> 0
  AND account_shaped_cost_usd = 0
  AND account_uplifted_cost_usd = 0
  AND account_profit_usd = 0;

UPDATE usage_rollup_time_buckets
SET account_shaped_cost_usd = account_reported_cost_usd,
    account_uplifted_cost_usd = account_reported_cost_usd,
    account_profit_usd = account_reported_cost_usd - account_raw_cost_usd
WHERE account_requests > 0
  AND account_reported_cost_usd <> 0
  AND account_shaped_cost_usd = 0
  AND account_uplifted_cost_usd = 0
  AND account_profit_usd = 0;
"#;

pub(super) const PLATFORM_COLUMNS_V1_SQL: &str = r#"
ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'claude';
ALTER TABLE accounts
    DROP CONSTRAINT IF EXISTS accounts_platform_check;
ALTER TABLE accounts
    ADD CONSTRAINT accounts_platform_check CHECK (platform IN ('claude'));
ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'claude';
"#;

pub(super) const ACCOUNT_DEFAULT_MODEL_MAPPING_PASSTHROUGH_SQL: &str = r#"
ALTER TABLE accounts
    ALTER COLUMN model_mapping_mode SET DEFAULT 'passthrough_mapping';

UPDATE accounts
SET model_mapping_mode = 'passthrough_mapping',
    revision = revision + 1,
    updated_at = now()
WHERE deleted_at IS NULL
  AND model_mapping_mode = 'processed_mapping'
  AND normalize_model_version_dots = false
  AND model_mapping_require_match = false
  AND model_mapping_rules = '[]'::jsonb;
"#;

pub(super) const USAGE_CLEANUP_BATCH_SIZE_LIMIT_SQL: &str = r#"
ALTER TABLE usage_cleanup_jobs
    DROP CONSTRAINT IF EXISTS usage_cleanup_jobs_batch_size_check;

ALTER TABLE usage_cleanup_jobs
    ADD CONSTRAINT usage_cleanup_jobs_batch_size_check
    CHECK (batch_size > 0 AND batch_size <= 5000);
"#;

pub(super) const USAGE_CLEANUP_BATCH_SIZE_LIMIT_V2_SQL: &str = r#"
ALTER TABLE usage_cleanup_jobs
    DROP CONSTRAINT IF EXISTS usage_cleanup_jobs_batch_size_check;

ALTER TABLE usage_cleanup_jobs
    ADD CONSTRAINT usage_cleanup_jobs_batch_size_check
    CHECK (batch_size > 0 AND batch_size <= 10000);
"#;

pub(super) const USAGE_CLEANUP_SEMANTICS_SQL: &str = r#"
ALTER TABLE usage_cleanup_jobs
    ADD COLUMN IF NOT EXISTS include_summary BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS max_rows BIGINT;

ALTER TABLE usage_cleanup_jobs
    DROP CONSTRAINT IF EXISTS usage_cleanup_jobs_max_rows_check;

ALTER TABLE usage_cleanup_jobs
    ADD CONSTRAINT usage_cleanup_jobs_max_rows_check
    CHECK (max_rows IS NULL OR max_rows >= 0);
"#;

/// Frozen: databases that already ran v1 hold this checksum. Kept only so the
/// v2 test can prove the two differ solely by `total_compat_input_tokens`.
#[cfg(test)]
pub(super) const USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_SQL: &str = r#"
CREATE TEMP TABLE usage_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    dimension,
    dimension_key,
    NULLIF(MAX(NULLIF(dimension_label, '')), '') AS dimension_label,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(SUM(success_requests), 0)::bigint AS success_requests,
    COALESCE(SUM(error_requests), 0)::bigint AS error_requests,
    COALESCE(SUM(stream_requests), 0)::bigint AS stream_requests,
    COALESCE(SUM(non_stream_requests), 0)::bigint AS non_stream_requests,
    COALESCE(SUM(priced_requests), 0)::bigint AS priced_requests,
    COALESCE(SUM(unpriced_requests), 0)::bigint AS unpriced_requests,
    COALESCE(SUM(local_prompt_cache_requests), 0)::bigint AS local_prompt_cache_requests,
    COALESCE(SUM(simulated_requests), 0)::bigint AS simulated_requests,
    COALESCE(SUM(upstream_metadata_requests), 0)::bigint AS upstream_metadata_requests,


    COALESCE(SUM(total_input_tokens), 0)::bigint AS total_input_tokens,
    COALESCE(SUM(billable_input_tokens), 0)::bigint AS billable_input_tokens,
    COALESCE(SUM(total_output_tokens), 0)::bigint AS total_output_tokens,
    COALESCE(SUM(total_cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
    COALESCE(SUM(total_cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
    COALESCE(SUM(local_prompt_cache_input_tokens), 0)::bigint AS local_prompt_cache_input_tokens,
    COALESCE(SUM(local_prompt_cache_read_input_tokens), 0)::bigint AS local_prompt_cache_read_input_tokens,
    COALESCE(SUM(local_prompt_cache_creation_input_tokens), 0)::bigint AS local_prompt_cache_creation_input_tokens,
    COALESCE(SUM(total_estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
    COALESCE(SUM(total_original_cost_usd), 0)::double precision AS total_original_cost_usd,

    COALESCE(SUM(account_requests), 0)::bigint AS account_requests,
    COALESCE(SUM(account_priced_requests), 0)::bigint AS account_priced_requests,
    COALESCE(SUM(account_unpriced_requests), 0)::bigint AS account_unpriced_requests,
    COALESCE(SUM(account_cost_floor_applied_requests), 0)::bigint AS account_cost_floor_applied_requests,
    COALESCE(SUM(account_raw_cost_usd), 0)::double precision AS account_raw_cost_usd,
    COALESCE(SUM(account_shaped_cost_usd), 0)::double precision AS account_shaped_cost_usd,
    COALESCE(SUM(account_uplifted_cost_usd), 0)::double precision AS account_uplifted_cost_usd,
    COALESCE(SUM(account_profit_usd), 0)::double precision AS account_profit_usd,
    COALESCE(SUM(account_reported_cost_usd), 0)::double precision AS account_reported_cost_usd,
    COALESCE(SUM(account_billable_cost_usd), 0)::double precision AS account_billable_cost_usd,
    COALESCE(SUM(account_cost_floor_delta_usd), 0)::double precision AS account_cost_floor_delta_usd,
    COALESCE(SUM(duration_ms_sum), 0)::bigint AS duration_ms_sum,
    COALESCE(SUM(duration_ms_count), 0)::bigint AS duration_ms_count,
    COALESCE(MAX(duration_ms_max), 0)::bigint AS duration_ms_max,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), dimension, dimension_key;

TRUNCATE TABLE usage_rollup_time_buckets;

INSERT INTO usage_rollup_time_buckets (
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd,
    account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
)
SELECT
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd, account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
FROM usage_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_cache_read_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    cache_read_input_tokens,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_cache_read_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), cache_read_input_tokens;

TRUNCATE TABLE usage_cache_read_rollup_time_buckets;

INSERT INTO usage_cache_read_rollup_time_buckets (
    bucket_start, cache_read_input_tokens, requests, updated_at
)
SELECT bucket_start, cache_read_input_tokens, requests, updated_at
FROM usage_cache_read_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_duration_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    duration_ms,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_duration_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), duration_ms;

TRUNCATE TABLE usage_duration_rollup_time_buckets;

INSERT INTO usage_duration_rollup_time_buckets (
    bucket_start, duration_ms, requests, updated_at
)
SELECT bucket_start, duration_ms, requests, updated_at
FROM usage_duration_rollup_time_buckets_hourly;
"#;

/// v1 (above) predates `total_compat_input_tokens`; its checksum is frozen in
/// databases that already ran it, so the column-aware copy lives in v2. A
/// database runs at most one of them: v2 is skipped once v1 has compressed.
#[cfg(test)]
pub(super) const USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V2_SQL: &str = r#"
CREATE TEMP TABLE usage_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    dimension,
    dimension_key,
    NULLIF(MAX(NULLIF(dimension_label, '')), '') AS dimension_label,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(SUM(success_requests), 0)::bigint AS success_requests,
    COALESCE(SUM(error_requests), 0)::bigint AS error_requests,
    COALESCE(SUM(stream_requests), 0)::bigint AS stream_requests,
    COALESCE(SUM(non_stream_requests), 0)::bigint AS non_stream_requests,
    COALESCE(SUM(priced_requests), 0)::bigint AS priced_requests,
    COALESCE(SUM(unpriced_requests), 0)::bigint AS unpriced_requests,
    COALESCE(SUM(local_prompt_cache_requests), 0)::bigint AS local_prompt_cache_requests,
    COALESCE(SUM(simulated_requests), 0)::bigint AS simulated_requests,
    COALESCE(SUM(upstream_metadata_requests), 0)::bigint AS upstream_metadata_requests,


    COALESCE(SUM(total_input_tokens), 0)::bigint AS total_input_tokens,
    COALESCE(SUM(billable_input_tokens), 0)::bigint AS billable_input_tokens,
    COALESCE(SUM(total_compat_input_tokens), 0)::bigint AS total_compat_input_tokens,
    COALESCE(SUM(total_output_tokens), 0)::bigint AS total_output_tokens,
    COALESCE(SUM(total_cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
    COALESCE(SUM(total_cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
    COALESCE(SUM(local_prompt_cache_input_tokens), 0)::bigint AS local_prompt_cache_input_tokens,
    COALESCE(SUM(local_prompt_cache_read_input_tokens), 0)::bigint AS local_prompt_cache_read_input_tokens,
    COALESCE(SUM(local_prompt_cache_creation_input_tokens), 0)::bigint AS local_prompt_cache_creation_input_tokens,
    COALESCE(SUM(total_estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
    COALESCE(SUM(total_original_cost_usd), 0)::double precision AS total_original_cost_usd,

    COALESCE(SUM(account_requests), 0)::bigint AS account_requests,
    COALESCE(SUM(account_priced_requests), 0)::bigint AS account_priced_requests,
    COALESCE(SUM(account_unpriced_requests), 0)::bigint AS account_unpriced_requests,
    COALESCE(SUM(account_cost_floor_applied_requests), 0)::bigint AS account_cost_floor_applied_requests,
    COALESCE(SUM(account_raw_cost_usd), 0)::double precision AS account_raw_cost_usd,
    COALESCE(SUM(account_shaped_cost_usd), 0)::double precision AS account_shaped_cost_usd,
    COALESCE(SUM(account_uplifted_cost_usd), 0)::double precision AS account_uplifted_cost_usd,
    COALESCE(SUM(account_profit_usd), 0)::double precision AS account_profit_usd,
    COALESCE(SUM(account_reported_cost_usd), 0)::double precision AS account_reported_cost_usd,
    COALESCE(SUM(account_billable_cost_usd), 0)::double precision AS account_billable_cost_usd,
    COALESCE(SUM(account_cost_floor_delta_usd), 0)::double precision AS account_cost_floor_delta_usd,
    COALESCE(SUM(duration_ms_sum), 0)::bigint AS duration_ms_sum,
    COALESCE(SUM(duration_ms_count), 0)::bigint AS duration_ms_count,
    COALESCE(MAX(duration_ms_max), 0)::bigint AS duration_ms_max,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), dimension, dimension_key;

TRUNCATE TABLE usage_rollup_time_buckets;

INSERT INTO usage_rollup_time_buckets (
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_compat_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd,
    account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
)
SELECT
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_compat_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd, account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
FROM usage_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_cache_read_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    cache_read_input_tokens,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_cache_read_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), cache_read_input_tokens;

TRUNCATE TABLE usage_cache_read_rollup_time_buckets;

INSERT INTO usage_cache_read_rollup_time_buckets (
    bucket_start, cache_read_input_tokens, requests, updated_at
)
SELECT bucket_start, cache_read_input_tokens, requests, updated_at
FROM usage_cache_read_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_duration_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    duration_ms,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_duration_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), duration_ms;

TRUNCATE TABLE usage_duration_rollup_time_buckets;

INSERT INTO usage_duration_rollup_time_buckets (
    bucket_start, duration_ms, requests, updated_at
)
SELECT bucket_start, duration_ms, requests, updated_at
FROM usage_duration_rollup_time_buckets_hourly;
"#;

/// v3：v2 漏了账号成本与原始 token 两列，压缩后会按默认值写成 0。新库一律跑 v3；
/// v1/v2 已执行过的库不再重复压缩。
pub(super) const USAGE_ROLLUP_HOUR_BUCKET_COMPRESSION_V3_SQL: &str = r#"
CREATE TEMP TABLE usage_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    dimension,
    dimension_key,
    NULLIF(MAX(NULLIF(dimension_label, '')), '') AS dimension_label,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(SUM(success_requests), 0)::bigint AS success_requests,
    COALESCE(SUM(error_requests), 0)::bigint AS error_requests,
    COALESCE(SUM(stream_requests), 0)::bigint AS stream_requests,
    COALESCE(SUM(non_stream_requests), 0)::bigint AS non_stream_requests,
    COALESCE(SUM(priced_requests), 0)::bigint AS priced_requests,
    COALESCE(SUM(unpriced_requests), 0)::bigint AS unpriced_requests,
    COALESCE(SUM(local_prompt_cache_requests), 0)::bigint AS local_prompt_cache_requests,
    COALESCE(SUM(simulated_requests), 0)::bigint AS simulated_requests,
    COALESCE(SUM(upstream_metadata_requests), 0)::bigint AS upstream_metadata_requests,


    COALESCE(SUM(total_input_tokens), 0)::bigint AS total_input_tokens,
    COALESCE(SUM(billable_input_tokens), 0)::bigint AS billable_input_tokens,
    COALESCE(SUM(total_compat_input_tokens), 0)::bigint AS total_compat_input_tokens,
    COALESCE(SUM(total_output_tokens), 0)::bigint AS total_output_tokens,
    COALESCE(SUM(total_cache_read_input_tokens), 0)::bigint AS total_cache_read_input_tokens,
    COALESCE(SUM(total_cache_creation_input_tokens), 0)::bigint AS total_cache_creation_input_tokens,
    COALESCE(SUM(local_prompt_cache_input_tokens), 0)::bigint AS local_prompt_cache_input_tokens,
    COALESCE(SUM(local_prompt_cache_read_input_tokens), 0)::bigint AS local_prompt_cache_read_input_tokens,
    COALESCE(SUM(local_prompt_cache_creation_input_tokens), 0)::bigint AS local_prompt_cache_creation_input_tokens,
    COALESCE(SUM(total_estimated_cost_usd), 0)::double precision AS total_estimated_cost_usd,
    COALESCE(SUM(total_original_cost_usd), 0)::double precision AS total_original_cost_usd,

    COALESCE(SUM(account_requests), 0)::bigint AS account_requests,
    COALESCE(SUM(account_priced_requests), 0)::bigint AS account_priced_requests,
    COALESCE(SUM(account_unpriced_requests), 0)::bigint AS account_unpriced_requests,
    COALESCE(SUM(account_cost_floor_applied_requests), 0)::bigint AS account_cost_floor_applied_requests,
    COALESCE(SUM(account_raw_cost_usd), 0)::double precision AS account_raw_cost_usd,
    COALESCE(SUM(account_shaped_cost_usd), 0)::double precision AS account_shaped_cost_usd,
    COALESCE(SUM(account_uplifted_cost_usd), 0)::double precision AS account_uplifted_cost_usd,
    COALESCE(SUM(account_profit_usd), 0)::double precision AS account_profit_usd,
    COALESCE(SUM(account_reported_cost_usd), 0)::double precision AS account_reported_cost_usd,
    COALESCE(SUM(account_billable_cost_usd), 0)::double precision AS account_billable_cost_usd,
    COALESCE(SUM(account_cost_floor_delta_usd), 0)::double precision AS account_cost_floor_delta_usd,
    COALESCE(SUM(account_cost_usd), 0)::double precision AS account_cost_usd,
    COALESCE(SUM(account_raw_tokens), 0)::bigint AS account_raw_tokens,
    COALESCE(SUM(duration_ms_sum), 0)::bigint AS duration_ms_sum,
    COALESCE(SUM(duration_ms_count), 0)::bigint AS duration_ms_count,
    COALESCE(MAX(duration_ms_max), 0)::bigint AS duration_ms_max,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), dimension, dimension_key;

TRUNCATE TABLE usage_rollup_time_buckets;

INSERT INTO usage_rollup_time_buckets (
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_compat_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd,
    account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    account_cost_usd, account_raw_tokens,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
)
SELECT
    bucket_start, dimension, dimension_key, dimension_label, requests,
    success_requests, error_requests, stream_requests, non_stream_requests,
    priced_requests, unpriced_requests, local_prompt_cache_requests,
    simulated_requests, upstream_metadata_requests, total_input_tokens, billable_input_tokens,
    total_compat_input_tokens,
    total_output_tokens, total_cache_read_input_tokens,
    total_cache_creation_input_tokens, local_prompt_cache_input_tokens,
    local_prompt_cache_read_input_tokens, local_prompt_cache_creation_input_tokens,
    total_estimated_cost_usd, total_original_cost_usd, account_requests, account_priced_requests, account_unpriced_requests,
    account_cost_floor_applied_requests, account_raw_cost_usd,
    account_shaped_cost_usd, account_uplifted_cost_usd,
    account_profit_usd, account_reported_cost_usd,
    account_billable_cost_usd, account_cost_floor_delta_usd,
    account_cost_usd, account_raw_tokens,
    duration_ms_sum, duration_ms_count, duration_ms_max, updated_at
FROM usage_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_cache_read_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    cache_read_input_tokens,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_cache_read_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), cache_read_input_tokens;

TRUNCATE TABLE usage_cache_read_rollup_time_buckets;

INSERT INTO usage_cache_read_rollup_time_buckets (
    bucket_start, cache_read_input_tokens, requests, updated_at
)
SELECT bucket_start, cache_read_input_tokens, requests, updated_at
FROM usage_cache_read_rollup_time_buckets_hourly;

CREATE TEMP TABLE usage_duration_rollup_time_buckets_hourly ON COMMIT DROP AS
SELECT
    date_trunc('hour', bucket_start) AS bucket_start,
    duration_ms,
    COALESCE(SUM(requests), 0)::bigint AS requests,
    COALESCE(MAX(updated_at), now()) AS updated_at
FROM usage_duration_rollup_time_buckets
GROUP BY date_trunc('hour', bucket_start), duration_ms;

TRUNCATE TABLE usage_duration_rollup_time_buckets;

INSERT INTO usage_duration_rollup_time_buckets (
    bucket_start, duration_ms, requests, updated_at
)
SELECT bucket_start, duration_ms, requests, updated_at
FROM usage_duration_rollup_time_buckets_hourly;
"#;

#[cfg(test)]
mod platform_migration_tests {
    use super::*;

    fn record(id: &str, created_at: DateTime<Utc>) -> UsageRecord {
        serde_json::from_value(serde_json::json!({
            "platform": "claude", "id": id, "createdAt": created_at.to_rfc3339(),
            "endpoint": "/claude/v1/messages", "stream": false, "model": "claude-sonnet-4-5",
            "status": "success", "usageSource": "upstream_metadata",
            "totalInputTokens": 10, "compatInputTokens": 10, "billableInputTokens": 10,
            "outputTokens": 2, "cacheReadInputTokens": 0,
            "cacheCreationInputTokens": 0, "cacheCreation5mInputTokens": 0,
            "cacheCreation1hInputTokens": 0, "durationMs": 30, "simulated": false,
            "externalAttempts": []
        }))
        .unwrap()
    }

    async fn store() -> Option<Arc<PostgresStore>> {
        let url = crate::storage::integration_test_url("CLAUDE_POOL_TEST_POSTGRES_URL")?;
        let mut config = Config::default();
        config.postgres.url = Some(url);
        Some(Arc::new(
            PostgresStore::connect_test(&config).await.unwrap(),
        ))
    }

    async fn platform_requests(store: &PostgresStore) -> (i64, i64) {
        sqlx::query_as(
            "SELECT COALESCE((SELECT requests FROM usage_rollup_totals WHERE dimension = 'platform' AND dimension_key = 'claude'), 0), COALESCE((SELECT SUM(requests)::bigint FROM usage_rollup_time_buckets WHERE dimension = 'platform' AND dimension_key = 'claude'), 0)",
        )
        .fetch_one(store.pool())
        .await
        .unwrap()
    }

    async fn legacy_record(store: &PostgresStore, record: &UsageRecord) {
        let mut tx = store.pool().begin().await.unwrap();
        assert!(upsert_usage_record_in_tx(&mut tx, record).await.unwrap());
        sqlx::query("UPDATE usage_records SET legacy_platform_present=false WHERE id = $1")
            .bind(&record.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let mut rollups = UsageRollupBatchDelta::default();
        rollups.add_record_with_platform(record, 1, false);
        rollups.apply(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn platform_column_migration_preserves_legacy_rows_json_and_rejects_unknown_accounts() {
        let Some(store) = store().await else { return };
        let usage = PostgresUsageStore::new(store.clone());
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(store.pool())
            .await
            .unwrap();
        legacy_record(&store, &record("legacy-platform-migration", now)).await;
        sqlx::query("INSERT INTO accounts (name, base_url, api_key) VALUES ('legacy-platform', 'https://example.com', 'fixture')")
            .execute(store.pool()).await.unwrap();
        store
            .retire_platform_detail_views_for_legacy_test_schema()
            .await
            .unwrap();
        sqlx::query("ALTER TABLE accounts DROP COLUMN platform")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("ALTER TABLE usage_records DROP COLUMN platform")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM schema_migrations WHERE version IN ('platform-columns-v1', 'platform-gemini-catalog-v1')")
            .execute(store.pool())
            .await
            .unwrap();
        let missing = store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap_err()
            .to_string();
        assert!(missing.contains("accounts.platform"));
        assert!(missing.contains("usage_records.platform"));
        let before: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM accounts), (SELECT COUNT(*) FROM usage_records)",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        store.migrate_with_options(false).await.unwrap();
        store.migrate_with_options(false).await.unwrap();
        let after: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM accounts), (SELECT COUNT(*) FROM usage_records)",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(after, before);
        let platforms: (String, String, bool) = sqlx::query_as("SELECT (SELECT platform FROM accounts LIMIT 1), platform, COALESCE(data ? 'platform', false) FROM usage_records WHERE id = 'legacy-platform-migration'")
            .fetch_one(store.pool()).await.unwrap();
        assert_eq!(
            platforms,
            ("claude".to_string(), "claude".to_string(), false)
        );
        assert_eq!(platform_requests(&store).await, (0, 0));
        assert!(
            sqlx::query("UPDATE accounts SET platform = 'unknown'")
                .execute(store.pool())
                .await
                .is_err()
        );
        let records = usage.query(UsageRecordQuery::default()).await.unwrap();
        assert_eq!(records.records[0].platform.as_str(), "claude");
        let index_exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname = current_schema() AND indexname = 'usage_records_platform_created_at_idx')")
            .fetch_one(store.pool()).await.unwrap();
        assert!(index_exists);
        store
            .verify_required_schema_compatibility(false)
            .await
            .unwrap();
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn legacy_platform_rollups_do_not_subtract_new_rows_during_update_reset_or_cleanup() {
        let Some(store) = store().await else { return };
        let usage = PostgresUsageStore::new(store.clone());
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(store.pool())
            .await
            .unwrap();
        let old_time = now - ChronoDuration::minutes(20);
        legacy_record(&store, &record("legacy-delete", old_time)).await;
        legacy_record(&store, &record("legacy-update", old_time)).await;
        usage
            .record_batch(vec![record("new-keep", now)])
            .await
            .unwrap();
        assert_eq!(platform_requests(&store).await, (1, 1));
        usage
            .reset_usage_rollups_from_active_records()
            .await
            .unwrap();
        usage.rebuild_usage_route_dimensions().await.unwrap();
        usage.backfill_usage_overview_totals().await.unwrap();
        assert_eq!(platform_requests(&store).await, (1, 1));
        usage
            .record_batch(vec![record("legacy-update", now)])
            .await
            .unwrap();
        assert_eq!(platform_requests(&store).await, (2, 2));
        usage
            .record_batch(vec![record("new-keep", now)])
            .await
            .unwrap();
        assert_eq!(platform_requests(&store).await, (2, 2));
        let cutoff = now - ChronoDuration::minutes(10);
        assert_eq!(
            usage
                .soft_delete_cleanup_batch(cutoff, 100)
                .await
                .unwrap()
                .processed_rows,
            1
        );
        assert_eq!(platform_requests(&store).await, (2, 2));
        assert_eq!(
            usage
                .hard_delete_cleanup_batch(cutoff, 100)
                .await
                .unwrap()
                .processed_rows,
            0
        );
        assert_eq!(platform_requests(&store).await, (2, 2));
        let future = now + ChronoDuration::minutes(1);
        assert_eq!(
            usage
                .hard_delete_cleanup_batch(future, 100)
                .await
                .unwrap()
                .processed_rows,
            3
        );
        assert_eq!(platform_requests(&store).await, (0, 0));
        store.drop_test_schema().await.unwrap();
    }
}

#[cfg(test)]
#[path = "schema_platform_g1_tests.rs"]
mod platform_g1_tests;

#[cfg(test)]
#[path = "routes_relational_tests.rs"]
mod routes_relational_tests;

impl PostgresStore {
    async fn usage_platform_schema_issues(&self) -> anyhow::Result<Vec<String>> {
        let mut issues = Vec::new();
        let rows = sqlx::query("SELECT table_name,column_name,data_type,is_nullable,column_default FROM information_schema.columns WHERE table_schema=current_schema()")
            .fetch_all(&self.pool).await?;
        let column_specs = [
            (
                "usage_records",
                "platform_rollup_generation",
                "bigint",
                Some("0"),
            ),
            ("usage_platform_coverage", "platform", "text", None),
            ("usage_platform_coverage", "generation", "bigint", Some("1")),
            (
                "usage_platform_coverage",
                "totals_exact",
                "boolean",
                Some("false"),
            ),
            (
                "usage_platform_coverage",
                "exact_from",
                "timestamp with time zone",
                Some("now()"),
            ),
            (
                "usage_platform_coverage",
                "detail_available_from",
                "timestamp with time zone",
                Some("now()"),
            ),
            (
                "usage_platform_coverage",
                "r6_source_exact",
                "boolean",
                Some("false"),
            ),
            (
                "usage_platform_coverage",
                "source",
                "text",
                Some("'uninitialized'"),
            ),
            (
                "usage_platform_coverage",
                "updated_at",
                "timestamp with time zone",
                Some("now()"),
            ),
        ];
        for (table, column, kind, default) in column_specs {
            let valid = rows.iter().any(|row| {
                row.get::<String, _>("table_name") == table
                    && row.get::<String, _>("column_name") == column
                    && row.get::<String, _>("data_type") == kind
                    && row.get::<String, _>("is_nullable") == "NO"
                    && row
                        .get::<Option<String>, _>("column_default")
                        .map(|value| canonical_platform_check_expression(&value))
                        == default.map(canonical_platform_check_expression)
            });
            if !valid {
                issues.push(format!("{table}.{column}.type/default/nullability"));
            }
        }
        if !rows.iter().any(|row| {
            row.get::<String, _>("table_name") == "usage_platform_coverage"
                && row.get::<String, _>("column_name") == "proof"
                && row.get::<String, _>("data_type") == "text"
        }) {
            issues.push("usage_platform_coverage.proof".into());
        }
        let relations: Vec<(String,String)>=sqlx::query_as("SELECT c.relname::text,c.relkind::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema()")
            .fetch_all(&self.pool).await?;
        let primary_keys=sqlx::query("SELECT t.relname AS table_name,array_agg(a.attname::text ORDER BY k.ordinality) AS columns FROM pg_constraint c JOIN pg_class t ON t.oid=c.conrelid JOIN pg_namespace n ON n.oid=t.relnamespace CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS k(attnum,ordinality) JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.attnum WHERE n.nspname=current_schema() AND c.contype='p' GROUP BY t.relname")
            .fetch_all(&self.pool).await?;
        let keys_for = |name: &str| -> Option<Vec<String>> {
            primary_keys
                .iter()
                .find(|row| row.get::<String, _>("table_name") == name)
                .map(|row| row.get("columns"))
        };
        if keys_for("usage_platform_coverage").as_deref()
            != Some(["platform".to_string()].as_slice())
        {
            issues.push("usage_platform_coverage.primary_key=(platform)".into());
        }
        for name in USAGE_PLATFORM_TABLES {
            let legacy: Vec<_> = rows
                .iter()
                .filter(|row| row.get::<String, _>("table_name") == name)
                .collect();
            for platform in Platform::ALL {
                let leaf = UsageRollupTarget::Platform(platform).table(name);
                if !relations
                    .iter()
                    .any(|(relation, kind)| relation == &leaf && kind == "r")
                {
                    issues.push(format!("{leaf}.table"));
                }
                for old in &legacy {
                    let column = old.get::<String, _>("column_name");
                    if !rows.iter().any(|row| {
                        row.get::<String, _>("table_name") == leaf
                            && row.get::<String, _>("column_name") == column
                            && row.get::<String, _>("data_type")
                                == old.get::<String, _>("data_type")
                            && row.get::<String, _>("is_nullable")
                                == old.get::<String, _>("is_nullable")
                    }) {
                        issues.push(format!("{leaf}.{column}.type/nullability"));
                    }
                }
                if keys_for(&leaf).is_none() || keys_for(&leaf) != keys_for(name) {
                    issues.push(format!("{leaf}.primary_key"));
                }
            }
        }
        for (view, source) in [
            ("usage_records_p_claude", "usage_records"),
            ("usage_records_p_gemini", "usage_records"),
            ("usage_platform_rollup_totals", "usage_rollup_totals"),
            (
                "usage_platform_rollup_time_buckets",
                "usage_rollup_time_buckets",
            ),
            (
                "usage_platform_cache_read_totals",
                "usage_cache_read_totals",
            ),
            (
                "usage_platform_cache_read_time_buckets",
                "usage_cache_read_rollup_time_buckets",
            ),
            (
                "usage_platform_duration_time_buckets",
                "usage_duration_rollup_time_buckets",
            ),
        ] {
            if !relations
                .iter()
                .any(|(relation, kind)| relation == view && kind == "v")
            {
                issues.push(format!("{view}.view"));
            }
            for old in rows
                .iter()
                .filter(|row| row.get::<String, _>("table_name") == source)
            {
                let column = old.get::<String, _>("column_name");
                if !rows.iter().any(|row| {
                    row.get::<String, _>("table_name") == view
                        && row.get::<String, _>("column_name") == column
                        && row.get::<String, _>("data_type") == old.get::<String, _>("data_type")
                }) {
                    issues.push(format!("{view}.{column}.type"));
                }
            }
        }
        let checks=sqlx::query("SELECT pg_get_expr(c.conbin,c.conrelid) AS expression,c.convalidated FROM pg_constraint c JOIN pg_class t ON t.oid=c.conrelid JOIN pg_namespace n ON n.oid=t.relnamespace WHERE n.nspname=current_schema() AND t.relname='usage_platform_coverage' AND c.contype='c'")
            .fetch_all(&self.pool).await?;
        if !checks.iter().any(|row| {
            row.get::<bool, _>("convalidated")
                && canonical_platform_check_expression(&row.get::<String, _>("expression"))
                    == canonical_platform_check_expression(TWO_PLATFORM_CHECK_EXPRESSION)
        }) {
            issues.push("usage_platform_coverage.platform_check".into());
        }
        if rows.iter().any(|row| {
            row.get::<String, _>("table_name") == "usage_platform_coverage"
                && row.get::<String, _>("column_name") == "platform"
        }) {
            let platforms: Vec<String> = sqlx::query_scalar(
                "SELECT platform FROM usage_platform_coverage ORDER BY platform",
            )
            .fetch_all(&self.pool)
            .await?;
            if platforms != vec!["claude".to_string(), "gemini".to_string()] {
                issues.push("usage_platform_coverage.platform_rows".into());
            }
        }
        Ok(issues)
    }
}
