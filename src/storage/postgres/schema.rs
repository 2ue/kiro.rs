#[allow(unused_imports)]
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RequiredPostgresColumn {
    pub(super) table_name: &'static str,
    pub(super) column_name: &'static str,
}

pub(super) const REQUIRED_POSTGRES_SCHEMA_COLUMNS: &[RequiredPostgresColumn] = &[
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
        name: "idx_usage_records_account_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_account_created ON usage_records (account_id, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_model_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_model_created ON usage_records (model, created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_upstream_model_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_upstream_model_created ON usage_records ((data->>'upstreamModel'), created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_external_outbound_model_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_external_outbound_model_created ON usage_records ((data->>'externalOutboundModel'), created_at DESC) WHERE deleted_at IS NULL",
    },
    UsageIndexDefinition {
        table: "usage_records",
        name: "idx_usage_records_account_json_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_account_json_created ON usage_records ((data->>'accountId'), created_at DESC) WHERE deleted_at IS NULL",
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
        name: "idx_usage_records_request_api_key_created",
        sql: "CREATE INDEX IF NOT EXISTS idx_usage_records_request_api_key_created ON usage_records ((data->>'requestApiKeyId'), created_at DESC) WHERE deleted_at IS NULL",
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
        sql: "CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_account_event_created ON admin_audit_logs ((detail->>'accountEvent'), created_at DESC) WHERE detail ? 'accountEvent'",
    },
];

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
        let account_platform_constraint_current: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'accounts'::regclass AND conname = 'accounts_platform_check' AND convalidated AND pg_get_constraintdef(oid) = 'CHECK ((platform = ''claude''::text))')"
        ).fetch_one(&self.pool).await?;
        if !account_platform_constraint_current {
            missing.push("accounts.platform_check=claude".to_string());
        }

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
    for statement in sql.split(";") {
        let statement = statement.trim();
        if !statement.is_empty() {
            sqlx::query(statement).execute(&mut **conn).await?;
        }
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
        let rows = sqlx::query(
            r#"
            SELECT id, platform, data
            FROM usage_records
            WHERE deleted_at IS NULL
              AND rollup_active
              AND ($1::text IS NULL OR id > $1)
            ORDER BY id ASC
            LIMIT 1000
            "#,
        )
        .bind(last_id.as_deref())
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            last_id = Some(row.try_get("id")?);
            let value: serde_json::Value = row.try_get("data")?;
            let include_platform = value.get("platform").is_some();
            let mut record: UsageRecord = serde_json::from_value(value)?;
            record.platform = serde_json::from_value(row.try_get::<String, _>("platform")?.into())?;
            apply_usage_record_legacy_cost_compatibility(&mut record);
            backfill.add_record(&record, include_platform);
            scanned += 1;
        }
    }
    backfill.apply(tx).await?;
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
    if let Some((summarized, live)) = usage_rollups_exceed_live_records(tx).await? {
        tracing::warn!(
            summarized,
            live,
            "汇总表覆盖的历史多于现存明细，启动时跳过总览合计列回填，避免抹掉已删明细对应的统计"
        );
        mark_usage_overview_totals_backfilled(tx).await?;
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
    run_versioned_migration_in_tx(&mut tx, version, sql).await?;
    tx.commit().await?;
    Ok(())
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
        if applied_checksum != checksum {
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
    for statement in sql.split(";") {
        let statement = statement.trim();
        if !statement.is_empty() {
            sqlx::query(statement).execute(&mut **tx).await?;
        }
    }
    Ok(())
}

pub(super) const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS runtime_config (
    id TEXT PRIMARY KEY,
    config JSONB NOT NULL,
    version BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE runtime_config
    ADD COLUMN IF NOT EXISTS version BIGINT NOT NULL DEFAULT 1;


CREATE TABLE IF NOT EXISTS accounts (
    platform TEXT NOT NULL DEFAULT 'claude',
    tags TEXT[] NOT NULL DEFAULT '{}',
    proxy_url TEXT,
    cost_multiplier DOUBLE PRECISION NOT NULL DEFAULT 1,
    overrides JSONB NOT NULL DEFAULT '{}'::jsonb,
    id BIGSERIAL PRIMARY KEY,
    revision BIGINT NOT NULL DEFAULT 1,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    auth_type TEXT NOT NULL DEFAULT 'bearer',
    enabled BOOLEAN NOT NULL DEFAULT true,
    priority INTEGER NOT NULL DEFAULT 100,
    max_concurrent_requests INTEGER NOT NULL DEFAULT 10,
    usage_projection_mode TEXT NOT NULL DEFAULT 'current_path_policy',
    stream_response_mode TEXT,
    raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max' CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost')),
    skip_non_stream_usage_projection BOOLEAN NOT NULL DEFAULT false,
    auto_disable_policy TEXT NOT NULL DEFAULT 'inherit',
    pre_output_stream_retry_mode TEXT NOT NULL DEFAULT 'inherit',
    header_profile TEXT NOT NULL DEFAULT 'generic',
    append_beta_query BOOLEAN NOT NULL DEFAULT false,
    header_overrides JSONB NOT NULL DEFAULT '{}'::jsonb,
    wire_profile TEXT NOT NULL DEFAULT 'default',
    tls_profile TEXT NOT NULL DEFAULT 'default',
    auto_disabled BOOLEAN NOT NULL DEFAULT false,
    auto_disabled_reason TEXT,
    auto_disabled_at TIMESTAMPTZ,
    auto_disabled_until TIMESTAMPTZ,
    auto_disabled_last_error TEXT,
    normalize_model_version_dots BOOLEAN NOT NULL DEFAULT false,
    model_mapping_mode TEXT NOT NULL DEFAULT 'passthrough_mapping',
    model_mapping_require_match BOOLEAN NOT NULL DEFAULT false,
    model_mapping_rules JSONB NOT NULL DEFAULT '[]'::jsonb,
    model_filter_mode TEXT NOT NULL DEFAULT 'allowlist' CHECK (model_filter_mode IN ('allowlist','denylist')),
    supported_models JSONB NOT NULL DEFAULT '[]'::jsonb,
    route_mode TEXT NOT NULL DEFAULT 'allow_all',
    route_rules JSONB NOT NULL DEFAULT '[]'::jsonb,
    notes TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ
);

