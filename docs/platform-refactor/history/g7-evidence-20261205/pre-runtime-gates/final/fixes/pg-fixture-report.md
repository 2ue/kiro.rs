# G5派生视图下的旧schema迁移夹具修复

首轮默认完整1675/4/13中两个迁移测试在构造旧schema时失败，尚未触达原正式迁移断言。原始证据 `full-default-before-eof-fix.log` 保留。PG返回2BP01：G5 `usage_records_p_claude/gemini` 两个`SELECT *` view依赖要删除的usage_records列。

仅测试setup修复：`PostgresStore`新增cfg(test) helper `retire_platform_detail_views_for_legacy_test_schema`，必须有owned test_schema，所有对象显式schema限定，不使用DROP CASCADE；同事务DROP这两个view并DELETE `usage-platform-rollups-v1` marker，使测试后续原`migrate_with_options`走正式迁移重建。

`schema.rs`的`platform_column_migration_preserves_legacy_rows_json_and_rejects_unknown_accounts`、`mod.rs`的`postgres_startup_migration_repairs_usage_dashboard_upgrade_columns`在删除旧列前调用helper。只新增setup/helper行，没有删除或修改任何旧断言，正式迁移SQL未改。

其余同类DROP已检查：accounts revision/raw_usage_source/model_filter_mode、model capabilities/pricing平台和分档列没有G5明细view依赖；usage_rollup_* global列不被union view直接引用，union view引用的是独立leaf表；平台leaf兼容性测试已在DROP leaf前显式DROP对应view。因此没有扩大为删除五union view、十leaf表或任意其他schema对象。

两个变化文件Rust1.92.0直接rustfmt-check及diff-check通过，diff核实removed lines=0。没有运行Cargo、服务、SQL或数据库，不能声称迁移动态通过；主会统一编译后至少复跑上述两测试，再继续最终全套。文件hash见 `migration-fixture-source-freeze.json`。
