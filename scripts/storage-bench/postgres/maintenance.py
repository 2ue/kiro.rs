"""在临时 PostgreSQL 上演练旧库升级、重复维护和切换前备份恢复。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time

from run import REV, digest, output

SEED = """
INSERT INTO runtime_config(id,config,version)
VALUES ('default', $cfg$CONFIG_FIXTURE$cfg$::jsonb, 7),
       ('account_redis_coordination_epoch', '{"redisRunId":"synthetic","coordinationEpoch":"epoch"}',3);
INSERT INTO route_scenarios(name,content)
SELECT 'example',jsonb_build_object('routes',config->'routes','externalAccounts','[]'::jsonb)
FROM runtime_config WHERE id='default';
INSERT INTO accounts(name,base_url,api_key) VALUES ('fixture','https://fixture.invalid','fixture-only');
INSERT INTO admin_audit_logs(actor,action,object_type,success,detail)
SELECT 'fixture','reset','account',true,'{"accountEvent":"reset","platform":"claude"}'
FROM generate_series(1,3);
INSERT INTO usage_records(platform,id,created_at,endpoint,stream,model,status,usage_source,
    total_input_tokens,compat_input_tokens,billable_input_tokens,output_tokens,cache_read_input_tokens,
    cache_creation_input_tokens,cache_creation_5m_input_tokens,cache_creation_1h_input_tokens,
    duration_ms,data)
SELECT 'claude','old-'||i,'2026-01-03T00:00:00Z','/claude/v1/messages',false,'test-model',
    'success','upstream_metadata',100,100,100,10,0,0,0,0,90,
    jsonb_build_object('id','old-'||i,'platform','claude','createdAt','2026-01-03T00:00:00Z',
        'endpoint','/claude/v1/messages','stream',false,'model','test-model','status','success',
        'usageSource','upstream_metadata','totalInputTokens',100,'compatInputTokens',100,
        'billableInputTokens',100,'outputTokens',10,'cacheReadInputTokens',0,'cacheCreationInputTokens',0,
        'cacheCreation5mInputTokens',0,'cacheCreation1hInputTokens',0,'durationMs',90,'simulated',false,
        'credentialId',17,'accountId',93,'firstTokenLatencyMs',24,
        'externalAttempts','[{"attempt":1,"poolId":93,"poolName":"fixture","action":"success","durationMs":90}]'::jsonb)
FROM generate_series(1,3) i;
INSERT INTO usage_rollup_totals(dimension,dimension_key,requests) VALUES ('global','all',3)
ON CONFLICT (dimension,dimension_key) DO UPDATE SET requests=3;
"""
LEGACY = """
SELECT (SELECT version FROM runtime_config WHERE id='default' AND config IS NOT NULL),
    (SELECT count(*) FROM route_scenarios WHERE jsonb_array_length(content->'routes')=4),
    (SELECT count(*) FROM accounts WHERE api_key='fixture-only'),
    (SELECT count(*) FROM usage_records WHERE data IS NOT NULL),
    (SELECT count(*) FROM admin_audit_logs WHERE detail->>'accountEvent'='reset'),
    (SELECT requests FROM usage_rollup_totals WHERE dimension='global' AND dimension_key='all');
"""
MIGRATED = """
SELECT (SELECT count(*) FROM runtime_config WHERE id='default' AND config IS NULL AND version>7),
    (SELECT count(*) FROM routes WHERE set_id=1),
    (SELECT count(*) FROM routes r JOIN route_sets s USING(set_id) WHERE s.kind='scenario'),
    (SELECT count(*) FROM target_credentials WHERE secret_value='fixture-only'),
    (SELECT count(*) FROM accounts WHERE api_key=''),
    (SELECT count(*) FROM coordination_epochs WHERE coordination_epoch='epoch'),
    (SELECT count(*) FROM usage_records WHERE structured_version=1 AND data IS NULL AND credential_id=17
        AND target_id=93 AND first_token_latency_ms=24 AND detail_digest IS NOT NULL),
    (SELECT count(*) FROM usage_attempts WHERE target_id=93),
    (SELECT count(*) FROM admin_audit_logs WHERE structured_version=1 AND account_event='reset'),
    (SELECT requests FROM usage_rollup_totals WHERE dimension='global' AND dimension_key='all');