ALTER TABLE accounts ADD COLUMN IF NOT EXISTS model_filter_mode TEXT NOT NULL DEFAULT 'allowlist' CHECK (model_filter_mode IN ('allowlist','denylist'));

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auth_type TEXT NOT NULL DEFAULT 'bearer';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS enabled BOOLEAN NOT NULL DEFAULT true;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS priority INTEGER NOT NULL DEFAULT 100;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS max_concurrent_requests INTEGER NOT NULL DEFAULT 10;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS usage_projection_mode TEXT NOT NULL DEFAULT 'current_path_policy';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS stream_response_mode TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS raw_usage_source TEXT NOT NULL DEFAULT 'legacy_max' CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost'));
ALTER TABLE accounts DROP CONSTRAINT IF EXISTS accounts_raw_usage_source_check;
ALTER TABLE accounts ADD CONSTRAINT accounts_raw_usage_source_check
    CHECK (raw_usage_source IN ('legacy_max', 'upstream_last', 'upstream_last_max_cost'));


ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS skip_non_stream_usage_projection BOOLEAN NOT NULL DEFAULT false;



ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disable_policy TEXT NOT NULL DEFAULT 'inherit';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS pre_output_stream_retry_mode TEXT NOT NULL DEFAULT 'inherit';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS header_profile TEXT NOT NULL DEFAULT 'generic';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS append_beta_query BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS header_overrides JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS wire_profile TEXT NOT NULL DEFAULT 'default';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS tls_profile TEXT NOT NULL DEFAULT 'default';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_reason TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_at TIMESTAMPTZ;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_until TIMESTAMPTZ;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS auto_disabled_last_error TEXT;


ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS normalize_model_version_dots BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_mode TEXT NOT NULL DEFAULT 'passthrough_mapping';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_require_match BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS model_mapping_rules JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS supported_models JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS route_mode TEXT NOT NULL DEFAULT 'allow_all';

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS route_rules JSONB NOT NULL DEFAULT '[]'::jsonb;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS notes TEXT;

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT now();

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_accounts_active_priority
    ON accounts (priority ASC, id ASC)
    WHERE deleted_at IS NULL AND enabled = true;

