# 存储对照测试与旧库演练

在仓库根目录运行。历史数据见[实施验收](../../docs/gateway-architecture/05-存储优化实施验收.md)。只复核仓库内的结果时，无需启动服务或编译 Rust。

```bash
set -euo pipefail
evidence=docs/gateway-architecture/evidence
check=$(mktemp)
python3 -B scripts/storage-bench/report.py "$evidence" > "$check"
cmp "$check" "$evidence/summary.json"
```

## 环境和隔离

实测使用 x86_64 Linux / WSL、Python 3.12、Git、Bash、Rust 1.92、Docker、PostgreSQL 16、Redis 7.4、Node 24 和 pnpm。需要能从工作树执行 `git archive`，并具备项目正常编译所需的工具、依赖与磁盘空间。在 WSL 访问 Windows 工作树时，先确认 `git rev-parse --show-toplevel` 指向预期检出目录，且能读取基线对象。所有路径都使用运行脚本的系统所见路径。

```bash
set -euo pipefail
rev=3ec5801f0ce06ec0119a6e2db30a717da1d593f3
git cat-file -e "$rev^{commit}"
(cd ui && pnpm install --frozen-lockfile && pnpm build)
tmp=$(mktemp -d)
out="$tmp/results"
mkdir -p "$out"
export KIRO_VALIDATION_TARGET_ROOT="$tmp/target"
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 RUST_MIN_STACK=8388608
wrapper=$(git rev-parse --git-common-dir)/../feature/tests/run-cargo-scoped.sh
run_scoped_cargo() {
  tr -d '\r' < "$wrapper" | bash -s -- storage-bench-manual -- "$@"
}
printf '本轮目录 %s\n' "$tmp"
```

以下代码块共用同一个 Bash 环境。每轮使用新的输出目录，避免上轮的 `.txt` 覆盖本轮 `.log` 的读取优先级。对照脚本从固定基线归档和当前磁盘源码各取一份临时副本，使用相同的 `ui/dist`，在临时副本注册探针。候选包含未提交文件。所有 Cargo 调用经过仓库 scoped wrapper，由封装管理磁盘预留与清理。测试二进制在清理前复制并设为只读可执行。`--target-dir` 指定封装的 target 根目录，每次构建结束后删除该批次 target。报告及冻结二进制留在 `$tmp`，不会覆盖工作树的 Rust 文件。

## PostgreSQL 与 Redis 对照

```bash
bench=scripts/storage-bench
python3 -B "$bench/postgres/run.py" --out "$out/postgres" --target-dir "$tmp/target" --rounds 2
python3 -B "$bench/postgres/cache.py" --out "$out/cache" --target-dir "$tmp/target"
python3 -B "$bench/postgres/cycles.py" --out "$out/cycles" --target-dir "$tmp/target"
(
  redis_id=$(docker run --rm -d --name gateway-redis-validation-bench-33029 \
    -p 127.0.0.1:33029:6379 redis:7.4-alpine)
  trap 'docker stop "$redis_id" >/dev/null' EXIT
  for attempt in {1..60}; do
    if docker exec "$redis_id" redis-cli PING 2>/dev/null | grep -qx PONG; then break; fi
    sleep 0.5
  done
  docker exec "$redis_id" redis-cli PING | grep -qx PONG
  python3 -B "$bench/redis/run.py" --out "$out/redis" --target-dir "$tmp/target" --rounds 3
)
python3 -B "$bench/report.py" "$out" > "$out/summary.json"
```

- PostgreSQL 脚本自行创建、停止随机回环端口的临时容器。主采样按轮次交换版本顺序，`cache.py` 分别建立 4 MiB 共享缓冲区实例并核对冷态，`cycles.py` 在临时 `sqlx-postgres` 副本中计数协议同步点。独立插桩结果只用于计数。
- Redis 探针要求指定名称、回环端口和空的 0 号库。若名称或端口被占用，先核实环境，不要清空或接管已有实例。脚本逐版本预热，再交错采样，最后执行相关回归。上面的退出清理只停止本次创建的容器。
- `metadata.json` 记录基线和探针指纹，版本信息及二进制指纹按各脚本输出保存。更换依赖或代码后，插桩位置检查可能失败，需要先校核计数位置。复测时记录实际镜像版本，避免把浮动标签当作版本锁。
- `report.py` 接受原始 `.log` 或归档 `.txt`，校验探针执行、六类查询的结果一致性、冷态、重放写行、路由重编、队列完成、清理数量与拒绝迟到写入等，再逐项计算跨轮次中位数。脚本不比较性能阈值，也不替代全量测试和迁移演练。

