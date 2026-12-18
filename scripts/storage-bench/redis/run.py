"""在专用的本机 Redis 上交错运行基线和候选快照。Python 3.12+。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scoped_cargo import build_test

ROOT = Path(__file__).resolve().parents[3]
REV = "3ec5801f0ce06ec0119a6e2db30a717da1d593f3"
REDIS = Path("src/storage/redis")
PROBE = ROOT / REDIS / "snapshots/benchmark.rs"
CONTAINER = "gateway-redis-validation-bench-33029"
URL = "redis://127.0.0.1:33029/0"
CASES = ("before", "after")


def output(*cmd, cwd=ROOT, env=None):
    return subprocess.check_output(cmd, cwd=cwd, env=env, text=True, encoding="utf8")


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def instrument(path, legacy):
    folder = path / REDIS
    shutil.copyfile(PROBE, folder / "redis_bench.rs")
    with (folder / "mod.rs").open("a", encoding="utf8") as module:
        module.write("\n#[cfg(test)]\nstatic BENCH_DECODED: AtomicU64 = AtomicU64::new(0);\n")
    with (folder / "usage_cleanup_platform_tests.rs").open("a", encoding="utf8") as tests:
        tests.write(f'\nconst LEGACY: bool = {str(legacy).lower()};\n')
        tests.write('#[path = "redis_bench.rs"]\nmod redis_bench;\n')
    if legacy:
        code = folder / "usage.rs"
        anchor = "let Ok(record) = serde_json::from_str::<UsageRecord>(&value) else {"
    else:
        code = folder / "snapshots/query.rs"
        anchor = "records.push(decode_snapshot(row)?);"
    source = code.read_text(encoding="utf8")
    if source.count(anchor) != 1:
        raise RuntimeError(f"分页解码计数位置不唯一 {code.name}")
    counter = "crate::storage::redis::BENCH_DECODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);"
    code.write_text(source.replace(anchor, counter + "\n" + anchor), encoding="utf8")


def build(base, case, env, prepare=instrument, module=REDIS):
    legacy = case == "before"
    folder = base / case
    folder.mkdir()
    inputs = [".cargo", "Cargo.lock", "Cargo.toml", "src", "tests", "data", "scripts/migrations"]
    if legacy:
        archive = base / "base.tar"
        subprocess.run(["git", "archive", "-o", archive, REV, "--", *inputs], cwd=ROOT, check=True)
        with tarfile.open(archive) as tar:
            tar.extractall(folder, filter="data")
    else:
        for name in inputs:
            source = ROOT / name
            if source.is_dir():
                shutil.copytree(source, folder / name)
            else:
                shutil.copyfile(source, folder / name)
    shutil.copytree(ROOT / "ui/dist", folder / "ui/dist")
    fingerprint = hashlib.sha256()
    for source in sorted((folder / module).rglob("*")):
        if source.is_file() and source.name != "benchmark.rs":
            fingerprint.update(source.relative_to(folder).as_posix().encode())
            fingerprint.update(source.read_bytes().replace(b"\r\n", b"\n"))
    prepare(folder, legacy)
    print(f"开始编译 {case}", flush=True)
    copy = base / (case + "-test")
    build_test(folder, copy, env)
    print(f"编译完成 {case}", flush=True)
    return copy, {"module_sha256": fingerprint.hexdigest(), "exe_sha256": digest(copy)}


def check_redis():
    if output("docker", "port", CONTAINER, "6379/tcp").strip() != "127.0.0.1:33029":
        raise RuntimeError("指定的容器或端口与基准用例不一致")
    if output("docker", "exec", CONTAINER, "redis-cli", "DBSIZE").strip() != "0":
        raise RuntimeError("专用 Redis 有残留键，请检查容器")


def benchmark(exe, case, env, warmup):
    print(f"开始采样 {case} 预热={warmup}", flush=True)
    test_env = env.copy()
    if warmup:
        test_env["REDIS_BENCH_WARMUP"] = "1"
    text = output(exe, "redis_storage_comparison", "--ignored", "--nocapture", "--test-threads=1",
                  env=test_env)
    if f"INPUT legacy={str(case == 'before').lower()}" not in text or "1 passed" not in text:
        raise RuntimeError("未执行预期测试版本")
    check_redis()
    return text


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--target-dir", type=Path, help="scoped wrapper 的 target 根目录")
    args = parser.parse_args()
    if args.rounds <= 0:
        parser.error("至少运行一轮")
    args.out.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, CLAUDE_POOL_TEST_REDIS_URL=URL, CLAUDE_POOL_REQUIRE_STORAGE_TESTS="1",
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_INCREMENTAL="0", RUST_MIN_STACK="8388608")
    env.pop("REDIS_BENCH_WARMUP", None)
    env.pop("CLAUDE_POOL_TEST_POSTGRES_URL", None)
    if args.target_dir:
        env["KIRO_VALIDATION_TARGET_ROOT"] = str(args.target_dir.resolve())
    check_redis()
    metadata = {"base": REV, "rustc": output("rustc", "--version").strip(),
                "redis": output("docker", "exec", CONTAINER, "redis-server", "--version").strip(),
                "runner_sha256": digest(Path(__file__)), "probe_sha256": digest(PROBE),
                "rounds": args.rounds, "profile": "test debug=0 incremental=0 jobs=1 scoped"}
    with tempfile.TemporaryDirectory(prefix="redis-bench-") as name:
        builds = {}
        for case in CASES:
            builds[case], metadata[case] = build(Path(name), case, env)
        (args.out / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf8")
        for case in CASES:
            benchmark(builds[case], case, env, True)
        for i in range(args.rounds):
            for case in (CASES if i % 2 == 0 else CASES[::-1]):
                text = benchmark(builds[case], case, env, False)
                (args.out / f"{case}-{i+1}.log").write_text(text, encoding="utf8")
                print(text, flush=True)
        tests = output(builds["after"], "storage::redis::", "usage::key_limits::", "cooldown_reason_accepts_legacy_objects",
                       "--skip", "redis_storage_comparison", "--test-threads=1", env=env)
        if "test result: ok." not in tests or "test result: ok. 0 passed;" in tests:
            raise RuntimeError("未找到 Redis 回归用例")
        (args.out / "regression.log").write_text(tests, encoding="utf8")
        print(tests, flush=True)


if __name__ == "__main__":
    main()