CREATE INDEX IF NOT EXISTS idx_accounts_auto_disabled
    ON accounts (auto_disabled, auto_disabled_until)
    WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS usage_records (
    platform TEXT NOT NULL DEFAULT 'claude',
    id TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL,
    endpoint TEXT NOT NULL,
    stream BOOLEAN NOT NULL,
    model TEXT NOT NULL,
    conversation_id TEXT,
    account_id BIGINT,
    account_label TEXT,
    status TEXT NOT NULL,
    usage_source TEXT NOT NULL,
    total_input_tokens INTEGER NOT NULL,
    compat_input_tokens INTEGER NOT NULL,
    billable_input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_input_tokens INTEGER NOT NULL,
    cache_creation_input_tokens INTEGER NOT NULL,
    cache_creation_5m_input_tokens INTEGER NOT NULL,
    cache_creation_1h_input_tokens INTEGER NOT NULL,
    estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    pricing_available BOOLEAN NOT NULL DEFAULT false,
    pricing_model TEXT,
    duration_ms BIGINT NOT NULL DEFAULT 0,
    simulated BOOLEAN NOT NULL DEFAULT false,
    error_type TEXT,
    error_message TEXT,
    error_detail TEXT,
    data JSONB NOT NULL,
    deleted_at TIMESTAMPTZ,
    rollup_active BOOLEAN NOT NULL DEFAULT true,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS endpoint TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS stream BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS model TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS conversation_id TEXT,
    ADD COLUMN IF NOT EXISTS account_id BIGINT,
    ADD COLUMN IF NOT EXISTS account_label TEXT,
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'unknown',
    ADD COLUMN IF NOT EXISTS usage_source TEXT NOT NULL DEFAULT 'none',
    ADD COLUMN IF NOT EXISTS total_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS compat_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS output_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_read_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_5m_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cache_creation_1h_input_tokens INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS pricing_available BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS pricing_model TEXT,
    ADD COLUMN IF NOT EXISTS duration_ms BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS error_type TEXT,
    ADD COLUMN IF NOT EXISTS error_message TEXT,
    ADD COLUMN IF NOT EXISTS error_detail TEXT,
    ADD COLUMN IF NOT EXISTS data JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS rollup_active BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE IF NOT EXISTS usage_cleanup_watermarks (
    scope TEXT PRIMARY KEY,
    cutoff_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS usage_cleanup_jobs (
    job_id TEXT PRIMARY KEY,
    mode TEXT NOT NULL CHECK (mode IN ('soft_delete', 'hard_delete')),
    include_summary BOOLEAN NOT NULL DEFAULT false,
    cutoff_at TIMESTAMPTZ NOT NULL,
    batch_size INTEGER NOT NULL CHECK (batch_size > 0 AND batch_size <= 10000),
    max_batches INTEGER NOT NULL CHECK (max_batches > 0 AND max_batches <= 10000),
    max_rows BIGINT CHECK (max_rows IS NULL OR max_rows >= 0),
    pause_ms_between_batches BIGINT NOT NULL CHECK (
        pause_ms_between_batches >= 0 AND pause_ms_between_batches <= 10000
    ),
    status TEXT NOT NULL CHECK (
        status IN ('queued', 'running', 'paused', 'completed', 'cancelled', 'failed')
    ),
    phase TEXT NOT NULL DEFAULT 'postgres' CHECK (
        phase IN ('postgres', 'redis_admin_cache', 'redis_snapshots', 'complete')
    ),
    matched_rows BIGINT,
    remaining_rows BIGINT,
    processed_rows BIGINT NOT NULL DEFAULT 0,
    last_batch_rows BIGINT NOT NULL DEFAULT 0,
    batches INTEGER NOT NULL DEFAULT 0,
    cancel_requested BOOLEAN NOT NULL DEFAULT false,
    stop_reason TEXT,
    last_error TEXT,
    redis_deleted_keys BIGINT NOT NULL DEFAULT 0,
    redis_delete_commands BIGINT NOT NULL DEFAULT 0,
    redis_max_command_keys INTEGER NOT NULL DEFAULT 0,
    redis_scan_passes INTEGER NOT NULL DEFAULT 0,
    redis_used_del_fallback BOOLEAN NOT NULL DEFAULT false,
    redis_pass_limit_reached BOOLEAN NOT NULL DEFAULT false,
    lease_owner TEXT,
    lease_until TIMESTAMPTZ,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_single_active
    ON usage_cleanup_jobs ((1))
    WHERE status IN ('queued', 'running');
CREATE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_started
    ON usage_cleanup_jobs (started_at DESC, job_id DESC);
CREATE INDEX IF NOT EXISTS idx_usage_cleanup_jobs_recovery
    ON usage_cleanup_jobs (status, lease_until, started_at)
    WHERE status IN ('queued', 'running');

CREATE TABLE IF NOT EXISTS usage_rollup_totals (
    dimension TEXT NOT NULL,
    dimension_key TEXT NOT NULL,
    dimension_label TEXT,
    requests BIGINT NOT NULL DEFAULT 0,
    success_requests BIGINT NOT NULL DEFAULT 0,
    error_requests BIGINT NOT NULL DEFAULT 0,
    stream_requests BIGINT NOT NULL DEFAULT 0,
    non_stream_requests BIGINT NOT NULL DEFAULT 0,
    priced_requests BIGINT NOT NULL DEFAULT 0,
    unpriced_requests BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    simulated_requests BIGINT NOT NULL DEFAULT 0,
    upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    total_input_tokens BIGINT NOT NULL DEFAULT 0,
    billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_output_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    account_requests BIGINT NOT NULL DEFAULT 0,
    account_priced_requests BIGINT NOT NULL DEFAULT 0,
    account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    duration_ms_count BIGINT NOT NULL DEFAULT 0,
    duration_ms_max BIGINT NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (dimension, dimension_key)
);

ALTER TABLE usage_rollup_totals
    ADD COLUMN IF NOT EXISTS dimension_label TEXT,
    ADD COLUMN IF NOT EXISTS requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS success_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS error_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS non_stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    ADD COLUMN IF NOT EXISTS total_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_output_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    ADD COLUMN IF NOT EXISTS account_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_count BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_max BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE IF NOT EXISTS usage_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    dimension TEXT NOT NULL,
    dimension_key TEXT NOT NULL,
    dimension_label TEXT,
    requests BIGINT NOT NULL DEFAULT 0,
    success_requests BIGINT NOT NULL DEFAULT 0,
    error_requests BIGINT NOT NULL DEFAULT 0,
    stream_requests BIGINT NOT NULL DEFAULT 0,
    non_stream_requests BIGINT NOT NULL DEFAULT 0,
    priced_requests BIGINT NOT NULL DEFAULT 0,
    unpriced_requests BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    simulated_requests BIGINT NOT NULL DEFAULT 0,
    upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    total_input_tokens BIGINT NOT NULL DEFAULT 0,
    billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_output_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    account_requests BIGINT NOT NULL DEFAULT 0,
    account_priced_requests BIGINT NOT NULL DEFAULT 0,
    account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    duration_ms_count BIGINT NOT NULL DEFAULT 0,
    duration_ms_max BIGINT NOT NULL DEFAULT 0,
    account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, dimension, dimension_key)
);

ALTER TABLE usage_rollup_time_buckets
    ADD COLUMN IF NOT EXISTS dimension_label TEXT,
    ADD COLUMN IF NOT EXISTS requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS success_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS error_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS non_stream_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS simulated_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS upstream_metadata_requests BIGINT NOT NULL DEFAULT 0,


    ADD COLUMN IF NOT EXISTS total_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS billable_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_compat_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_output_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_read_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS local_prompt_cache_creation_input_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_original_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,

    ADD COLUMN IF NOT EXISTS account_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_priced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_unpriced_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_applied_requests BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_shaped_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_uplifted_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_profit_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_reported_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_billable_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_floor_delta_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_sum BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_count BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS duration_ms_max BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS account_raw_tokens BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE IF NOT EXISTS usage_cache_read_totals (
    cache_read_input_tokens INTEGER NOT NULL PRIMARY KEY,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS usage_cache_read_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    cache_read_input_tokens INTEGER NOT NULL,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, cache_read_input_tokens)
);

