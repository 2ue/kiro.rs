#!/usr/bin/env python3
"""Build a full R5 synthetic DB and validate the official R6 maintenance command."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import threading
import time

ROOT = Path('/tmp/platform-refactor-r6-full-copy')
WORKTREE = Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor')
CONTAINER = 'platform-refactor-test-pg'
BASE_DB = 'claude_pool_test'
ROLE = 'claude_pool'
R5 = 'c0f1d437'
CANDIDATE_SHA256 = '41c558467c644ba06f79fa917fbfd2799d096202afc64032a59655e284801ac0'
SCHEMA_PATH = 'src/storage/postgres/schema.rs'
STAMP = '2026-11-30T12:34:56.123456Z'
MARKER_STAMP = '2026-11-29T01:02:03.123456Z'
MIGRATIONS = [
    ('usage-cleanup-batch-size-limit-v1', 'USAGE_CLEANUP_BATCH_SIZE_LIMIT_SQL'),
    ('usage-cleanup-batch-size-limit-v2', 'USAGE_CLEANUP_BATCH_SIZE_LIMIT_V2_SQL'),
    ('usage-cleanup-semantics-v2', 'USAGE_CLEANUP_SEMANTICS_SQL'),
    ('account-default-model-mapping-passthrough-v1', 'ACCOUNT_DEFAULT_MODEL_MAPPING_PASSTHROUGH_SQL'),
]
ACTIVE_EVIDENCE = None


def sha(data):
    return hashlib.sha256(data.encode() if isinstance(data, str) else data).hexdigest()


def write(path, value):
    data = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, indent=2) + '\n'
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, 'w') as stream:
        os.fchmod(stream.fileno(), 0o600)
        stream.write(data)


def literal(value):
    if value is None:
        return 'NULL'
    if isinstance(value, bool):
        return 'true' if value else 'false'
    if isinstance(value, (int, float)):
        return str(value)
    if isinstance(value, (dict, list)):
        return literal(json.dumps(value, ensure_ascii=False)) + '::jsonb'
    return "'" + value.replace("'", "''") + "'"


def insert(table, record):
    assert re.fullmatch('[a-z_]+', table)
    assert all(re.fullmatch('[a-z_][a-z0-9_]*', key) for key in record)
    return f"INSERT INTO {table} ({', '.join(record)}) VALUES ({', '.join(literal(value) for value in record.values())});\n"


def git_show(path):
    result = subprocess.run(['git', 'show', f'{R5}:{path}'], cwd=WORKTREE,
                            capture_output=True, check=True)
    return result.stdout.decode()


def constants(source):
    return dict(re.findall(r'pub\(super\) const ([A-Z0-9_]+): &str = r#"(.*?)"#;', source, re.S))


def prepare():
    source = git_show(SCHEMA_PATH)
    sqls = constants(source)
    current = constants((WORKTREE / SCHEMA_PATH).read_text())
    assert 'platform' not in sqls['SCHEMA_SQL']
    assert all(sqls[name] == current[name] for _, name in MIGRATIONS)
    indexes_section = source.split('const USAGE_INDEX_DEFINITIONS:', 1)[1].split('impl PostgresStore', 1)[0]
    indexes = re.findall(r'\bsql: "([^"\n]+)"', indexes_section)
    tables = ['schema_migrations'] + re.findall(r'CREATE TABLE IF NOT EXISTS ([a-z_]+)', sqls['SCHEMA_SQL'])
    assert indexes and all(statement.startswith('CREATE INDEX IF NOT EXISTS') for statement in indexes)
    schema = ('\\set ON_ERROR_STOP on\nBEGIN;\nSET LOCAL timezone=\'UTC\';\n' +
              'CREATE TABLE schema_migrations(version TEXT PRIMARY KEY, checksum TEXT NOT NULL, applied_at TIMESTAMPTZ NOT NULL DEFAULT now());\n' +
              sqls['SCHEMA_SQL'] + '\n' + ';\n'.join(indexes) + ';\n')
    for version, name in MIGRATIONS:
        schema += sqls[name] + '\n' + insert('schema_migrations', {
            'version': version, 'checksum': sha(sqls[name]), 'applied_at': MARKER_STAMP})
    overview = 'usage-overview-totals-backfill-v1'
    schema += insert('schema_migrations', {'version': overview, 'checksum': sha(overview), 'applied_at': MARKER_STAMP})
    schema += insert('schema_migrations', {'version': 'inline-schema', 'checksum': sha(sqls['SCHEMA_SQL']), 'applied_at': MARKER_STAMP})
    schema += 'COMMIT;\n'
    fixture = fixture_sql()
    write(ROOT / 'r5-schema.sql', schema)
    write(ROOT / 'fixture.sql', fixture)
    write(ROOT / 'r5-schema.rs', source)
    write(ROOT / 'source-manifest.json', {
        'provenance': 'R5 full schema from tracked commit with synthetic data; no production copy',
        'baseline_commit': R5, 'source_path': SCHEMA_PATH, 'source_sha256': sha(source),
        'schema_sql_sha256': sha(sqls['SCHEMA_SQL']), 'current_schema_sql_sha256': sha(current['SCHEMA_SQL']),
        'r5_index_count': len(indexes), 'r5_indexes': indexes,
        'r5_tables': tables, 'r5_table_count': len(tables),
        'old_sql_checksums': {name: sha(sql) for name, sql in sqls.items()},
        'old_markers': {version: sha(sqls[name]) for version, name in MIGRATIONS} |
            {overview: sha(overview), 'inline-schema': sha(sqls['SCHEMA_SQL'])},
        'platform_marker_checksum': sha(current['PLATFORM_COLUMNS_V1_SQL']),
        'generated_sql_sha256': {'r5-schema.sql': sha(schema), 'fixture.sql': sha(fixture)},
        'optional_migrations': 'none; only default startup migrations and the overview backfill marker are restored',
    })
    print('已生成完整 R5 schema、索引、真实旧 checksum marker 与合成数据 SQL；尚未连接数据库。')


def fixture_sql():
    statements = ['\\set ON_ERROR_STOP on\nBEGIN;\nSET LOCAL timezone=\'UTC\';\n']
    for index in range(1, 7):
        item = dict(name=f'r6-synthetic-account-{index}', base_url='https://fixture.invalid/api',
                    api_key=f'synthetic-key-{index}', revision=index + 10,
                    enabled=index != 2, priority=index * 10, cost_multiplier=0.25 * index,
                    raw_usage_source=['legacy_max', 'upstream_last', 'upstream_last_max_cost'][(index - 1) % 3],
                    model_filter_mode='denylist' if index % 2 == 0 else 'allowlist',
                    model_mapping_mode='processed_mapping' if index == 3 else 'passthrough_mapping',
                    normalize_model_version_dots=index == 4,
                    supported_models=['claude-fixture', 'unknown-fixture'],
                    model_mapping_rules=[] if index != 5 else [{'from': 'fixture-in', 'to': 'fixture-out'}],
                    route_rules=[], route_mode='allow_all',
                    notes='合成备注\n空串和 Unicode\t\\保留',
                    proxy_url=None if index % 2 else 'http://fixture.invalid:9999',
                    header_overrides={'x-fixture': 'value', 'blank': ''},
                    overrides={'requestTimeoutSecs': 120, 'usageProjectionCostFloorEnabled': False} if index % 2 else {},
                    auto_disabled=index == 5, auto_disabled_reason='fixture' if index == 5 else None,
                    auto_disabled_at=STAMP if index == 5 else None,
                    created_at=STAMP, updated_at=STAMP, deleted_at=STAMP if index == 6 else None)
        statements.append(insert('accounts', item))
    statements.append("UPDATE accounts SET tags = ARRAY['fixture','中文'];\n")
    for index in range(1, 13):
        status = 'error' if index % 3 == 0 else 'success'
        usage = dict(id=f'fixture-usage-{index:03d}', createdAt=STAMP,
                     endpoint='/cc/v1/messages' if index % 2 else '/v1/messages',
                     stream=index % 2 == 0, model='claude-fixture', status=status,
                     usageSource='upstream', totalInputTokens=index * 100,
                     compatInputTokens=index * 101, billableInputTokens=index * 90,
                     outputTokens=index * 3, cacheReadInputTokens=index * 7,
                     cacheCreationInputTokens=index * 2, cacheCreation5mInputTokens=index,
                     cacheCreation1hInputTokens=index, estimatedCostUsd=0.001 * index,
                     originalCostUsd=0.002 * index, pricingAvailable=index % 4 != 0,
                     durationMs=index * 100, simulated=index == 8, externalAttempts=[],
                     accountId=index % 6 + 1, accountName=f'r6-synthetic-account-{index % 6 + 1}',
                     conversationId='' if index == 1 else f'fixture-conversation-{index}',
                     fixtureNested={'line': '一\n二\t\\', 'empty': '', 'null': None, 'array': [0, False, '']})
        if index % 4 == 0:
            usage['platform'] = 'claude'
        if index == 11:
            usage['platform'] = 'legacy-json-value-retained'
        if index == 12:
            usage['platform'] = None
        if index % 2:
            usage['accountCostUsd'] = index * 0.0007
        if status == 'error':
            usage.update(errorType='fixture_upstream', errorMessage='合成错误\n保留', errorStatusCode=429)
        item = dict(id=usage['id'], created_at=STAMP, endpoint=usage['endpoint'], stream=usage['stream'],
                    model=usage['model'], conversation_id=usage['conversationId'], account_id=usage['accountId'],
                    account_label=usage['accountName'], status=status, usage_source='upstream',
                    total_input_tokens=index * 100, compat_input_tokens=index * 101,
                    billable_input_tokens=index * 90, output_tokens=index * 3,
                    cache_read_input_tokens=index * 7, cache_creation_input_tokens=index * 2,
                    cache_creation_5m_input_tokens=index, cache_creation_1h_input_tokens=index,
                    estimated_cost_usd=0.001 * index, original_cost_usd=0.002 * index,
                    account_cost_usd=0.0007 * index, pricing_available=index % 4 != 0,
                    pricing_model=None if index % 4 == 0 else 'claude-fixture', duration_ms=index * 100,
                    simulated=index == 8, data=usage, rollup_active=index != 10,
                    deleted_at=STAMP if index == 9 else None, updated_at=STAMP,
                    error_type='fixture_upstream' if status == 'error' else None,
                    error_message='合成错误\n保留' if status == 'error' else None)
        statements.append(insert('usage_records', item))
    routes = [{'id': index + 1, 'prefix': prefix, 'name': prefix or 'root', 'enabled': True}
              for index, prefix in enumerate(['', '/cc', '/ha', '/na'])]
    config = {'runtimeConfigMigrationVersion': 2, 'apiKey': 'fixture-admin-key', 'routes': routes}
    statements.append(insert('runtime_config', {'id': 'default', 'config': config, 'version': 17, 'updated_at': STAMP}))
    statements.append(insert('runtime_config', {'id': 'fixture-history', 'config': {'legacy': True}, 'version': 3, 'updated_at': STAMP}))
    for dimension, key, requests in [('global', 'all', 50), ('account', '1', 17), ('model', 'claude-fixture', 50), ('endpoint', '/cc/v1/messages', 25), ('pool', 'fixture-pool', 7)]:
        values = dict(dimension=dimension, dimension_key=key, dimension_label='合成历史', requests=requests,
                      success_requests=requests - 2, error_requests=2, total_input_tokens=9876543210,
                      total_compat_input_tokens=8765432109, account_raw_tokens=4567890123,
                      account_cost_usd=12.345, account_raw_cost_usd=8.75, account_profit_usd=-1.25,
                      duration_ms_sum=543210, duration_ms_count=requests, duration_ms_max=9999,
                      updated_at=STAMP)
        statements.append(insert('usage_rollup_totals', values))
        values.update(bucket_start='2026-11-28T07:00:00Z')
        statements.append(insert('usage_rollup_time_buckets', values))
    statements.append(insert('usage_cache_read_totals', {'cache_read_input_tokens': 12345, 'requests': 50, 'updated_at': STAMP}))
    statements.append(insert('usage_cache_read_rollup_time_buckets', {'bucket_start': '2026-11-28T07:00:00Z', 'cache_read_input_tokens': 12345, 'requests': 50, 'updated_at': STAMP}))
    statements.append(insert('usage_duration_rollup_time_buckets', {'bucket_start': '2026-11-28T07:00:00Z', 'duration_ms': 9999, 'requests': 50, 'updated_at': STAMP}))
    statements.append(insert('usage_cleanup_watermarks', {'scope': 'soft_delete_created_at', 'cutoff_at': '2026-10-01T00:00:00Z', 'updated_at': STAMP}))
    for index, status in enumerate(['completed', 'paused', 'failed'], 1):
        statements.append(insert('usage_cleanup_jobs', dict(job_id=f'fixture-job-{index}', mode='hard_delete' if index == 3 else 'soft_delete',
            include_summary=index == 3, cutoff_at='2026-10-01T00:00:00Z', batch_size=10000 if index == 1 else 100,
            max_batches=10, max_rows=777 if index == 2 else None, pause_ms_between_batches=0, status=status,
            phase='complete' if index == 1 else 'postgres', processed_rows=7, batches=1,
            started_at=STAMP, updated_at=STAMP, finished_at=STAMP if index == 1 else None)))
    statements.append(insert('model_pricing', dict(model='claude-fixture', input_cost_per_token=0.000003,
        output_cost_per_token=0.000015, cache_creation_input_token_cost=0.00000375,
        cache_creation_1h_input_token_cost=0.000006, cache_read_input_token_cost=0.0000003,
        source='manual', source_url='https://fixture.invalid/pricing', last_error=None, updated_at=STAMP)))
    statements.append(insert('model_pricing_sync_status', dict(id='default', source='fixture', source_url='https://fixture.invalid/pricing',
        last_synced_at=STAMP, last_error='合成同步错误', model_count=1, updated_at=STAMP)))
    statements.append("INSERT INTO model_capabilities(model,display_name,description,max_input_tokens,max_output_tokens,supports_prompt_caching,supported_input_types,source,updated_at) VALUES ('claude-fixture','合成模型','fixture',200000,64000,true,ARRAY['text','image'],'manual','" + STAMP + "');\n")
    statements.append(insert('model_capabilities_sync_status', dict(id='default', source='fixture', last_synced_at=STAMP,
        last_error=None, model_count=1, updated_at=STAMP)))
    statements.append(insert('account_quality_samples', dict(account_id=1, sampled_at=STAMP, recent_error_rate=0.125,
        ttft_ewma_ms=123.456, latency_ewma_ms=None, sample_count=10000000000)))
    statements.append(insert('admin_audit_logs', dict(actor='fixture', action='config-import', object_type='configuration',
        object_id='default', success=True, detail={'nested': ['中文', '', None], 'platform': 'unchanged-json'}, created_at=STAMP)))
    statements.append(insert('admin_audit_logs', dict(actor='fixture', action='account-update', object_type='account',
        object_id='1', success=False, error_message='合成失败', detail={}, created_at=STAMP)))
    statements.append(insert('route_scenarios', dict(name='合成路由场景', description='保留配置',
        content={'routes': routes, 'externalAccounts': [{'id': 1, 'routeMode': 'allow_all', 'routeRules': []}]},
        revision=9, created_at=STAMP, updated_at=STAMP)))
    statements.append('COMMIT;\n')
    return ''.join(statements)


def db_name(value):
    if not re.fullmatch(r'claude_pool_r6_copy_[a-z0-9_]{1,36}', value):
        raise ValueError('独立数据库名称不符合专用前缀限制')
    return value


def psql(database, sql, timeout=120):
    assert database == BASE_DB or db_name(database)
    env = {key: value for key, value in os.environ.items() if not key.startswith('PG')}
    env['PGPASSWORD'] = 'claude_pool_test'
    cmd = ['docker', 'exec', '-i', '--env', 'PGPASSWORD', CONTAINER, 'psql', '-X', '-q', '-A', '-t', '-w',
           '-h', '127.0.0.1', '-p', '5432', '-U', ROLE, '-d', database, '-v', 'ON_ERROR_STOP=1']
    result = subprocess.run(cmd, input=sql.encode(), capture_output=True, env=env, timeout=timeout)
    if result.returncode:
        detail = ''
        if ACTIVE_EVIDENCE:
            path = ACTIVE_EVIDENCE / ('psql-error-' + secrets.token_hex(4) + '.log')
            raw = (result.stdout + result.stderr).decode(errors='replace')
            redacted = raw.replace('claude_pool_test', '[REDACTED_TEST_SECRET]')
            redacted = re.sub(r'postgres(?:ql)?://\S+', '[REDACTED_DSN]', redacted)
            write(path, redacted)
            detail = f'；脱敏详情 {path}'
        raise RuntimeError(f'专用 PostgreSQL 操作失败，退出码 {result.returncode}' + detail)
    return result.stdout


def snapshot(database):
    tables = json.loads(psql(database, "SELECT json_agg(tablename ORDER BY tablename) FROM pg_tables WHERE schemaname='public';"))
    sql = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL row_security=off; SET LOCAL timezone='UTC'; SET LOCAL datestyle='ISO,YMD'; SET LOCAL intervalstyle='postgres'; SET LOCAL extra_float_digits=3;\n"
    for table in tables:
        assert re.fullmatch('[a-z_]+', table)
        sql += '\\echo __TABLE_' + table + '__\n'
        expr = "to_jsonb(r)-'platform'" if table in ('accounts', 'usage_records') else 'to_jsonb(r)'
        sql += f'COPY (SELECT ({expr})::text FROM "{table}" r ORDER BY ({expr})::text COLLATE "C") TO STDOUT;\n'
    sql += '\\echo __META__\n'
    sql += "SELECT jsonb_build_object('markers',(SELECT jsonb_object_agg(version,jsonb_build_object('checksum',checksum,'applied_at',applied_at)) FROM schema_migrations),'columns',(SELECT jsonb_agg(jsonb_build_object('table',table_name,'name',column_name,'type',data_type,'nullable',is_nullable,'default',column_default) ORDER BY table_name,ordinal_position) FROM information_schema.columns WHERE table_schema='public'),'indexes',(SELECT jsonb_object_agg(indexname,indexdef) FROM pg_indexes WHERE schemaname='public'),'sequences',(SELECT jsonb_agg(to_jsonb(s) ORDER BY sequencename) FROM pg_sequences s WHERE schemaname='public'),'platform_dimensions',(SELECT count(*) FROM usage_rollup_totals WHERE dimension='platform'),'json_platform',(SELECT jsonb_build_object('missing',count(*) FILTER(WHERE NOT data ? 'platform'),'present',count(*) FILTER(WHERE data ? 'platform'),'null',count(*) FILTER(WHERE data ? 'platform' AND data->>'platform' IS NULL)) FROM usage_records),'platform_rows',(SELECT CASE WHEN EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema='public' AND table_name='accounts' AND column_name='platform') THEN (SELECT count(*) FROM accounts a WHERE to_jsonb(a)->>'platform' IS DISTINCT FROM 'claude') ELSE NULL END),'usage_platform_rows',(SELECT CASE WHEN EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema='public' AND table_name='usage_records' AND column_name='platform') THEN (SELECT count(*) FROM usage_records u WHERE to_jsonb(u)->>'platform' IS DISTINCT FROM 'claude') ELSE NULL END));\nCOMMIT;\n"
    output = psql(database, sql)
    result = {'tables': {}, 'meta': None}
    active = None
    lines = []
    for line in output.splitlines(keepends=True):
        token = line.rstrip(b'\r\n')
        if token.startswith(b'__TABLE_') and token.endswith(b'__') or token == b'__META__':
            if active:
                result['tables'][active] = {'rows': len(lines), 'sha256': sha(b''.join(lines))}
            active = token[8:-2].decode() if token != b'__META__' else None
            lines = []
        elif active:
            lines.append(line)
        else:
            result['meta'] = json.loads(line)
    if result['meta'] is None or set(result['tables']) != set(tables):
        raise ValueError('全表快照协议不完整')
    return result


def assert_migration(before, after, manifest):
    expected_tables = set(before['tables'])
    assert set(after['tables']) == expected_tables, '迁移改变表集合'
    for table in expected_tables - {'schema_migrations'}:
        assert before['tables'][table] == after['tables'][table], f'历史表数据改变: {table}'
    old, new = before['meta']['markers'], after['meta']['markers']
    assert set(new) == set(old) | {'platform-columns-v1'}, 'migration marker集合异常'
    for version in set(old) - {'inline-schema'}:
        assert old[version] == new[version], f'旧marker改变: {version}'
    assert new['inline-schema']['checksum'] == manifest['current_schema_sql_sha256']
    assert new['platform-columns-v1']['checksum'] == manifest['platform_marker_checksum']
    assert before['meta']['sequences'] == after['meta']['sequences'], 'sequence状态改变'
    for key in ('platform_dimensions', 'json_platform'):
        assert before['meta'][key] == after['meta'][key], f'历史来源/平台桶改变: {key}'
    assert after['meta']['platform_dimensions'] == 0
    assert after['meta']['platform_rows'] == 0 and after['meta']['usage_platform_rows'] == 0
    for index, definition in before['meta']['indexes'].items():
        assert after['meta']['indexes'].get(index) == definition, f'旧index改变: {index}'
    added_indexes = set(after['meta']['indexes']) - set(before['meta']['indexes'])
    assert added_indexes == {'usage_records_platform_created_at_idx'}, str(added_indexes)
    added_columns = [column for column in after['meta']['columns'] if column not in before['meta']['columns']]
    assert len(added_columns) == 2 and all(column['name'] == 'platform' and column['type'] == 'text' and
        column['nullable'] == 'NO' and column['default'] == "'claude'::text" for column in added_columns)


def copy_capture(database, destination, evidence):
    tool = WORKTREE / 'docs/platform-refactor/validation/r6_copy_snapshot.py'
    env = {key: value for key, value in os.environ.items() if not key.startswith('PG')}
    env['R6_FULL_COPY_DSN'] = f'postgresql://{ROLE}:claude_pool_test@127.0.0.1:5432/{database}'
    result = subprocess.run([sys.executable, str(tool), 'capture', '--dsn-env', 'R6_FULL_COPY_DSN',
                             '--source-id', database, '--schema', 'public', '--docker-container', CONTAINER,
                             '--output', str(destination)], capture_output=True, env=env, timeout=120)
    write(evidence / (destination.stem + '.log'), (result.stdout + result.stderr).decode(errors='replace'))
    assert result.returncode == 0, 'copy capture失败，详见固定消息日志'


def lock_observer(database, stop, samples):
    while not stop.is_set():
        try:
            value = json.loads(psql(database, "SET statement_timeout='2s'; SELECT jsonb_build_object('total',count(*),'not_granted',count(*) FILTER(WHERE NOT granted),'modes',COALESCE(jsonb_agg(DISTINCT mode),'[]'::jsonb)) FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND pid<>pg_backend_pid();", timeout=5))
            samples.append({'monotonic': time.monotonic(), **value})
        except Exception:
            samples.append({'observation_error': True})
        stop.wait(0.1)


def run(candidate, keep_database=False):
    global ACTIVE_EVIDENCE
    candidate = Path(candidate).resolve(strict=True)
    if not candidate.is_file() or not os.access(candidate, os.X_OK):
        raise ValueError('candidate 必须是已有可执行文件')
    if sha(candidate.read_bytes()) != CANDIDATE_SHA256:
        raise ValueError('candidate SHA256 与主代理冻结值不一致')
    manifest = json.loads((ROOT / 'source-manifest.json').read_text())
    for name, checksum in manifest['generated_sql_sha256'].items():
        if sha((ROOT / name).read_bytes()) != checksum:
            raise ValueError('已审阅SQL文件摘要发生变化')
    database = db_name('claude_pool_r6_copy_' + datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%d_%H%M%S_') + secrets.token_hex(4))
    evidence = ROOT / database
    evidence.mkdir(mode=0o700)
    ACTIVE_EVIDENCE = evidence
    status = {'database': database, 'container': CONTAINER, 'provenance': manifest['provenance'],
              'candidate_sha256': sha(candidate.read_bytes()), 'cargo_executed': False, 'source_modified': False,
              'success': False, 'cleanup_success': False, 'checks': []}
    created = False
    try:
        psql(BASE_DB, f'CREATE DATABASE "{database}" TEMPLATE template0;')
        created = True
        psql(database, (ROOT / 'r5-schema.sql').read_text())
        psql(database, (ROOT / 'fixture.sql').read_text())
        before = snapshot(database)
        assert set(before['tables']) == set(manifest['r5_tables']), '完整R5表集合异常'
        assert before['tables']['accounts']['rows'] == 6 and before['tables']['usage_records']['rows'] == 12
        assert all(item['rows'] > 0 for item in before['tables'].values()), '某旧表缺fixture'
        write(evidence / 'before.json', before)
        copy_capture(database, evidence / 'copy-before.json', evidence)
        config = {'postgres': {'maxConnections': 2, 'usageMaxConnections': 2, 'migrateOnStart': True,
                               'compressUsageRollupsOnStart': False}}
        write(evidence / 'maintenance-config.json', config)
        env = {key: value for key, value in os.environ.items()
               if not key.startswith('CLAUDE_POOL_') and not key.startswith('PG')}
        env['CLAUDE_POOL_POSTGRES_URL'] = f'postgresql://{ROLE}:claude_pool_test@127.0.0.1:35432/{database}'
        env['RUST_LOG'] = 'error'
        env['RUST_MIN_STACK'] = '8388608'
        for iteration in (1, 2):
            samples = []
            stop = threading.Event()
            observer = threading.Thread(target=lock_observer, args=(database, stop, samples))
            observer.start()
            started = time.monotonic()
            try:
                result = subprocess.run([str(candidate), '-c', str(evidence / 'maintenance-config.json'),
                                         'maintenance', 'migrate'], capture_output=True, env=env, timeout=180)
            finally:
                elapsed = time.monotonic() - started
                stop.set()
                observer.join(timeout=8)
                if observer.is_alive():
                    raise RuntimeError('锁观察子线程未在5秒客户端超时后退出')
                write(evidence / f'maintenance-{iteration}-timing-locks.json', {
                    'elapsed_seconds': elapsed, 'samples': samples, 'poll_interval_seconds': 0.1,
                    'scope': 'small synthetic fixture; observational sampling cannot establish lock upper bounds',
                })
            raw = (result.stdout + result.stderr).decode(errors='replace')
            redacted = raw.replace(env['CLAUDE_POOL_POSTGRES_URL'], '[REDACTED_DSN]').replace('claude_pool_test', '[REDACTED_TEST_SECRET]')
            write(evidence / f'maintenance-{iteration}.log', redacted)
            assert result.returncode == 0, f'正式maintenance migrate第{iteration}次失败，详见脱敏日志'
            after = snapshot(database)
            write(evidence / f'after-{iteration}.json', after)
            copy_capture(database, evidence / f'copy-after-{iteration}.json', evidence)
            diff = subprocess.run([sys.executable, str(WORKTREE / 'docs/platform-refactor/validation/r6_copy_snapshot.py'),
                                   'compare', '--before', str(evidence / 'copy-before.json'),
                                   '--after', str(evidence / f'copy-after-{iteration}.json')], capture_output=True, timeout=30)
            write(evidence / f'copy-compare-{iteration}.log', (diff.stdout + diff.stderr).decode(errors='replace'))
            assert diff.returncode == 0, f'copy compare第{iteration}次失败'
            if iteration == 1:
                assert_migration(before, after, manifest)
                first_after = after
                status['checks'].append('first official maintenance migration preserves every old business table, sequence, old markers/indexes and JSON provenance')
            else:
                assert first_after == after, '第二次迁移不幂等'
                status['checks'].append('second official maintenance migration is fully idempotent including markers/applied_at')
        status['table_count'] = len(before['tables'])
        status['table_row_counts'] = {table: item['rows'] for table, item in before['tables'].items()}
        status['success'] = True
    except Exception as error:
        status['error'] = str(error) if isinstance(error, (AssertionError, ValueError, RuntimeError)) else type(error).__name__
    finally:
        if created and status['success'] and keep_database:
            status['database_retained'] = True
            write(evidence / 'owned-resource.json', {'container': CONTAINER, 'database': database,
                'created_by': 'full_copy_validation.py', 'purpose': 'subsequent isolated HTTP roundtrip by main agent',
                'cleanup_required': True, 'cleanup_command': ['docker', 'exec', CONTAINER, 'dropdb', '-U', ROLE, database],
                'fixture_limit': 'historical usage data contains invalid and null platform JSON as storage-preservation sentinels; sanitize those sentinels before API usage reads',
                'credential_material_stored': False})
        elif created:
            try:
                psql(BASE_DB, f'DROP DATABASE "{database}";')
                status['cleanup_success'] = True
            except Exception:
                status['cleanup_error'] = '仅本轮独立数据库清理失败，需按证据数据库名复核'
        write(evidence / 'result.json', status)
        write(evidence / 'manifest.json', {file.name: sha(file.read_bytes()) for file in sorted(evidence.iterdir()) if file.is_file()})
    print(json.dumps({'evidence': str(evidence), **status}, ensure_ascii=False, indent=2))
    return 0 if status['success'] and (status['cleanup_success'] or status.get('database_retained')) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_subparsers(dest='action', required=True)
    action.add_parser('prepare')
    execute = action.add_parser('run')
    execute.add_argument('--candidate', required=True)
    execute.add_argument('--keep-database', action='store_true', help='成功时登记保留自身数据库，供主代理HTTP往返后清理')
    args = parser.parse_args()
    if args.action == 'prepare':
        prepare()
        return 0
    return run(args.candidate, args.keep_database)


if __name__ == '__main__':
    sys.exit(main())
