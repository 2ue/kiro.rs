#[allow(unused_imports)]
use super::*;

pub(crate) async fn handle_cli_command(command: Command, config: &Config) -> anyhow::Result<()> {
    match command {
        Command::ExportLegacy {
            from_postgres,
            out,
            redact_secrets,
        } => migration::export_legacy(&from_postgres, &out, redact_secrets).await,
        Command::ImportLegacy { file, apply } => {
            migration::import_legacy(&file, apply, config).await
        }
        Command::Maintenance { command } => handle_maintenance_command(command, config).await,
    }
}

pub(crate) async fn handle_maintenance_command(
    command: MaintenanceCommand,
    config: &Config,
) -> anyhow::Result<()> {
    let mut maintenance_config = config.clone();
    maintenance_config.postgres.compress_usage_rollups_on_start = false;
    if matches!(command, MaintenanceCommand::Migrate) {
        maintenance_config.postgres.migrate_on_start = true;
    }
    let maintenance_guard =
        PostgresUsageLifecycleGuard::acquire_offline_maintenance(&maintenance_config).await?;
    let store = PostgresStore::connect(&maintenance_config).await?;
    match command {
        MaintenanceCommand::Migrate => {
            println!("postgres startup migration completed");
        }
        MaintenanceCommand::UsageIndexes => {
            store.migrate_with_options(false).await?;
            store.create_usage_indexes_concurrently().await?;
            println!("usage indexes maintenance completed");
        }
        MaintenanceCommand::UsageStructuredBackfill { batch_size } => {
            store.migrate_with_options(false).await?;
            let usage = PostgresUsageStore::new(std::sync::Arc::new(store.clone()));
            let scanned = usage.backfill_structured_usage(batch_size).await?;
            usage.create_structured_usage_indexes_concurrently().await?;
            println!("usage structured backfill completed: records={scanned}");
        }
        MaintenanceCommand::AuditStructuredBackfill { batch_size } => {
            store.migrate_with_options(false).await?;
            let updated = store
                .backfill_structured_admin_audit_logs(batch_size)
                .await?;
            println!("audit structured backfill completed: records={updated}");
        }
        MaintenanceCommand::UsageLegacyCostBackfill => {
            store.backfill_usage_legacy_cost_fields().await?;
            println!("usage legacy cost field backfill completed");
        }
        MaintenanceCommand::UsageRollupCompression => {
            store.compress_usage_rollups_to_hour_buckets().await?;
            println!("usage rollup compression completed");
        }
        MaintenanceCommand::UsageOverviewTotalsBackfill => {
            store.migrate_with_options(false).await?;
            let scanned = PostgresUsageStore::new(std::sync::Arc::new(store))
                .backfill_usage_overview_totals()
                .await?;
            println!("usage overview totals backfill completed: records={scanned}");
        }
        MaintenanceCommand::UsageRouteDimensionBackfill => {
            store.migrate_with_options(false).await?;
            let scanned = PostgresUsageStore::new(std::sync::Arc::new(store))
                .rebuild_usage_route_dimensions()
                .await?;
            println!("usage route dimension backfill completed: records={scanned}");
        }
        MaintenanceCommand::UsagePlatformRollups {
            claude_baseline_proof,
        } => {
            store.migrate_with_options(false).await?;
            let usage = PostgresUsageStore::new(std::sync::Arc::new(store));
            if let Some(proof) = claude_baseline_proof {
                usage
                    .initialize_platform_rollups_from_claude_baseline(&proof)
                    .await?;
            } else {
                usage
                    .initialize_platform_rollups_from_retained_history()
                    .await?;
            }
            println!("usage platform rollups initialization completed");
        }
        MaintenanceCommand::UsageDemoSeed { days, seed, reset } => {
            let report = seed_usage_demo(&store, days, seed, reset).await?;
            println!(
                "usage demo seed completed: database={} days={} records={} external={} accounts={} pools={}",
                report.database,
                report.days,
                report.records,
                report.external_records,
                report.accounts,
                report.pools
            );
        }
    }
    maintenance_guard.release().await?;
    Ok(())
}
