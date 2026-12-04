#!/usr/bin/env python3
"""Prepare or run isolated G1 HTTP and R9 full-copy gates; never compile."""
import argparse
import ast
import copy
import datetime
from decimal import Decimal
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = Path(__file__).resolve().parent
R9 = '693be254'
SCHEMA = 'src/storage/postgres/schema.rs'
G1_VERSION = 'platform-gemini-catalog-v1'
MIGRATIONS = [
    ('platform-columns-v1', 'PLATFORM_COLUMNS_V1_SQL'),
    ('usage-cleanup-batch-size-limit-v1', 'USAGE_CLEANUP_BATCH_SIZE_LIMIT_SQL'),
    ('usage-cleanup-batch-size-limit-v2', 'USAGE_CLEANUP_BATCH_SIZE_LIMIT_V2_SQL'),
    ('usage-cleanup-semantics-v2', 'USAGE_CLEANUP_SEMANTICS_SQL'),
    ('account-default-model-mapping-passthrough-v1', 'ACCOUNT_DEFAULT_MODEL_MAPPING_PASSTHROUGH_SQL'),
]
OVERVIEW = 'usage-overview-totals-backfill-v1'
STAMP = '2026-11-29T01:02:03.123456Z'
TIER_COLUMNS = {'tier_threshold_tokens', 'input_cost_per_token_above_threshold',
                'output_cost_per_token_above_threshold', 'cache_read_input_token_cost_above_threshold'}


def digest(value):
    return hashlib.sha256(value.encode() if isinstance(value, str) else value).hexdigest()


def file_sha(path):
    h = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def save(path, value):
    path = Path(path)
    data = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, indent=2) + '\n'
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as stream:
        stream.write(data)


def require(condition, text):
    if not condition:
        raise AssertionError(text)


def git(repo, path):
    return subprocess.run(['git', 'show', f'{R9}:{path}'], cwd=repo, check=True,
                          capture_output=True, timeout=20).stdout.decode()


def sql_constants(repo, baseline=True):
    read = (lambda path: git(repo, path)) if baseline else (lambda path: (repo / path).read_text())
    source = read(SCHEMA)
    constants = dict(re.findall(r'pub\(super\) const ([A-Z0-9_]+): &str = r#"(.*?)"#;', source, re.S))
    for name, relative in re.findall(r'pub\(super\) const ([A-Z0-9_]+): &str\s*=\s*include_str!\("([^"]+)"\);', source):
        constants[name] = read(str(Path(SCHEMA).parent / relative))
    require(all(name in constants for _, name in MIGRATIONS), 'baseline migration constant missing')
    require('SCHEMA_SQL' in constants, 'inline schema unavailable')
    return source, constants


def literal(value):
    if value is None: return 'NULL'
    if isinstance(value, bool): return str(value).lower()
    if isinstance(value, (int, float)): return str(value)
    return "'" + str(value).replace("'", "''") + "'"


def fixture_source(repo):
    source = (repo / 'docs/platform-refactor/validation/r6_full_copy_validation.py').read_text()
    tree = ast.parse(source)
    nodes = [node for node in tree.body if isinstance(node, ast.FunctionDef)
             and node.name in {'literal', 'insert', 'fixture_sql'}]
    require(len(nodes) == 3, 'R6 fixture helper extraction changed; manual review needed')
    module = ast.Module(body=nodes, type_ignores=[])
    context = {'re': re, 'json': json, 'STAMP': '2026-11-30T12:34:56.123456Z'}
    exec(compile(module, '<selected-pure-fixture-helpers>', 'exec'), context)
    sql = context['fixture_sql']().replace('r6-synthetic-account-', 'g1-r9-synthetic-account-')
    return sql, digest(source), [node.name for node in nodes]


