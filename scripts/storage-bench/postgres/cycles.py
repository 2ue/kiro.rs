"""只在临时依赖副本计数 PostgreSQL ReadyForQuery，同步点和 TCP 包分别记录。"""
import argparse
import json
import os
from pathlib import Path
import shutil
import tempfile

from run import PG, PROBE, REV, build, compare, digest, output, prepare
from scoped_cargo import metadata as cargo_metadata


def inject(path, anchor, replacement):
    source = path.read_text(encoding="utf8")
    if source.count(anchor) != 1:
        raise ValueError(f"插桩位置不唯一 {path.name}")
    path.write_text(source.replace(anchor, replacement), encoding="utf8")


def instrument(root, legacy):
    prepare(root, legacy)
    crate = root.parent / "sqlx-postgres"
    if legacy:
        metadata = cargo_metadata(root)
        [package] = [pkg for pkg in metadata["packages"] if pkg["name"] == "sqlx-postgres"]
        shutil.copytree(Path(package["manifest_path"]).parent, crate)
        with (crate / "src/lib.rs").open("a", encoding="utf8") as source:
            source.write("\npub static READY: [std::sync::atomic::AtomicU64; 3] = "
                         "[const {std::sync::atomic::AtomicU64::new(0)}; 3];\n")
        anchor = "Ok(ControlFlow::Break(ReceivedMessage { format, contents }))"
        inject(crate / "src/connection/stream.rs", anchor, """
                if matches!(format, BackendMessageFormat::ReadyForQuery) {
                    let index = match contents.first() { Some(b'I') => 0, Some(b'T') => 1, _ => 2 };
                    crate::READY[index].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                """ + anchor)
    config = root / ".cargo/config.toml"
    inject(config, "[build]", f'paths = [{json.dumps(str(crate))}]\n[build]')
    probe = root / PG / "pg_bench.rs"
    anchor = "let mut times = Vec::with_capacity(n);"
    inject(probe, anchor, """for counter in &sqlx::postgres::READY {
            counter.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        """ + anchor)
    anchor = 'println!("END {name}");'
    inject(probe, anchor, """let [idle, active, failed] = sqlx::postgres::READY.each_ref()
            .map(|counter|counter.load(std::sync::atomic::Ordering::Relaxed));
        println!("CYCLES {name} idle={idle} transaction={active} failed={failed}");
        // Concurrent cleanup rolls back and retries on lock timeout.
        assert!(idle > 0 && (name == "queue_with_cleanup" || failed == 0));
        """ + anchor)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(exist_ok=True, parents=True)
    env = dict(os.environ, KIRO_VALIDATION_TARGET_ROOT=str(args.target_dir.resolve()), CARGO_PROFILE_TEST_DEBUG="0",
               CARGO_INCREMENTAL="0", CLAUDE_POOL_REQUIRE_STORAGE_TESTS="1", RUST_MIN_STACK="16777216")
    env.pop("CLAUDE_POOL_TEST_REDIS_URL", None)
    metadata = dict(base=REV, probe_sha256=digest(PROBE), runner_sha256=digest(Path(__file__)),
                    rustc=output("rustc", "--version").strip(), rounds=1)
    with tempfile.TemporaryDirectory(prefix="pg-cycles-") as name:
        builds = {}
        for case in ("before", "after"):
            builds[case], metadata[case] = build(Path(name), case, env, instrument, PG)
        compare(out, builds, metadata, env)


if __name__ == "__main__":
    main()
