#!/bin/bash
set -euo pipefail
cd /Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor
source /tmp/platform-refactor-r9-cargo-env.sh
export CARGO_TARGET_DIR=/tmp/kiro-rs-rust-analyzer-target
cargo fmt --all
python3 - <<'PY'
from pathlib import Path
import hashlib,json
files=[*Path('src').rglob('*.rs'),Path('Cargo.toml'),Path('Cargo.lock')]
Path('/tmp/platform-refactor-g2-source-freeze.json').write_text(json.dumps({str(p):hashlib.sha256(p.read_bytes()).hexdigest() for p in files},indent=2))
PY
node scripts/ci/run-tests-with-known-failures.mjs -- --no-fail-fast --locked --bin claude-pool > /tmp/platform-refactor-g2-s2-full-default.log 2>&1
node scripts/ci/run-tests-with-known-failures.mjs -- --no-fail-fast --locked --bin claude-pool --no-default-features > /tmp/platform-refactor-g2-s2-full-nodefault.log 2>&1
export CLAUDE_POOL_TEST_REDIS_URL=redis://127.0.0.1:36379/14
node scripts/ci/run-timing-sensitive-tests.mjs > /tmp/platform-refactor-g2-timing.log 2>&1
node scripts/ci/check-clippy-baseline.mjs --update > /tmp/platform-refactor-g2-clippy.log 2>&1
cargo check --locked --bin claude-pool --no-default-features > /tmp/platform-refactor-g2-production-check.log 2>&1
cargo fmt --all -- --check > /tmp/platform-refactor-g2-fmt.log 2>&1
cargo build --locked --bin claude-pool > /tmp/platform-refactor-g2-build.log 2>&1
mkdir -p /tmp/platform-refactor-g2-candidate
install -m 755 /tmp/kiro-rs-rust-analyzer-target/debug/claude-pool /tmp/platform-refactor-g2-candidate/claude-pool
shasum -a 256 /tmp/platform-refactor-g2-candidate/claude-pool > /tmp/platform-refactor-g2-candidate/sha256.txt
python3 - <<'PY'
from pathlib import Path
import hashlib,json
old=json.loads(Path('/tmp/platform-refactor-g2-source-freeze.json').read_text())
drift=[p for p,h in old.items() if hashlib.sha256(Path(p).read_bytes()).hexdigest()!=h]
assert not drift,drift
Path('/tmp/platform-refactor-g2-source-freeze-result.json').write_text(json.dumps({'files':len(old),'drift':drift,'result':'PASS'},indent=2))
PY
