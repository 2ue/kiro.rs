#!/bin/bash
set -euo pipefail
cd /Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor
source target/platform-refactor-validation/cargo-env.sh
g7_root="$PWD/target/platform-refactor-validation/g7"
while kill -0 53570 2>/dev/null; do sleep 5; done
while [ ! -f "$g7_root/heartbeat-eof-bom-source-freeze.json" ]; do sleep 5; done
if [ -f "$g7_root/full-default-final.log" ]; then
    mv "$g7_root/full-default-final.log" "$g7_root/full-default-before-eof-fix.log"
fi
python3 - "$g7_root/source-hashes-final.json" <<'PY'
from pathlib import Path
import hashlib,json,sys
paths=sorted({*Path('src').rglob('*.rs'),*Path('src').rglob('*.sql'),*Path('migrations').rglob('*.sql'),Path('Cargo.toml'),Path('Cargo.lock')})
Path(sys.argv[1]).write_text(json.dumps({str(p):hashlib.sha256(p.read_bytes()).hexdigest() for p in paths},indent=2)+'\n')
PY
date -u +%FT%TZ > "$g7_root/final-local-gates.started"
cargo fmt --all -- --check > "$g7_root/fmt-final.log" 2>&1
node scripts/ci/check-clippy-baseline.mjs > "$g7_root/clippy-final.log" 2>&1
cargo check --locked --bin claude-pool --no-default-features > "$g7_root/check-no-default-final.log" 2>&1
cargo build --locked --bin claude-pool > "$g7_root/build-final.log" 2>&1
mkdir -p "$g7_root/candidate"
install -m 755 "$CARGO_TARGET_DIR/debug/claude-pool" "$g7_root/candidate/claude-pool"
shasum -a 256 "$g7_root/candidate/claude-pool" > "$g7_root/candidate/sha256.txt"
date -u +%FT%TZ > "$g7_root/candidate/READY"
cargo test --locked --bin claude-pool dispatch::capacity::deadline_tests:: -- --test-threads=1 > "$g7_root/capacity-deadline-final.log" 2>&1
cargo test --locked --bin claude-pool gemini -- --test-threads=1 > "$g7_root/gemini-final-targeted.log" 2>&1
cargo test --locked --bin claude-pool dispatch::tests::failover::account_dispatch_uses_shared_request_deadline_before_pool_timeout -- --exact --test-threads=1 > "$g7_root/deadline-final-recheck.log" 2>&1
cargo test --locked --bin claude-pool dispatch::tests::failover::account_not_found_invalid_model_uses_default_cross_pool_retry_status_codes -- --exact --test-threads=1 > "$g7_root/model-retry-final-recheck.log" 2>&1
cargo test --locked --bin claude-pool storage::postgres::schema::platform_migration_tests::platform_column_migration_preserves_legacy_rows_json_and_rejects_unknown_accounts -- --exact --test-threads=1 > "$g7_root/platform-migration-final-recheck.log" 2>&1
cargo test --locked --bin claude-pool storage::postgres::tests::postgres_startup_migration_repairs_usage_dashboard_upgrade_columns -- --exact --test-threads=1 > "$g7_root/dashboard-migration-final-recheck.log" 2>&1
node scripts/ci/run-tests-with-known-failures.mjs -- --no-fail-fast --locked --bin claude-pool > "$g7_root/full-default-final.log" 2>&1
node scripts/ci/run-timing-sensitive-tests.mjs > "$g7_root/timing-final.log" 2>&1
node scripts/ci/run-tests-with-known-failures.mjs -- --no-fail-fast --locked --bin claude-pool --no-default-features > "$g7_root/full-no-default-final.log" 2>&1
node scripts/ci/check-module-deps.mjs --enforce > "$g7_root/module-deps-final.log" 2>&1
node scripts/ci/check-protocol-literals.mjs --enforce > "$g7_root/protocol-literals-final.log" 2>&1
git diff --check > "$g7_root/diff-final.log" 2>&1
python3 - "$g7_root/source-hashes-final.json" <<'PY'
from pathlib import Path
import hashlib,json,sys
expected=json.loads(Path(sys.argv[1]).read_text())
assert all(hashlib.sha256(Path(p).read_bytes()).hexdigest()==sha for p,sha in expected.items()),'Final source drift'
print('final source freeze matches')
PY
date -u +%FT%TZ > "$g7_root/final-local-gates.PASS"