def prepare(repo, destination):
    repo = repo.resolve(strict=True)
    destination.mkdir(mode=0o700)
    source, constants = sql_constants(repo)
    _, current = sql_constants(repo, False)
    require(G1_VERSION in (repo / SCHEMA).read_text(), 'candidate G1 marker missing')
    for _, name in MIGRATIONS:
        require(constants[name] == current[name], f'old migration bytes changed: {name}')
    require(constants['SCHEMA_SQL'] == current['SCHEMA_SQL'], 'R9 inline schema changed')
    section = source.split('const USAGE_INDEX_DEFINITIONS:', 1)[1].split('impl PostgresStore', 1)[0]
    indexes = re.findall(r'\bsql: "([^"\n]+)"', section)
    require(indexes and all(s.startswith('CREATE INDEX IF NOT EXISTS') for s in indexes), 'index extraction failed')
    tables = ['schema_migrations'] + re.findall(r'CREATE TABLE IF NOT EXISTS ([a-z_]+)', constants['SCHEMA_SQL'])
    require(len(tables) == 18 and len(set(tables)) == 18, 'expected full 18-table R9 baseline')
    schema = "\\set ON_ERROR_STOP on\nBEGIN;\nSET LOCAL timezone='UTC';\n"
    schema += 'CREATE TABLE schema_migrations(version TEXT PRIMARY KEY,checksum TEXT NOT NULL,applied_at TIMESTAMPTZ NOT NULL DEFAULT now());\n'
    schema += constants['SCHEMA_SQL'] + '\n' + ';\n'.join(indexes) + ';\n'
    markers = {}
    for version, name in MIGRATIONS:
        schema += constants[name] + '\n'
        markers[version] = digest(constants[name])
    markers.update({OVERVIEW: digest(OVERVIEW), 'inline-schema': digest(constants['SCHEMA_SQL'])})
    for version, checksum in markers.items():
        schema += f'INSERT INTO schema_migrations(version,checksum,applied_at) VALUES ({literal(version)},{literal(checksum)},{literal(STAMP)});\n'
    schema += 'COMMIT;\n'
    fixture, r6_sha, selected = fixture_source(repo)
    save(destination / 'r9-schema.sql', schema)
    save(destination / 'fixture.sql', fixture)
    save(destination / 'r9-schema.rs', source)
    save(destination / 'r9-all-sql-constants.json', constants)
    manifest = {
        'scope': 'new G1 authorized isolated R9 synthetic copy; no production data; not R6 evidence',
        'baseline_commit': R9, 'tables': tables, 'table_count': 18, 'business_table_count': 17,
        'source_schema_sha256': digest(source), 'schema_sql_sha256': digest(constants['SCHEMA_SQL']),
        'baseline_markers': markers, 'marker_stamp': STAMP,
        'all_baseline_sql_constant_checksums': {name:digest(sql) for name,sql in constants.items()},
        'optional_migrations': 'full SQL extracted; optional usage backfills/compression are not executed or claimed applied',
        'g1_marker': G1_VERSION, 'g1_marker_checksum': digest(current['PLATFORM_GEMINI_CATALOG_V1_SQL']),
        'old_migration_checksums': {name: digest(constants[name]) for _, name in MIGRATIONS},
        'fixture_reuse': {'source': 'docs/platform-refactor/validation/r6_full_copy_validation.py',
                         'source_sha256': r6_sha, 'selected_pure_functions': selected,
                         'forbidden': 'does not import/execute R6 main, DB helpers, lifecycle or reports'},
        'generated_hashes': {p.name: file_sha(p) for p in destination.iterdir() if p.is_file()},
        'prepared_only': True,
    }
    save(destination / 'source-manifest.json', manifest)
    return manifest


def free_port(port):
    with socket.socket() as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try: sock.bind(('127.0.0.1', port))
        except OSError: return False
    return True


def clean_env():
    return {k: v for k, v in os.environ.items()
            if not k.startswith(('PG', 'CLAUDE_POOL_', 'KIRO_'))
            and k.lower() not in {'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy', 'request_method'} }


def candidate_environment(secret_env):
    environment = clean_env()
    environment.pop(secret_env, None)
    environment.update({'CLAUDE_POOL_HOST':'127.0.0.1','CLAUDE_POOL_PORT':'19392','HTTP_PROXY':'http://127.0.0.1:19393','HTTPS_PROXY':'http://127.0.0.1:19393',
        'ALL_PROXY':'http://127.0.0.1:19393','http_proxy':'http://127.0.0.1:19393','https_proxy':'http://127.0.0.1:19393',
        'all_proxy':'http://127.0.0.1:19393','NO_PROXY':'127.0.0.1,localhost','no_proxy':'127.0.0.1,localhost',
        'RUST_LOG':'warn'})
    return environment


class Redis:
    def command(self, *parts):
        with socket.create_connection(('127.0.0.1', 36379), timeout=5) as sock:
            stream = sock.makefile('rwb')
            def send(*args):
                stream.write(b'*' + str(len(args)).encode() + b'\r\n')
                for arg in args:
                    b = str(arg).encode()
                    stream.write(b'$' + str(len(b)).encode() + b'\r\n' + b + b'\r\n')
                stream.flush()
                return receive()
            def receive():
                line = stream.readline()
                require(line, 'Redis disconnected')
                prefix, rest = line[:1], line[1:-2]
                if prefix == b'+': return rest.decode()
                if prefix == b':': return int(rest)
                if prefix == b'-': raise RuntimeError('dedicated Redis command failed')
                if prefix == b'$':
                    n = int(rest)
                    if n == -1: return None
                    data = stream.read(n); require(stream.read(2) == b'\r\n', 'Redis frame invalid')
                    return data.decode()
                if prefix == b'*': return [receive() for _ in range(int(rest))]
                raise RuntimeError('Redis response invalid')
            require(send('SELECT', 13) == 'OK', 'Redis DB13 select failed')
            return send(*parts)

    def cleanup_owned(self, namespace):
        cursor = '0'
        while True:
            cursor, keys = self.command('SCAN', cursor, 'MATCH', namespace + ':*', 'COUNT', 1000)
            if keys: self.command('DEL', *keys)
            if cursor == '0': break