"""


def exercise(container, before, after, secret, cwd):
    port = output("docker", "port", container, "5432/tcp").strip().split(":")[-1]
    url = f"postgres://postgres:{secret}@127.0.0.1:{port}/"
    env = {k: v for k, v in os.environ.items() if not k.startswith("CLAUDE_POOL_")}
    env["RUST_LOG"] = "error"

    def docker(*cmd, data=None):
        return subprocess.check_output(["docker", "exec", "-i", container, *cmd], input=data)

    def sql(statement, db="postgres"):
        return docker("psql", "-XqAt", "-U", "postgres", "-d", db, "-v", "ON_ERROR_STOP=1",
                      data=statement.encode()).decode().strip()

    def check(name, observed, expected):
        if observed != expected:
            raise ValueError(f"{name} expected={expected} actual={observed}")
        print(f"{name} {observed}", flush=True)

    def cli(exe, action, db="postgres", expected=None):
        params = [] if expected is None else ["--batch-size", "2"]
        result = subprocess.run([exe, "--config", "local.json", "maintenance", action, *params],
                                cwd=cwd, env=dict(env, CLAUDE_POOL_POSTGRES_URL=url + db),
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if result.returncode:
            raise RuntimeError(result.stdout.replace(secret, "***")[-1200:])
        if expected is not None:
            check(action, result.stdout.strip().split()[-1], f"records={expected}")
        else:
            print(f"{action} ok", flush=True)

    cli(before, "migrate")
    snapshot = json.loads(output("git", "show", f"{REV}:tests/refactor_snapshots/config_default.json"))
    fixture = json.dumps({"routes": snapshot["routes"]})
    sql(SEED.replace("CONFIG_FIXTURE", fixture))
    check("legacy", sql(LEGACY), "7|1|1|3|3|3")
    backup = docker("pg_dump", "-Fc", "-U", "postgres", "postgres")
    print("backup_bytes", len(backup), "sha256", hashlib.sha256(backup).hexdigest())
    cli(after, "migrate")
    cli(after, "usage-indexes")
    check("pending", sql("SELECT count(*) FROM usage_records WHERE structured_version=0"), "3")
    for count in (3, 0):
        cli(after, "usage-structured-backfill", expected=count)
        cli(after, "audit-structured-backfill", expected=count)
        check("migrated", sql(MIGRATED), "1|4|4|1|1|1|3|3|3|3")
        cli(after, "migrate")
    sql("CREATE DATABASE restored")
    docker("pg_restore", "--exit-on-error", "-U", "postgres", "-d", "restored", data=backup)
    check("restored", sql(LEGACY, "restored"), "7|1|1|3|3|3")
    cli(before, "migrate", "restored")
    check("reopened", sql(LEGACY, "restored"), "7|1|1|3|3|3")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before-bin", required=True, type=Path)
    parser.add_argument("--after-bin", required=True, type=Path)
    args = parser.parse_args()
    before, after = args.before_bin.resolve(), args.after_bin.resolve()
    print("base", REV, "before", digest(before), "after", digest(after), flush=True)
    secret = secrets.token_hex(16)
    container = output("docker", "run", "--rm", "-d", "-p", "127.0.0.1::5432", "-e",
                       "POSTGRES_PASSWORD", "postgres:16-alpine",
                       env=dict(os.environ, POSTGRES_PASSWORD=secret)).strip()
    try:
        for _ in range(60):
            if subprocess.run(["docker", "exec", container, "pg_isready", "-h", "127.0.0.1",
                               "-U", "postgres"], stdout=subprocess.DEVNULL).returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise TimeoutError("PostgreSQL 未就绪")
        with tempfile.TemporaryDirectory(prefix="storage-maintenance-") as cwd:
            exercise(container, before, after, secret, cwd)
        print("maintenance ok")
    finally:
        output("docker", "stop", container)


if __name__ == "__main__":
    main()
