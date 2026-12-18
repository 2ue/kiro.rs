"""在专用小缓冲区实例测冷、热查询。由 PostgreSQL 的缓冲区视图验证冷态。"""
import argparse
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time

from run import PG, PROBE, REV, build, digest, output, prepare


def queries(legacy):
    target = "(data->>'accountId')::bigint" if legacy else "target_id"
    latency = "(data->>'firstTokenLatencyMs')::bigint" if legacy else "first_token_latency_ms"
    cost = "(data #>> '{accountBilling,rawCostUsd}')::double precision" if legacy else "b.raw_cost_usd"
    join = "" if legacy else "JOIN usage_billing b ON r.id=b.request_id"
    event = "detail->>'accountEvent'" if legacy else "account_event"
    yield "latency", f"""SELECT count(*), percentile_cont(0.95) WITHIN GROUP (ORDER BY {latency})
        FROM usage_records WHERE deleted_at IS NULL AND {target}=93"""
    yield "billing", f"SELECT count(*), sum({cost}) FROM usage_records r {join} WHERE deleted_at IS NULL"
    yield "audit", f"SELECT count(*) FROM admin_audit_logs WHERE {event}='reset'"
    for name, predicate in (("page", "platform='claude'"), ("exact", "model='model-1'"),
                            ("fuzzy", "model ILIKE '%del-1%'")):
        yield name, f"""SELECT id FROM usage_records WHERE deleted_at IS NULL AND {predicate}
            ORDER BY created_at DESC,id DESC LIMIT 20"""


def measure(container, case, reference):
    def sql(query):
        return output("docker", "exec", container, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
                      "-U", "postgres", "-c", query).strip()

    schema = sql("SELECT nspname FROM pg_namespace WHERE nspname LIKE 'claude_pool_test_%'")
    if not re.fullmatch("claude_pool_test_[0-9a-f]{32}", schema):
        raise ValueError("需要唯一的临时测试 schema")
    prefix = f"SET search_path TO {schema}; "
    sql("""CREATE EXTENSION pg_prewarm;
           CREATE EXTENSION pg_buffercache;
           CREATE UNLOGGED TABLE public.cache_fill AS
             SELECT i, repeat(md5(i::text),32) FROM generate_series(1,16384) i;
           CHECKPOINT""")
    count = f"""SELECT count(*) FROM pg_buffercache b JOIN pg_class c
          ON b.relfilenode=pg_relation_filenode(c.oid)
          WHERE b.reldatabase=(SELECT oid FROM pg_database WHERE datname=current_database())
          AND (c.relnamespace='{schema}'::regnamespace OR c.relnamespace='pg_toast'::regnamespace
               AND (c.oid IN (SELECT reltoastrelid FROM pg_class WHERE relnamespace='{schema}'::regnamespace)
               OR c.oid IN (SELECT indexrelid FROM pg_index WHERE indrelid IN
                   (SELECT reltoastrelid FROM pg_class WHERE relnamespace='{schema}'::regnamespace))))"""
    plans = {}
    for name, query in queries(case == "before"):
        for _ in range(8):
            sql("SELECT pg_prewarm('public.cache_fill')")
            if int(sql(count)) == 0:
                break
        else:
            raise RuntimeError(f"无法验证 {name} 冷态")
        sample = {"cached_test_blocks_before": 0}
        for state in ("cold", "warm"):
            plan = json.loads(sql(prefix + "EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) " + query))[0]
            sample[state] = plan
        result = json.loads(sql(prefix + f"SELECT jsonb_agg(to_jsonb(t)) FROM ({query}) t"))
        if result != reference[name]:
            raise RuntimeError(f"{case} {name} 返回值不一致")
        sample["result"] = result
        plans[name] = sample
        print(case, name, [sample[x]["Plan"]["Shared Read Blocks"] for x in ("cold", "warm")], flush=True)
    return plans


def sample(case, exe, env):
    password = secrets.token_hex(16)
    container = output("docker", "run", "--rm", "-d", "-p", "127.0.0.1::5432", "-e", "POSTGRES_PASSWORD",
                       "postgres:16-alpine", "-c", "shared_buffers=4MB",
                       env=dict(os.environ, POSTGRES_PASSWORD=password)).strip()
    try:
        port = output("docker", "port", container, "5432/tcp").strip().split(":")[-1]
        for _ in range(60):
            if subprocess.run(["docker", "exec", container, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                              stdout=subprocess.DEVNULL).returncode == 0:
                break
            time.sleep(0.5)
        env = dict(env, CLAUDE_POOL_TEST_POSTGRES_URL=f"postgres://postgres:{password}@127.0.0.1:{port}/postgres")
        with subprocess.Popen([exe, "pg_storage_comparison", "--ignored", "--nocapture", "--test-threads=1"],
                              env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, encoding="utf8") as process:
            reference, plans = {}, {}
            try:
                for line in process.stdout:
                    if line.startswith("RESULT "):
                        _, name, value = line.split(" ", 2)
                        reference[name] = json.loads(value)
                    if line.startswith("BEGIN replay"):
                        plans = measure(container, case, reference)
                    if line.startswith(("BEGIN ", "END ")):
                        process.stdin.write("\n")
                        process.stdin.flush()
            finally:
                process.stdin.close()
            if process.wait() or len(plans) != 6:
                raise RuntimeError("缓存探针未完整运行")
            return plans
    finally:
        output("docker", "stop", container)


def compare_cache(out, builds, env):
    out.mkdir(parents=True, exist_ok=True)
    summary = {"base": REV, "probe_sha256": digest(PROBE), "cache_sha256": digest(Path(__file__)),
               "shared_buffers": "4MB"}
    results = {}
    for case, exe in builds.items():
        results[case] = sample(case, exe, env)
        summary[case] = digest(exe)
        (out / f"{case}.json").write_text(json.dumps(results[case], indent=2) + "\n", encoding="utf8")
    for name in results["before"]:
        if results["before"][name]["result"] != results["after"][name]["result"]:
            raise RuntimeError(f"{name} 结果不相等")
    (out / "metadata.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--target-dir", type=Path, required=True)
    args = parser.parse_args()
    env = dict(os.environ, KIRO_VALIDATION_TARGET_ROOT=str(args.target_dir.resolve()), CARGO_PROFILE_TEST_DEBUG="0",
               CARGO_INCREMENTAL="0", CLAUDE_POOL_REQUIRE_STORAGE_TESTS="1", RUST_MIN_STACK="16777216")
    env.pop("CLAUDE_POOL_TEST_REDIS_URL", None)
    with tempfile.TemporaryDirectory(prefix="pg-cache-") as folder:
        builds = {case: build(Path(folder), case, env, prepare, PG)[0] for case in ("before", "after")}
        compare_cache(args.out, builds, env)