class DenyNetwork(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = False

    def __init__(self, address):
        self.upstream_calls = []
        self.proxy_calls = []
        super().__init__(address, DenyHandler)


class DenyHandler(http.server.BaseHTTPRequestHandler):
    def handle_request(self):
        if self.path.startswith('/synthetic-upstream'):
            self.server.upstream_calls.append((self.command, self.path))
        else:
            self.server.proxy_calls.append((self.command, self.path.split('?')[0]))
        self.send_response(503)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(b'{"error":"g1-owned-deny-network"}')
    do_GET = do_POST = do_PUT = do_DELETE = do_CONNECT = handle_request
    def log_message(self, *args): pass


class Owned:
    def __init__(self, args):
        self.args = args
        self.repo = args.repo.resolve(strict=True)
        self.binary = args.binary.resolve(strict=True)
        require(re.fullmatch('[a-f0-9]{64}', args.sha256), 'explicit SHA256 required')
        require(file_sha(self.binary) == args.sha256 and os.access(self.binary, os.X_OK), 'frozen binary mismatch/not executable')
        require(args.output.is_absolute() and str(args.output).startswith('/tmp/platform-refactor-g1-'), 'owned /tmp output prefix required')
        require(not args.output.exists(), 'refuse existing output')
        self.output = args.output
        self.output.mkdir(mode=0o700)
        self.raw = self.output / 'raw'
        self.raw.mkdir(mode=0o700)
        self.token = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%d_%H%M%S') + '_' + secrets.token_hex(4)
        self.namespace = 'platform-refactor-g1-' + self.token
        self.databases = []
        self.processes = []
        self.proc = None
        self.sink = None
        self.sink_thread = None
        self.redis = Redis()
        self.password = os.environ.get(args.pg_password_env)
        require(self.password is not None, 'explicit test password env missing')
        self.psql_bin = args.psql or shutil.which('psql') or '/opt/homebrew/opt/libpq/bin/psql'
        require(Path(self.psql_bin).is_file(), 'psql client unavailable')
        self.admin = 'g1-admin-' + secrets.token_hex(16)
        self.key = 'g1-request-' + secrets.token_hex(16)
        self.summary = {'status':'running','checks':[], 'resources':{'namespace':self.namespace,'http_port':19392,
            'deny_port':19393,'pg_port':35432,'redis_port':36379,'redis_db':13}, 'frozen_binary_sha256':args.sha256,
            'no_real_accounts_or_remote_upstreams':True, 'candidate_not_built_by_runner':True}
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.environment = candidate_environment(args.pg_password_env)

    def check(self, label, condition=True, **detail):
        require(condition, label)
        self.summary['checks'].append({'check':label,'passed':True,**detail})

    def psql(self, database, sql):
        require(database == 'postgres' or database in self.databases, 'DB outside owned allowlist')
        env = clean_env()
        env.update({'PGHOST':'127.0.0.1','PGPORT':'35432','PGUSER':self.args.pg_user,
            'PGDATABASE':database,'PGPASSWORD':self.password,'PGPASSFILE':'/dev/null','PGCONNECT_TIMEOUT':'5'})
        result = subprocess.run([self.psql_bin,'-X','-q','-A','-t','-w','-v','ON_ERROR_STOP=1'],
            input=sql.encode(), capture_output=True, env=env, timeout=120)
        require(result.returncode == 0, f'owned PostgreSQL operation failed ({result.returncode})')
        return result.stdout.decode().strip()

    def preflight(self):
        self.check('owned ports initially free', free_port(19392) and free_port(19393))
        self.check('dedicated Redis DB13 initially empty', self.redis.command('DBSIZE') == 0)
        self.check('dedicated PostgreSQL reachable', self.psql('postgres','SELECT 1;') == '1')
        self.sink = DenyNetwork(('127.0.0.1',19393))
        self.sink_thread = threading.Thread(target=self.sink.serve_forever,daemon=True)
        self.sink_thread.start()

    def create_db(self, label):
        name = 'claude_pool_g1_' + label + '_' + self.token
        require(re.fullmatch('[a-z0-9_]+',name) and len(name) <= 63,'invalid owned DB name')
        exists = self.psql('postgres',f'SELECT count(*) FROM pg_database WHERE datname={literal(name)};')
        require(exists == '0','refuse pre-existing database')
        self.psql('postgres',f'CREATE DATABASE "{name}";')
        self.databases.append(name)
        return name

    def config(self, database, migrate):
        return {'host':'127.0.0.1','port':19392,'apiKey':self.key,'adminApiKey':self.admin,
            'postgres':{'url':f'postgresql://{urllib.parse.quote(self.args.pg_user,safe="")}:{urllib.parse.quote(self.password,safe="")}@127.0.0.1:35432/{database}',
                'maxConnections':2,'usageMaxConnections':2,'migrateOnStart':migrate,'compressUsageRollupsOnStart':False},
            'redis':{'url':'redis://127.0.0.1:36379/13','keyPrefix':self.namespace},
            'accounts':{'enabled':True}, 'auditLogRetentionDays':3650,'usageRecordRetentionDays':3650}

    def run_migration(self, database, iteration):
        path = self.raw / f'{database}-maintenance-{iteration}.json'
        save(path,self.config(database,True))
        result = subprocess.run([str(self.binary),'-c',str(path),'maintenance','migrate'],cwd=self.raw,
            capture_output=True,env=self.environment,timeout=180)
        raw = result.stdout+result.stderr
        self.check(f'official maintenance migrate {iteration}', result.returncode == 0,
            output_sha256=digest(raw),output_bytes=len(raw))

    def start(self, database, migrate=False):
        require(self.proc is None,'service already owned/running')
        path=self.raw / f'{database}-start-{len(self.processes)}.json'
        save(path,self.config(database,migrate))
        log=self.raw / f'server-{len(self.processes)}.log'
        with log.open('wb') as stream:
            os.chmod(log,0o600)
            self.proc=subprocess.Popen([str(self.binary),'-c',str(path)],cwd=self.raw,
                stdout=stream,stderr=subprocess.STDOUT,env=self.environment,start_new_session=True)
        self.processes.append(self.proc)
        deadline=time.monotonic()+60
        while time.monotonic()<deadline:
            require(self.proc.poll() is None,'candidate exited during startup')
            try:
                code,value=self.http('GET','/readyz',admin=False)
                if code==200: return
            except (OSError,urllib.error.URLError): pass
            time.sleep(.25)
        raise AssertionError('owned service readiness deadline exceeded')

    def stop(self):
        if self.proc is None:return
        proc=self.proc
        if proc.poll() is None:
            proc.terminate()
            try:proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                proc.kill();proc.wait(timeout=5)
        self.proc=None

    def http(self, method, route, payload=None, admin=True):
        headers={'x-api-key':self.admin if admin else self.key,'Content-Type':'application/json'}
        path=('/api/admin' if admin else '')+route
        request=urllib.request.Request('http://127.0.0.1:19392'+path,
            data=None if payload is None else json.dumps(payload).encode(),headers=headers,method=method)
        try:
            with self.opener.open(request,timeout=30) as response:code,raw=response.status,response.read()
        except urllib.error.HTTPError as error:code,raw=error.code,error.read()
        try:value=json.loads(raw)
        except ValueError:value={'nonJsonResponse':True,'bytes':len(raw),'sha256':digest(raw)}
        return code,value

    def api(self,method,route,payload=None,status=200):
        code,value=self.http(method,route,payload)
        self.check(f'{method} {route} HTTP {status}',code==status)
        return value

    def exported(self):return self.api('GET','/config/export?include_secrets=true')

    def cleanup(self):
        checks=[]
        try:self.stop()
        except Exception:pass
        checks.append({'name':'owned_processes_reaped','ok':all(p.poll() is not None for p in self.processes)})
        try:
            if self.sink:self.sink.shutdown();self.sink.server_close();self.sink_thread.join(timeout=5)
        except Exception:pass
        checks.append({'name':'owned_ports_free','ok':free_port(19392) and free_port(19393)})
        db_ok=True
        for db in reversed(self.databases):
            try:
                self.psql('postgres',f'DROP DATABASE "{db}" WITH (FORCE);')
                db_ok &= self.psql('postgres',f'SELECT count(*) FROM pg_database WHERE datname={literal(db)};')=='0'
            except Exception:db_ok=False
        checks.append({'name':'owned_databases_absent','ok':db_ok})
        try:
            self.redis.cleanup_owned(self.namespace)
            redis_ok=self.redis.command('DBSIZE')==0
        except Exception:redis_ok=False
        checks.append({'name':'owned_redis_keys_removed_db13_empty','ok':redis_ok})
        try:shutil.rmtree(self.raw)
        except Exception:pass
        checks.append({'name':'raw_directory_absent','ok':not self.raw.exists()})
        checks.append({'name':'frozen_binary_unchanged','ok':file_sha(self.binary)==self.args.sha256})
        self.summary['cleanup']={'checks':checks,'count':6,'ok':all(x['ok'] for x in checks)}
        if not self.summary['cleanup']['ok']:self.summary['status']='failed'
        save(self.output/'summary.json',self.summary)


def snapshot(owned,db):
    tables=json.loads(owned.psql(db,"SELECT json_agg(tablename ORDER BY tablename) FROM pg_tables WHERE schemaname='public';"))
    require(len(tables)==18,'full copy must retain all 18 tables')
    statements=["BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL timezone='UTC'; SET LOCAL extra_float_digits=3;"]
    for table in tables:
        require(re.fullmatch('[a-z_]+',table),'unexpected table')
        expr='to_jsonb(t)'
        if table in {'model_pricing','model_capabilities'}:
            expr+="-'platform'"
            if table=='model_pricing':
                for col in sorted(TIER_COLUMNS):expr+='-'+literal(col)
        statements.append(f"SELECT jsonb_build_object('kind','table','name',{literal(table)},'rows',COALESCE(jsonb_agg(({expr}) ORDER BY ({expr})::text COLLATE \"C\"),'[]'::jsonb)) FROM {table} t;")
    statements.append("SELECT jsonb_build_object('kind','meta','markers',(SELECT jsonb_object_agg(version,jsonb_build_object('checksum',checksum,'applied_at',applied_at)) FROM schema_migrations),'sequences',(SELECT jsonb_agg(to_jsonb(s) ORDER BY sequencename) FROM pg_sequences s WHERE schemaname='public'),'indexes',(SELECT jsonb_object_agg(indexname,indexdef) FROM pg_indexes WHERE schemaname='public'),'constraints',(SELECT jsonb_agg(jsonb_build_object('table',conrelid::regclass::text,'name',conname,'def',pg_get_constraintdef(oid)) ORDER BY conrelid::regclass::text,conname) FROM pg_constraint WHERE connamespace='public'::regnamespace),'columns',(SELECT jsonb_agg(to_jsonb(c) ORDER BY table_name,ordinal_position) FROM information_schema.columns c WHERE table_schema='public')); COMMIT;")
    lines=owned.psql(db,'\n'.join(statements)).splitlines()
    result={'tables':{},'meta':None}
    for line in lines:
        value=json.loads(line,parse_float=Decimal)
        if value['kind']=='table':
            rows=value['rows']
            # Raw synthetic rows remain only in memory; summaries contain count and canonical SHA256.
            result['tables'][value['name']]={'rows':len(rows),'sha256':digest(json.dumps(rows,sort_keys=True,separators=(',',':'),ensure_ascii=False,default=str))}
        else:result['meta']=json.loads(json.dumps(value,default=str))
    require(set(result['tables'])==set(tables) and result['meta'],'incomplete snapshot')
    result['canonical_sha256']=digest(json.dumps(result,sort_keys=True,separators=(',',':'),default=str))
    return result


def assert_copy(before,after,manifest):
    require(set(before['tables'])==set(manifest['tables'])==set(after['tables']),'table set changed')
    for table in set(before['tables'])-{'schema_migrations'}:
        require(before['tables'][table]==after['tables'][table],f'old business data changed: {table}')
    old,new=before['meta']['markers'],after['meta']['markers']
    require(set(new)==set(old)|{G1_VERSION},'only one G1 marker may be added')
    for name,value in old.items():require(new[name]==value,f'old marker/checksum/time changed: {name}')
    require(new[G1_VERSION]['checksum']==manifest['g1_marker_checksum'],'G1 checksum mismatch')
    require(before['meta']['sequences']==after['meta']['sequences'],'sequence state changed')
    for name,definition in before['meta']['indexes'].items():
        if name in {'model_pricing_pkey','model_capabilities_pkey'}:continue
        require(after['meta']['indexes'].get(name)==definition,f'old index changed: {name}')
    for table in ['model_pricing','model_capabilities']:
        primary=[x for x in after['meta']['constraints'] if x['table']==table and x['def']=='PRIMARY KEY (platform, model)']
        require(len(primary)==1,f'{table} composite primary key missing')
    allowed_constraints={'accounts_platform_check','accounts_platform_auth_type_check','accounts_platform_header_profile_check',
        'accounts_platform_append_beta_query_check','accounts_platform_auth_check','usage_records_platform_check','model_pricing_pkey','model_capabilities_pkey'}
    prior={(x['table'],x['name']):x for x in before['meta']['constraints']}
    final={(x['table'],x['name']):x for x in after['meta']['constraints']}
    for (table,name),definition in prior.items():
        if name not in allowed_constraints:
            require(final.get((table,name))==definition,'old non-platform constraint changed: '+name)
    added={(c['table_name'],c['column_name']) for c in after['meta']['columns']} - {(c['table_name'],c['column_name']) for c in before['meta']['columns']}
    require(added=={('model_pricing','platform'),('model_capabilities','platform')}|{('model_pricing',col) for col in TIER_COLUMNS},'unexpected schema column delta')
    for column in after['meta']['columns']:
        key=(column['table_name'],column['column_name'])
        if key in {('model_pricing','platform'),('model_capabilities','platform')}:
            require(column['data_type']=='text' and column['is_nullable']=='NO' and column['column_default']=="'claude'::text",'new platform default/type/nullability invalid')
        if key in {('model_pricing',col) for col in TIER_COLUMNS}:
            require(column['is_nullable']=='YES' and column['column_default'] is None,'new tier column default/nullability invalid')



def full_copy(owned,prepared):
    manifest=json.loads((prepared/'source-manifest.json').read_text())
    for name,h in manifest['generated_hashes'].items():require(file_sha(prepared/name)==h,'prepared fixture drift')
    db=owned.create_db('copy')
    owned.psql(db,(prepared/'r9-schema.sql').read_text())
    owned.psql(db,(prepared/'fixture.sql').read_text())
    before=snapshot(owned,db)
    require(all(value['rows']>0 for value in before['tables'].values()),'18-table synthetic fixture must be nonempty')
    save(owned.output/'copy-before.json',before)
    owned.run_migration(db,1)
    after=snapshot(owned,db)
    assert_copy(before,after,manifest)
    save(owned.output/'copy-after-first.json',after)
    owned.check('17 business tables preserved including exact historical usage JSON and rollups')
    owned.check('R9 marker checksum/applied_at preserved; only G1 marker added')
    owned.run_migration(db,2)
    twice=snapshot(owned,db)
    require(after==twice,'second maintenance migration not fully idempotent')
    save(owned.output/'copy-after-second.json',twice)
    owned.check('second official maintenance completely idempotent')
    owned.psql(db,"INSERT INTO model_pricing(platform,model,input_cost_per_token,output_cost_per_token,cache_creation_input_token_cost,cache_creation_1h_input_token_cost,cache_read_input_token_cost,source,source_url) VALUES ('gemini','claude-fixture',0.001,0.002,0,0,0.0001,'manual',''); INSERT INTO model_capabilities(platform,model,display_name,supported_input_types,source) VALUES ('gemini','claude-fixture','Gemini copy fixture',ARRAY['TEXT'],'manual');")
    counts=json.loads(owned.psql(db,"SELECT jsonb_build_object('prices',(SELECT count(*) FROM model_pricing WHERE model='claude-fixture'),'models',(SELECT count(*) FROM model_capabilities WHERE model='claude-fixture'));"))
    owned.check('same name cross-platform persists without conflict',counts=={'prices':2,'models':2})
    # Startup is deliberately after immutable migration snapshots: normal workers may mutate derived state.
    owned.start(db,False)
    owned.check('migrateOnStart=false starts on fully migrated R9 copy')
    owned.stop()


def canonical(package):
    package=copy.deepcopy(package)
    package.pop('exportedAt',None)
    for name in ['accounts','routeScenarios','requestApiKeys']:
        package[name].sort(key=lambda item:item['name'])
    for name in ['modelPricing','manualModels']:
        package[name].sort(key=lambda item:(item['platform'],item['model']))
    return package


def price(platform):
    return {'platform':platform,'model':'g1-shared-model','inputCostPerToken':.000003,
        'outputCostPerToken':.000015,'cacheCreationInputTokenCost':0 if platform=='gemini' else .00000375,
        'cacheCreation1hInputTokenCost':0 if platform=='gemini' else .000006,
        'cacheReadInputTokenCost':.0000003,'tierThresholdTokens':200000,
        'inputCostPerTokenAboveThreshold':.000006,'outputCostPerTokenAboveThreshold':None,
        'cacheReadInputTokenCostAboveThreshold':None,'source':'manual','sourceUrl':'manual'}


def model(platform):
    return {'platform':platform,'model':'g1-shared-model','displayName':'G1 '+platform,
        'description':None,'maxInputTokens':200000 if platform=='claude' else 1048576,
        'maxOutputTokens':64000,'supportsPromptCaching':True,'supportedInputTypes':['TEXT'],
        'source':'manual','listed':True}


def invalid_package_cases(exported):
    cases=[]
    def add(label,mutate):
        package=copy.deepcopy(exported)
        mutate(package)
        cases.append((label,package))
    add('invalid account tuple',lambda p:p['accounts'][0].update(platform='gemini',authType='bearer',appendBetaQuery=True))
    add('invalid price tier',lambda p:p['modelPricing'][0].update(tierThresholdTokens=0))
    add('invalid Gemini write price',lambda p:next(x for x in p['modelPricing'] if x['platform']=='gemini').update(cacheCreation1hInputTokenCost=.001))
    add('unknown platform',lambda p:p['manualModels'][0].update(platform='unknown'))
    for collection in ['modelPricing','manualModels']:
        for label,identifier in [('prefixed case ID','models/Foo'),('space uppercase ID',' FOO '),('empty ID','')]:
            package=copy.deepcopy(exported)
            next(x for x in package[collection] if x['platform']=='gemini')['model']=identifier
            cases.append((f'Gemini {collection} rejects single {label}',package))
        for label,identifiers in [('normalized prefix duplicate',['foo','models/Foo']),
                                  ('normalized whitespace duplicate',['foo',' FOO ']),
                                  ('exact canonical duplicate',['foo','foo'])]:
            package=copy.deepcopy(exported)
            template=next(x for x in package[collection] if x['platform']=='gemini')
            package[collection]=[x for x in package[collection] if x['platform']!='gemini']
            package[collection].extend(dict(copy.deepcopy(template),model=identifier) for identifier in identifiers)
            cases.append((f'Gemini {collection} rejects {label}',package))
    return cases


def http_gate(owned):
    db=owned.create_db('http')
    owned.run_migration(db,1)
    proxy_before=len(owned.sink.proxy_calls)
    owned.start(db,False)
    # Wait for the forced local-denial startup sync to settle before establishing the package baseline.
    deadline=time.monotonic()+15
    while time.monotonic()<deadline and len(owned.sink.proxy_calls)==proxy_before:time.sleep(.1)
    owned.check('startup remote sync is intercepted by owned local deny proxy',len(owned.sink.proxy_calls)>proxy_before)
    time.sleep(.5)
    base={'name':'gemini-default','platform':'gemini','baseUrl':'http://127.0.0.1:19393/synthetic-upstream',
        'apiKey':'g1-synthetic-account-only','enabled':False,'headerProfile':'generic','appendBetaQuery':False}
    gemini=owned.api('POST','/accounts',base)
    owned.check('Gemini omitted auth defaults x_goog_api_key',gemini['authType']=='x_goog_api_key' and gemini['platform']=='gemini')
    for auth in ['x_goog_api_key','query_key','bearer']:
        payload=base|{'name':'gemini-'+auth,'authType':auth}
        item=owned.api('POST','/accounts',payload)
        owned.check('Gemini explicit auth preserved: '+auth,item['authType']==auth)
    for patch in [{'authType':'x_api_key'},{'headerProfile':'anthropic_passthrough'},{'appendBetaQuery':True}]:
        owned.api('POST','/accounts',base|patch|{'name':'invalid-'+secrets.token_hex(3)},status=400)
    owned.api('PUT',f'/accounts/{gemini["id"]}',{'platform':'claude'},status=400)
    listed=owned.api('GET','/accounts')
    items=listed if isinstance(listed,list) else listed.get('accounts',[])
    owned.check('rejected update leaves Gemini platform intact',any(x['id']==gemini['id'] and x['platform']=='gemini' for x in items))
    claude=owned.api('POST','/accounts',base|{'name':'claude-copy-source','platform':'claude','authType':'x_api_key',
        'headerProfile':'claude_code_mimic','appendBetaQuery':True,'supportedModels':['claude-copy'],
        'modelMappingRules':[{'enabled':True,'source':'copy-source','target':'copy-target','kind':'alias','note':'G1 copy fixture'}]})
    owned.check('copy source supportedModels is nonempty and exact',claude['supportedModels']==['claude-copy'])
    owned.check('copy source modelMappingRules is nonempty and exact',claude['modelMappingRules']==[
        {'enabled':True,'source':'copy-source','target':'copy-target','kind':'alias','note':'G1 copy fixture'}])
    same=owned.api('POST',f'/accounts/{claude["id"]}/copy',{'name':'claude-same-copy','enabled':False})
    for key in ['platform','authType','headerProfile','appendBetaQuery','supportedModels','modelMappingRules']:
        owned.check('same-platform copy preserves '+key,same[key]==claude[key])
    cross=owned.api('POST',f'/accounts/{claude["id"]}/copy',{'name':'gemini-cross-copy','targetPlatform':'gemini','enabled':False})
    owned.check('cross-platform copy resets full platform tuple',cross['platform']=='gemini' and cross['authType']=='x_goog_api_key'
        and cross['headerProfile']=='generic' and cross['appendBetaQuery'] is False and cross['supportedModels']==[] and cross['modelMappingRules']==[])
    upstream_before=len(owned.sink.upstream_calls)
    for route,payload in [(f'/accounts/{gemini["id"]}/test',{'model':'gemini-2.5-flash'}),
                          (f'/accounts/{gemini["id"]}/supported-models/discover',{})]:
        code,error=owned.http('POST',route,payload)
        text=json.dumps(error,ensure_ascii=False)
        owned.check('unregistered Gemini account probe refuses clearly '+route,400<=code<600 and ('平台' in text or 'platform' in text))
    owned.check('Gemini probe never reaches Claude upstream',len(owned.sink.upstream_calls)==upstream_before)
    code,_=owned.http('POST','/cc/v1beta/models/gemini-2.5-flash:generateContent',{},admin=False)
    owned.check('Gemini ingress still unmounted 404',code==404)
    # Version-1 defaulting uses only Claude entities to avoid illegally changing existing Gemini accounts.
    first=owned.exported()
    legacy=copy.deepcopy(first);legacy['formatVersion']=1
    legacy['accounts']=[x for x in legacy['accounts'] if x['platform']=='claude']
    legacy['modelPricing']=[price('claude')];legacy['manualModels']=[model('claude')]
    expected_defaults=sum(len(legacy[k]) for k in ['accounts','modelPricing','manualModels'])
    for key in ['accounts','modelPricing','manualModels']:
        for row in legacy[key]:row.pop('platform',None)
    for dry in ['true','false']:
        report=owned.api('POST','/config/import?dry_run='+dry,legacy)
        owned.check('v1 missing-platform count '+dry,report['defaultedClaudeEntries']==expected_defaults)
    package=owned.exported();owned.check('exports version2',package['formatVersion']==2)
    package['modelPricing']=[price('claude'),price('gemini')]
    package['manualModels']=[model('claude'),model('gemini')]
    package['routeScenarios']=[{'id':1,'name':'g1-roundtrip-scenario','description':'synthetic G1',
        'content':{'routes':copy.deepcopy(package['runtimeConfig']['routes']),'externalAccounts':[]}}]
    # Re-add one Gemini account after the v1 replacement.
    item=owned.api('POST','/accounts',base|{'name':'gemini-v2'})
    package=owned.exported()|{'modelPricing':package['modelPricing'],'manualModels':package['manualModels'],'routeScenarios':package['routeScenarios']}
    owned.api('POST','/config/import?dry_run=true',package)
    owned.api('POST','/config/import?dry_run=false',package)
    exported=owned.exported()
    owned.check('v2 complete apply/export canonical package stable',canonical(package)==canonical(exported))
    report=owned.api('POST','/config/import?dry_run=true',exported)
    owned.check('v2 preview unchanged',report['changes']==[] and report['defaultedClaudeEntries']==0)
    for key in ['modelPricing','manualModels']:
        pairs=[(x['platform'],x['model']) for x in exported[key]]
        owned.check(key+' sorted platform then model',pairs==sorted(pairs) and len(pairs)==2 and len(set(pairs))==2)
    stable=canonical(exported)
    rejection_labels=[]
    for label,bad in invalid_package_cases(exported):
        rejection_labels.append(label)
        # Include an otherwise-valid write before the invalid row, then prove none of the package applied.
        bad['runtimeConfig']['promptCacheMaxEntriesGlobal']=stable['runtimeConfig'].get('promptCacheMaxEntriesGlobal',10000)+1
        owned.api('POST','/config/import?dry_run=false',bad,status=400)
        owned.check(label+' rejects atomically',canonical(owned.exported())==stable)
    owned.summary['atomic_rejection_matrix']={'cases':len(rejection_labels),'passed_labels':rejection_labels}
    redacted=owned.api('GET','/config/export?include_secrets=false')
    owned.api('POST','/config/import?dry_run=true',redacted)
    owned.api('POST','/config/import?dry_run=false',redacted,status=400)
    owned.check('redacted package cannot apply')
    # Persisted package is the post-restart authority; startup sync may only update operational metadata.
    before_pairs={key:{(x['platform'],x['model']):x for x in exported[key]} for key in ['modelPricing','manualModels']}
    owned.stop();owned.start(db,False)
    restarted=owned.exported()
    for key in ['modelPricing','manualModels']:
        mapping={(x['platform'],x['model']):x for x in restarted[key]}
        for pair,value in before_pairs[key].items():
            owned.check('restart retains '+key+' '+pair[0],pair in mapping and all(mapping[pair].get(k)==v for k,v in value.items() if k not in {'updatedAt','lastSyncedAt','lastError'}))
    # Verify both DB-backed persisted data and runtime in-memory catalog readers.
    for endpoint in ['/model-pricing','/model-capabilities']:
        status=owned.api('GET',endpoint+'?platform=gemini')
        rows=status.get('models',[]) if isinstance(status,dict) else status
        owned.check('runtime Gemini catalog survives restart '+endpoint,any(x.get('platform')=='gemini' and x.get('model')=='g1-shared-model' for x in rows))
        owned.check('runtime Gemini catalog does not include Claude '+endpoint,all(x.get('platform')=='gemini' for x in rows))
    owned.check('no synthetic upstream requests',len(owned.sink.upstream_calls)==0)
    owned.summary['package_summary']={'sha256':digest(json.dumps(canonical(restarted),sort_keys=True)),
        'collections':{k:len(restarted[k]) for k in ['accounts','modelPricing','manualModels','requestApiKeys','routeScenarios']},
        'formatVersion':restarted['formatVersion'],'v1_defaulted_count':expected_defaults}
    owned.stop()


def run(args):
    owned=Owned(args)
    old_handlers={}
    def signal_exit(signum, frame):
        raise KeyboardInterrupt('owned run interrupted')
    for signum in [signal.SIGTERM,signal.SIGINT]:
        old_handlers[signum]=signal.signal(signum,signal_exit)
    try:
        owned.preflight()
        if args.mode in {'all','copy'}:full_copy(owned,args.prepared)
        if args.mode in {'all','http'}:http_gate(owned)
        owned.summary['status']='passed'
    except BaseException as error:
        owned.summary['status']='failed'
        owned.summary['error_class']=type(error).__name__
        # Assertion strings contain check labels only, never raw response/package/DSN.
        owned.summary['failed_check']=str(error) if isinstance(error,AssertionError) else 'see error_class; raw evidence removed'
    finally:
        if owned.sink:
            owned.summary['network']={'intercepted_proxy_requests':len(owned.sink.proxy_calls),
                'synthetic_upstream_requests':len(owned.sink.upstream_calls),'real_upstream_calls_made_by_runner':0}
        owned.cleanup()
        for signum,handler in old_handlers.items():signal.signal(signum,handler)
    print(json.dumps({'status':owned.summary['status'],'output':str(owned.output),'checks':len(owned.summary['checks'])},ensure_ascii=False))
    return 0 if owned.summary['status']=='passed' else 1


def selfcheck(repo):
    # Pure file/process-static checks only. No socket, DB, HTTP, candidate process, or imports of R6 main.
    source,constants=sql_constants(repo)
    _,current=sql_constants(repo,False)
    fixture,_,selected=fixture_source(repo)
    checks={
        'r9_schema_has_17_business_tables':len(re.findall(r'CREATE TABLE IF NOT EXISTS ([a-z_]+)',constants['SCHEMA_SQL']))==17,
        'r9_platform_columns_marker_present':'PLATFORM_COLUMNS_V1_SQL' in constants,
        'old_migrations_byte_identical':all(constants[name]==current[name] for _,name in MIGRATIONS),
        'inline_schema_frozen':constants['SCHEMA_SQL']==current['SCHEMA_SQL'],
        'g1_marker_present':'PLATFORM_GEMINI_CATALOG_V1_SQL' in current,
        'fixture_all_business_tables_inserted':set(re.findall(r'CREATE TABLE IF NOT EXISTS ([a-z_]+)',constants['SCHEMA_SQL']))<=set(re.findall(r'INSERT INTO ([a-z_]+)',fixture)),
        'fixture_helpers_only':set(selected)=={'literal','insert','fixture_sql'},
        'canonical_is_order_independent':canonical({'exportedAt':'x','accounts':[],'routeScenarios':[],'requestApiKeys':[],
            'modelPricing':[price('gemini'),price('claude')],'manualModels':[]})==canonical({'exportedAt':'y','accounts':[],'routeScenarios':[],'requestApiKeys':[],
            'modelPricing':[price('claude'),price('gemini')],'manualModels':[]}),
        'price_fixture_gemini_writes_zero':price('gemini')['cacheCreationInputTokenCost']==price('gemini')['cacheCreation1hInputTokenCost']==0,
        'nullable_high_tiers_covered':price('gemini')['outputCostPerTokenAboveThreshold'] is None,
        'fixture_not_real_account_url':'fixture.invalid' in fixture,
    }
    require(all(checks.values()),'static selfcheck failure')
    return {'status':'passed','checks':checks,'check_count':len(checks),'dynamic_executed':False,
        'code_sha256':file_sha(__file__),'source_reference':R9}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo',type=Path,default=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor'))
    sub=parser.add_subparsers(dest='command',required=True)
    prep=sub.add_parser('prepare',help='git/source-only create new R9 SQL fixture bundle')
    prep.add_argument('--output',type=Path,required=True)
    check=sub.add_parser('selfcheck',help='static only, no network or candidate execution')
    check.add_argument('--output',type=Path,required=True)
    dynamic=sub.add_parser('run',help='explicit isolated dynamic execution; never compiles')
    dynamic.add_argument('--binary',type=Path,required=True)
    dynamic.add_argument('--sha256',required=True)
    dynamic.add_argument('--prepared',type=Path,required=True)
    dynamic.add_argument('--output',type=Path,required=True)
    dynamic.add_argument('--mode',choices=['all','http','copy'],default='all')
    dynamic.add_argument('--pg-user',default='claude_pool')
    dynamic.add_argument('--pg-password-env',default='G1_TEST_PG_PASSWORD')
    dynamic.add_argument('--psql')
    args=parser.parse_args()
    if args.command=='prepare':
        prepare(args.repo,args.output);print('prepared static files only');return 0
    if args.command=='selfcheck':
        value=selfcheck(args.repo);save(args.output,value);print(json.dumps(value,ensure_ascii=False));return 0
    return run(args)

if __name__=='__main__':
    raise SystemExit(main())