## 旧库升级与恢复

取同一基线构建旧 CLI，保存独立副本后再编译当前 CLI。演练脚本创建临时数据库，用合成数据执行旧版建库、备份、新版迁移及重复回填、异库恢复、旧版重新打开。失败时查阅终端错误，成功时末行应为 `maintenance ok`。备份仅保存在演练进程内存中。

```bash
mkdir -p "$tmp/base"
git archive "$rev" .cargo Cargo.toml Cargo.lock src tests data scripts/migrations | tar -xf - -C "$tmp/base"
mkdir -p "$tmp/base/ui"
cp -R ui/dist "$tmp/base/ui/dist"
export BENCH_BASE="$tmp/base" BENCH_OUT="$tmp"
run_scoped_cargo bash -c '
  cd "$BENCH_BASE"
  cargo build --locked --profile test --bin claude-pool
  cp "$CARGO_TARGET_DIR/debug/claude-pool" "$BENCH_OUT/before-cli"
  chmod 500 "$BENCH_OUT/before-cli"
'
run_scoped_cargo bash -c '
  cargo build --locked --profile test --bin claude-pool
  cp "$CARGO_TARGET_DIR/debug/claude-pool" "$BENCH_OUT/after-cli"
  chmod 500 "$BENCH_OUT/after-cli"
'
python3 -B scripts/storage-bench/postgres/maintenance.py \
  --before-bin "$tmp/before-cli" --after-bin "$tmp/after-cli" | tee "$out/maintenance-cli.txt"
```

## 回归与默认忽略的测试

下面的存储回归需要另外准备专用、可写的 PostgreSQL 和 Redis 测试实例，通过环境变量提供连接地址。请勿指向业务环境。设置强制执行标志，缺少存储条件时应当失败。压力用例使用单线程，避免同机器上的其他重负载干扰短时窗口。

```bash
: "${CLAUDE_POOL_TEST_POSTGRES_URL:?需要专用 PostgreSQL 测试库}"
: "${CLAUDE_POOL_TEST_REDIS_URL:?需要专用 Redis 测试库}"
export CLAUDE_POOL_REQUIRE_STORAGE_TESTS=1
run_scoped_cargo bash -c '
cargo fmt --all -- --check
cargo test --locked -j 6 -- --test-threads=3
for run in 1 2 3; do
  cargo test --locked --bin claude-pool -- \
    account_static_eligibility_ttl_recovers_cross_instance_changes_for_three_rounds \
    --nocapture --test-threads=1
done
for run in 1 2; do
  for probe in "::health::l2_" production_postgres_only_usage_never_materializes_redis_for_five_rounds; do
    cargo test --locked --bin claude-pool -- "$probe" --ignored --nocapture --test-threads=1
  done
done
(
  unset CARGO_INCREMENTAL
  for probe in refactor_sse_processing_chain_cpu_fixture_benchmark \
    json_whitespace_compression_release_perf_probe \
    json_whitespace_compression_burst_and_recovery_probe \
    json_whitespace_compression_abort_and_recovery_probe prompt_cache_hot_path_benchmark; do
    cargo test --locked --release --bin claude-pool -j 5 -- \
      "$probe" --ignored --nocapture --test-threads=1
  done
)
'
(cd ui && pnpm check && node --experimental-strip-types --test tests/*.test.ts && pnpm build)
git diff --check
```

检查每次运行的实际测试数，过滤器匹配 0 项也可能返回成功。生命周期逐表计数可另跑 `run_scoped_cargo cargo test --locked --bin claude-pool -- configuration_lifecycle_counts_only_committed_resource_changes --nocapture --test-threads=1`。发布验收前执行 `node feature/tests/inventory-build-artifacts.mjs --gate`。负载脚本只接收绝对路径的冻结 `KIRO_RS_BINARY`，不搜索 target 或自动编译。保存日志时只归档测试名、结果、合成数据计数和计划，去除地址、凭据及本地路径。
