"""基线和当前工作树使用相同的独立 PostgreSQL 16 实例。"""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
import importlib.util
spec = importlib.util.spec_from_file_location("bench_build", HERE.parent / "redis" / "run.py")
common = importlib.util.module_from_spec(spec)
spec.loader.exec_module(common)
REV, build, digest, output = common.REV, common.build, common.digest, common.output

PG = Path("src/storage/postgres")
PROBE = HERE / "probe.rs"


def prepare(root, legacy):
    code = PROBE.read_text(encoding="utf8")
    setter = "route.retry_max_attempts = Some((1 + i % 2) as u32);"
    save = "runtime.update_routes(old, routes).unwrap();"
    if legacy:
        code = code.replace("const LEGACY: bool = false;", "const LEGACY: bool = true;")
        setter = "unreachable!();"
        save = "runtime.update(|config|config.routes=routes).unwrap();"
    code += f"""
fn set_retry(route:&mut RouteConfig,i:usize){{ {setter} }}
fn save(runtime:&RuntimeConfigStore,old:&Arc<Config>,routes:crate::config::RoutesConfig){{ {save} }}
"""
    (root / PG / "pg_bench.rs").write_text(code, encoding="utf8")
    with (root / PG / "mod.rs").open("a", encoding="utf8") as f:
        f.write("\n#[cfg(test)]\npub(crate) static ROUTE_COMPILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);\n")
    with (root / PG / "usage_platform_tests.rs").open("a", encoding="utf8") as f:
        f.write('\n#[path="pg_bench.rs"]\nmod pg_bench;\n')
    routes = root / "src/config/routes.rs"
    text = routes.read_text(encoding="utf8")
    anchor = "let cache_policy =\n                    resolve_cache_policy_for_route("
    if text.count(anchor) != 1:
        raise ValueError("路由编译计数位置不唯一")
    count = "crate::storage::postgres::ROUTE_COMPILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);\n"
    routes.write_text(text.replace(anchor, count + anchor), encoding="utf8")


def lock_waits(container):
    lines = subprocess.check_output(["docker", "logs", container], stderr=subprocess.STDOUT, text=True)
    return sum("still waiting" in line for line in lines.splitlines())


def run(container, exe, dest, env):
    def net():
        lines = output("docker", "exec", container, "cat", "/proc/net/dev", "/proc/net/snmp").splitlines()
        parts = next(line.split() for line in lines if "eth0:" in line)
        names, values = [line.split() for line in lines if line.startswith("Tcp:")]
        tcp = dict(zip(names, values))
        return int(parts[1]), int(parts[9]), int(tcp["InSegs"]), int(tcp["OutSegs"])

    def stats():
        return list(map(int, output("docker", "exec", container, "psql", "-U", "postgres", "-Atc",
                    "select coalesce(sum(calls),0),coalesce(sum(wal_bytes),0),coalesce(sum(shared_blks_read),0),"
                    "coalesce(sum(temp_blks_written),0) from pg_stat_statements "
                    "where query not like '%pg_stat_statements%'").strip().split("|")))

    command = [exe, "pg_storage_comparison", "--nocapture", "--ignored", "--test-threads=1"]
    with dest.open("w", encoding="utf8") as log, subprocess.Popen(
        command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf8"
    ) as process:
        passed = False
        for line in process.stdout:
            log.write(line)
            log.flush()
            if line.startswith(("BEGIN ", "END ")):
                ticks = Path(f"/proc/{process.pid}/stat").read_text().rsplit(")", 1)[1].split()
                cpu = (int(ticks[11])+int(ticks[12])) * 1_000_000 // os.sysconf("SC_CLK_TCK")
                incoming, outgoing, received, sent = net()
                sample = (incoming, outgoing, *stats(), cpu, received, sent, lock_waits(container))
                if line.startswith("BEGIN "):
                    start = sample
                else:
                    values = [end - begin for begin,end in zip(start,sample)]
                    name = line.split()[1]
                    print("WIRE", name, *values[:7], file=log)
                    print("TCP", name, *values[7:9], file=log)
                    print("LOCK", name, values[9], file=log)
                process.stdin.write("\n")
                process.stdin.flush()
            if line.startswith("METRIC "):
                print(line.rstrip(), flush=True)
            passed |= "1 passed;" in line
        if process.wait() or not passed:
            raise RuntimeError(f"基准测试失败，详见 {dest}")
        print("FINISH", net(), stats(), file=log)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=2)
    args = parser.parse_args()
    if args.rounds <= 0:
        parser.error("至少运行一轮")
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ, KIRO_VALIDATION_TARGET_ROOT=str(args.target_dir.resolve()), CARGO_PROFILE_TEST_DEBUG="0",
               CARGO_INCREMENTAL="0", CLAUDE_POOL_REQUIRE_STORAGE_TESTS="1", RUST_MIN_STACK="16777216")
    env.pop("CLAUDE_POOL_TEST_REDIS_URL", None)
    metadata = dict(base=REV, probe_sha256=digest(PROBE), runner_sha256=digest(Path(__file__)),
                    rustc=output("rustc", "--version").strip(), rounds=args.rounds)
    with tempfile.TemporaryDirectory(prefix="pg-comparison-") as name:
        builds = {}
        for case in ("before", "after"):
            builds[case], metadata[case] = build(Path(name), case, env, prepare, PG)
        compare(out, builds, metadata, env)


def compare(out, builds, metadata, env):
    (out / "metadata.json").write_text(json.dumps(metadata,indent=2)+"\n", encoding="utf8")
    password = secrets.token_hex(16)
    container = output("docker", "run", "--rm", "-d", "-p", "127.0.0.1::5432", "-e",
                       "POSTGRES_PASSWORD", "postgres:16-alpine", "-c", "shared_preload_libraries=pg_stat_statements",
                       "-c", "log_lock_waits=on", "-c", "deadlock_timeout=5ms",
                       env=dict(os.environ,POSTGRES_PASSWORD=password)).strip()
    try:
        port = output("docker", "port", container, "5432/tcp").strip().split(":")[-1]
        env["CLAUDE_POOL_TEST_POSTGRES_URL"] = f"postgres://postgres:{password}@127.0.0.1:{port}/postgres"
        for _ in range(60):
            if subprocess.run(["docker","exec",container,"pg_isready","-h","127.0.0.1","-U","postgres"],
                              stdout=subprocess.DEVNULL).returncode == 0:
                break
            time.sleep(0.5)
        output("docker","exec",container,"psql","-U","postgres","-c","CREATE EXTENSION pg_stat_statements")
        metadata["postgres"] = output("docker", "exec", container, "postgres", "--version").strip()
        (out / "metadata.json").write_text(json.dumps(metadata, indent=2)+"\n", encoding="utf8")
        for i in range(metadata["rounds"]):
            for case in (("before","after") if i%2==0 else ("after","before")):
                print(f"开始 {case} {i+1}",flush=True)
                run(container, builds[case], out / f"{case}-{i+1}.log",env)
        for i in range(1, metadata["rounds"] + 1):
            def results(case):
                return {line.split()[1]: json.loads(line.split(" ", 2)[2])
                        for line in (out / f"{case}-{i}.log").read_text().splitlines()
                        if line.startswith("RESULT ")}
            before, after = results("before"), results("after")
            if len(before) != 6 or before != after:
                raise RuntimeError(f"第 {i} 轮查询结果不一致")
        (out / "locks.log").write_text(f"waits_over_5ms={lock_waits(container)}\n", encoding="utf8")
    finally:
        output("docker","stop",container)


if __name__ == "__main__":
    main()