CREATE TABLE IF NOT EXISTS usage_duration_rollup_time_buckets (
    bucket_start TIMESTAMPTZ NOT NULL,
    duration_ms INTEGER NOT NULL,
    requests BIGINT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (bucket_start, duration_ms)
);

CREATE TABLE IF NOT EXISTS model_pricing (
    model TEXT PRIMARY KEY,
    input_cost_per_token DOUBLE PRECISION NOT NULL,
    output_cost_per_token DOUBLE PRECISION NOT NULL,
    cache_creation_input_token_cost DOUBLE PRECISION NOT NULL,
    cache_read_input_token_cost DOUBLE PRECISION NOT NULL,
    source TEXT NOT NULL,
    source_url TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

ALTER TABLE model_pricing
    ADD COLUMN IF NOT EXISTS cache_creation_1h_input_token_cost DOUBLE PRECISION NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS model_pricing_sync_status (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    source_url TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    model_count INTEGER NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS model_capabilities (
    listed BOOLEAN NOT NULL DEFAULT true,
    model TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    description TEXT,
    max_input_tokens INTEGER,
    max_output_tokens INTEGER,
    supports_prompt_caching BOOLEAN,
    supported_input_types TEXT[] NOT NULL DEFAULT '{}',
    source TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS model_capabilities_sync_status (
    id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    last_synced_at TEXT,
    last_error TEXT,
    model_count INTEGER NOT NULL DEFAULT 0,





    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);







CREATE TABLE IF NOT EXISTS account_quality_samples (
    account_id BIGINT NOT NULL,
    sampled_at TIMESTAMPTZ NOT NULL,
    recent_error_rate DOUBLE PRECISION NOT NULL DEFAULT 0,
    ttft_ewma_ms DOUBLE PRECISION,
    latency_ewma_ms DOUBLE PRECISION,
    sample_count BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, sampled_at)
);

CREATE INDEX IF NOT EXISTS idx_account_quality_samples_sampled_at
    ON account_quality_samples (sampled_at);

CREATE TABLE IF NOT EXISTS admin_audit_logs (
    id BIGSERIAL PRIMARY KEY,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    object_type TEXT NOT NULL,
    object_id TEXT,
    success BOOLEAN NOT NULL,
    error_message TEXT,
    detail JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_created_at
    ON admin_audit_logs (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_admin_audit_logs_action_created
    ON admin_audit_logs (action, created_at DESC);

CREATE TABLE IF NOT EXISTS route_scenarios (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT,
    content JSONB NOT NULL DEFAULT '{}'::jsonb,
    revision BIGINT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
"#;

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
            "endpoint": "/v1/messages", "stream": false, "model": "claude-sonnet-4-5",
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
        sqlx::query("UPDATE usage_records SET data = data - 'platform' WHERE id = $1")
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
        sqlx::query("ALTER TABLE accounts DROP COLUMN platform")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("ALTER TABLE usage_records DROP COLUMN platform")
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM schema_migrations WHERE version = 'platform-columns-v1'")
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
        let platforms: (String, String, bool) = sqlx::query_as("SELECT (SELECT platform FROM accounts LIMIT 1), platform, data ? 'platform' FROM usage_records WHERE id = 'legacy-platform-migration'")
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
