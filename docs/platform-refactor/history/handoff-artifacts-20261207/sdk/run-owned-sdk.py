#!/usr/bin/env python3
"""Own one local B15 gateway/mock/schema/Redis lifecycle; never compile or alter SDK oracles."""
from __future__ import annotations
import argparse
import ast
import hashlib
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
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RUNTIME = HERE / 'runtime'
PORT, MOCK_PORT, BUSINESS_PORT = 39488, 39487, 36380
PG_CONTAINER, OBS_CONTAINER = 'platform-refactor-test-pg', 'platform-refactor-test-redis'
MODEL = 'gemini-g7-synthetic'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def redact(value):
    if isinstance(value, dict):
        return {key: '[redacted]' if re.search(r'api.?key|password|secret|authorization|credentialvalue', key, re.I) else redact(item) for key, item in value.items()}
    if isinstance(value, list):
        return [redact(item) for item in value]
    if isinstance(value, str):
        return re.sub(r'synthetic-g7-(?:admin|request|upstream)-[a-f0-9]{12}(?:-[ab])?', '[synthetic-secret]', value)
    return value


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def owned_path(value):
    path = Path(value).resolve()
    require(path.is_relative_to(RUNTIME) and path != RUNTIME, 'path must be under worktree G7 runtime')
    return path


def pg_info(value):
    parsed = urllib.parse.urlsplit(value)
    require((parsed.scheme, parsed.hostname, parsed.port, parsed.path, parsed.username) in [
        ('postgresql', '127.0.0.1', 35432, '/claude_pool_test', 'claude_pool'),
        ('postgres', '127.0.0.1', 35432, '/claude_pool_test', 'claude_pool')],
        'PG URL must match the dedicated loopback test database and role')
    require(not parsed.fragment, 'PG URL fragment forbidden')
    return parsed


def scoped_pg(value, schema):
    require(re.fullmatch(r'g7_sdk_[a-f0-9]{12}', schema) is not None, 'invalid owned schema')
    parsed = pg_info(value)
    query = [(key, item) for key, item in urllib.parse.parse_qsl(parsed.query) if key != 'options']
    query.append(('options', '-csearch_path=' + schema))
    return urllib.parse.urlunsplit(parsed._replace(query=urllib.parse.urlencode(query)))


def config_for(pg_url, run_id, admin, request):
    require(re.fullmatch(r'[a-f0-9]{12}', run_id) is not None, 'invalid run id')
    return {
        'host': '127.0.0.1', 'port': PORT, 'apiKey': request, 'adminApiKey': admin,
        'postgres': {'url': scoped_pg(pg_url, 'g7_sdk_' + run_id), 'maxConnections': 3,
                     'usageMaxConnections': 3, 'migrateOnStart': True, 'compressUsageRollupsOnStart': False},
        'redis': {'url': f'redis://127.0.0.1:{BUSINESS_PORT}/0', 'keyPrefix': 'claude_pool:g7-sdk-business:' + run_id},
        'observabilityRedis': {'url': 'redis://127.0.0.1:36379/13', 'keyPrefix': 'claude_pool:g7-sdk-observe:' + run_id},
        'accounts': {'enabled': True}, 'auditLogRetentionDays': 3650, 'usageRecordRetentionDays': 3650,
    }


def account_payload(run_id, letter):
    require(letter in ('a', 'b'), 'unknown synthetic account')
    return {
        'platform': 'gemini', 'name': f'synthetic-g7-{run_id}-{letter}',
        'baseUrl': f'http://127.0.0.1:{MOCK_PORT}', 'apiKey': f'synthetic-g7-upstream-{run_id}-{letter}',
        'authType': 'x_goog_api_key', 'headerProfile': 'generic', 'enabled': True, 'priority': 0,
        'maxConcurrentRequests': 8, 'usageProjectionMode': 'pass_through', 'rawUsageSource': 'upstream_last',
        'supportedModels': [MODEL], 'overrides': {'requestTimeoutSecs': 120, 'streamRequestTimeoutSecs': 120,
                                              'streamIdleTimeoutSecs': 60, 'streamFirstOutputTimeoutSecs': 60},
    }


def model_payload():
    return {'platform': 'gemini', 'model': MODEL, 'listed': True, 'displayName': 'G7 Synthetic',
            'maxInputTokens': 1000000, 'maxOutputTokens': 65536, 'supportsPromptCaching': True,
            'supportedInputTypes': ['text'], 'pricing': {'inputCostPerMillion': 2.0,
                'outputCostPerMillion': 4.0, 'cacheCreationInputCostPerMillion': 0.0,
                'cacheCreation1hInputCostPerMillion': 0.0, 'cacheReadInputCostPerMillion': 0.0}}


def configured_routes(routes):
    require(isinstance(routes, list), 'route API must return the current array contract')
    values = json.loads(json.dumps(routes))
    cc = next((route for route in values if route.get('prefix') == '/cc'), None)
    require(cc is not None, 'default /cc route missing')
    cc['enabled'] = True
    cc.setdefault('platforms', {})['gemini'] = {'enabled': True, 'modelRule': {'mode': 'allow_all', 'rules': []}}
    cc['cachePolicy'] = {**cc.get('cachePolicy', {}), 'cacheType': 'no_cache'}
    cc['reportedUsage'] = {**(cc.get('reportedUsage') or {}), 'enabled': False}
    cc['features'] = {'historySanitize': False, 'thinkingModelName': False, 'thinkingTrigger': 'off',
                      'payloadShaping': {'enabled': False}, 'payloadGuard': {'enabled': False},
                      'reasoningCompat': None, 'missingMaxTokens': None, 'imageProcessing': None}
    cc['promptInjection'] = {name: {'enabled': False} for name in (
        'taskQuality', 'languageConstraint', 'custom', 'identityPrompt')}
    return values


def configured_runtime(current):
    policy = dict(current['accounts'])
    policy.update(enabled=True, samePoolRetryCount=0, retryMaxAttempts=4,
                  retryStatusCodes=[500, 502, 503, 504], retryOnNetworkError=True,
                  globalMaxConcurrentRequests=32, maxQueuedRequests=64, capacityMode='wait',
                  dispatchMaxWaitSecs=60, requestTimeoutSecs=120, streamRequestTimeoutSecs=120,
                  streamIdleTimeoutSecs=60, streamFirstOutputTimeoutSecs=60,
                  usageProjectionUpliftPercent=0, usageProjectionCostFloorEnabled=False,
                  usageProjectionOutputUpliftMinTokens=0, usageProjectionOutputUpliftPercent=0,
                  qualityAwareSchedulingEnabled=False)
    return {'accounts': policy, 'requestAdmission': {'rpm': 0, 'maxConcurrentRequests': 0,
            'maxQueuedRequests': 0, 'queueTimeoutMs': 0}, 'streamPreOutputHoldSecs': 0,
            'inferenceUpstreamMaxAttempts': 4}


def process_descendants(rows, ancestor):
    children = {}
    for row in rows.splitlines():
        fields = row.strip().split()
        if len(fields) == 2 and all(value.isdigit() for value in fields):
            pid, parent = map(int, fields)
            children.setdefault(parent, []).append(pid)
    result, pending = [], list(children.get(ancestor, []))
    while pending:
        pid = pending.pop()
        if pid not in result:
            result.append(pid)
            pending.extend(children.get(pid, []))
    return result


def listener_pids(returncode, stdout, stderr):
    require(returncode in (0, 1) and not stderr.strip(), 'cannot establish listener state')
    lines = [line.strip() for line in stdout.splitlines() if line.strip()]
    require(all(line.isdigit() for line in lines), 'listener PID output malformed')
    require(returncode == 0 or not lines, 'listener command failed with output')
    return [int(line) for line in lines]


def parse_info(text):
    return dict(line.split(':', 1) for line in text.splitlines() if ':' in line and not line.startswith('#'))


def parse_scan(text):
    lines = text.splitlines()
    require(bool(lines) and lines[0].isdigit(), 'Redis SCAN cursor malformed')
    return lines[0], [key for key in lines[1:] if key]


def matrix_summary(directory, clients, versions):
    matrix = json.loads((directory / 'matrix-results.json').read_text())
    runs = matrix.get('runs', [])
    require([run.get('client') for run in runs] == clients, 'matrix must run every requested client in order')
    require(all(run.get('code') == 0 and not run.get('signal') for run in runs), 'a real SDK/CLI runner failed')
    counts = {}
    for client in clients:
        report = json.loads((directory / (client + '-results.json')).read_text())
        rows = report.get('results', [])
        scenarios = ['normal', 'stream', 'cli-tool', 'failover', 'heartbeat', 'posterror'] if client == 'cli' else [
            'normal', 'stream', 'tool', 'countTokens', 'models', 'failover', 'heartbeat', 'posterror']
        expected = {(version, scenario) for version in versions for scenario in scenarios}
        actual = [(row.get('version'), row.get('scenario')) for row in rows]
        require(len(actual) == len(expected) and set(actual) == expected, client + ' cases missing or duplicated')
        require(all(row.get('status') == 'PASS' for row in rows), client + ' oracle reports FAIL')
        counts[client] = len(rows)
    return counts


def successful_sdk_normals(directory):
    found = []
    for client in ('python', 'js'):
        try:
            data = json.loads((directory / (client + '-results.json')).read_text())
        except (OSError, ValueError):
            continue
        found.extend({'client': client, 'version': row.get('version')} for row in data.get('results', [])
                     if row.get('scenario') == 'normal' and row.get('status') == 'PASS')
    return found


def postflight_counts(summary_gemini, summary_claude, overview_gemini, need_positive):
    for name, body, platform in (('geminiSummary', summary_gemini, 'gemini'),
                                 ('claudeSummary', summary_claude, 'claude'),
                                 ('geminiOverview', overview_gemini, 'gemini')):
        require(isinstance(body, dict) and body.get('platform') == platform, name + ' platform missing or wrong')
        coverage = body.get('coverage')
        require(isinstance(coverage, dict) and coverage.get('platform') == platform, name + ' coverage platform missing or wrong')
        require({'generation', 'totalsExact', 'exactFrom', 'detailAvailableFrom', 'r6SourceExact', 'source'}.issubset(coverage),
                name + ' coverage fields missing')
        require(all(isinstance(coverage[key], str) and bool(coverage[key]) for key in ('exactFrom', 'detailAvailableFrom')),
                name + ' coverage timestamps missing')
        require(type(coverage['generation']) is int and coverage['generation'] >= 0 and
                coverage['totalsExact'] is True and coverage['r6SourceExact'] is True and
                isinstance(coverage['source'], str) and bool(coverage['source']), name + ' coverage is not exact')
    values = {'geminiSummaryRequests': summary_gemini.get('totalRequests'),
              'claudeSummaryRequests': summary_claude.get('totalRequests'),
              'geminiOverviewRequests': (overview_gemini.get('totals') or {}).get('requests')}
    require(all(type(value) is int and value >= 0 for value in values.values()), 'postflight request counts malformed')
    require(values['claudeSummaryRequests'] == 0, 'Claude summary contains traffic during isolated Gemini matrix')
    if need_positive:
        require(values['geminiSummaryRequests'] > 0 and values['geminiOverviewRequests'] > 0,
                'successful SDK normal has no persisted Gemini summary or overview requests')
    return values


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise ValueError('local HTTP redirect forbidden')


class Lifecycle:
    def __init__(self, args):
        self.args = args
        self.run_id = secrets.token_hex(6)
        self.schema = 'g7_sdk_' + self.run_id
        self.container = 'platform-refactor-g7-business-' + self.run_id
        self.ownership = 'g7-sdk-owned-' + self.run_id
        self.parent = owned_path(args.output)
        require(not self.parent.exists(), 'output exists; use a new run directory')
        self.parent.mkdir(parents=True, mode=0o700)
        self.prep = self.parent / 'prep'
        self.prep.mkdir(mode=0o700)
        self.config_path = self.prep / 'config.json'
        self.pg_url = os.environ[args.pg_url_env]
        pg_info(self.pg_url)
        self.admin = 'synthetic-g7-admin-' + self.run_id
        self.request = 'synthetic-g7-request-' + self.run_id
        self.config = config_for(self.pg_url, self.run_id, self.admin, self.request)
        self.obs_prefix = self.config['observabilityRedis']['keyPrefix']
        self.env = {key: value for key, value in os.environ.items() if not key.startswith(('CLAUDE_POOL_', 'GEMINI_', 'GOOGLE_', 'ANTHROPIC_'))
                    and key not in ('PGOPTIONS', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'http_proxy', 'https_proxy', 'all_proxy', 'NODE_OPTIONS', 'CLAUDECODE')}
        temp = self.prep / 'temp'
        temp.mkdir(mode=0o700)
        self.env.update(TMPDIR=str(temp), PYTHONDONTWRITEBYTECODE='1', NO_PROXY='127.0.0.1,localhost',
                        no_proxy='127.0.0.1,localhost', RUST_LOG='info', RUST_MIN_STACK='8388608')
        self.schema_owned = self.container_owned = self.namespace_owned = False
        self.container_id = None
        self.processes = []
        self.log_files = []
        self.http_events = []
        self.report = {'runId': self.run_id, 'schema': self.schema, 'binary': str(args.binary),
                       'sha256': args.sha256, 'gateway': f'http://127.0.0.1:{PORT}',
                       'mock': f'http://127.0.0.1:{MOCK_PORT}', 'output': str(self.parent),
                       'mode': 'real installed SDK/CLI against synthetic local upstream',
                       'cleanup': [], 'matrixOracleUnchanged': True}
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())

    def command(self, args, **kwargs):
        return subprocess.run(args, cwd=ROOT, env=self.env, check=kwargs.pop('check', True), timeout=kwargs.pop('timeout', 30), **kwargs)

    def sql(self, statement):
        result = self.command(['docker', 'exec', '-i', PG_CONTAINER, 'psql', '-U', 'claude_pool',
            '-d', 'claude_pool_test', '-X', '-Atq', '-v', 'ON_ERROR_STOP=1'], input=statement+'\n', capture_output=True, text=True)
        return result.stdout.strip()

    def redis(self, *parts, container=OBS_CONTAINER, database=13):
        result = self.command(['docker', 'exec', container, 'redis-cli', '--raw', '-n', str(database), *map(str, parts)],
                              capture_output=True, text=True)
        require(not result.stdout.startswith(('ERR ', 'WRONGTYPE ', 'NOAUTH ')), 'Redis command failed')
        return result.stdout.rstrip('\n')

    def dependency_identity(self, name, internal, external):
        output = self.command(['docker', 'inspect', '--format', '{{json .State.Running}} {{json .NetworkSettings.Ports}}', name], capture_output=True, text=True).stdout
        state, ports = output.split(' ', 1)
        require(json.loads(state) is True, 'dedicated container not running')
        bindings = json.loads(ports).get(str(internal)+'/tcp') or []
        require(any(item.get('HostPort') == str(external) and item.get('HostIp') in ('127.0.0.1', '0.0.0.0', '::') for item in bindings),
                'dedicated container loopback port mismatch')
        return {'container': name, 'port': external, 'running': True}

    def namespace_keys(self):
        cursor, keys = '0', set()
        for _ in range(10000):
            cursor, batch = parse_scan(self.redis('SCAN', cursor, 'MATCH', self.obs_prefix+':*', 'COUNT', 200))
            require(all(key.startswith(self.obs_prefix+':') for key in batch), 'Redis returned foreign namespace')
            keys.update(batch)
            if cursor == '0':
                return sorted(keys)
        raise RuntimeError('bounded namespace SCAN did not converge')

    def http(self, path, payload=None, method='GET', admin=True, mock=False):
        port = MOCK_PORT if mock else PORT
        headers = {'content-type': 'application/json'}
        if admin:
            headers['x-api-key'] = self.admin
        if mock:
            headers['x-g7-control-key'] = self.admin
        raw = None if payload is None else json.dumps(payload).encode()
        request = urllib.request.Request(f'http://127.0.0.1:{port}'+path, data=raw, method=method, headers=headers)
        try:
            with self.opener.open(request, timeout=20) as response:
                body = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            body, status = error.read(), error.code
        try:
            body_json = redact(json.loads(body))
        except (ValueError, UnicodeError):
            body_json = None
        self.http_events.append({'method': method, 'path': path, 'status': status,
                                 'responseSha256': hashlib.sha256(body).hexdigest(), 'bytes': len(body), 'response': body_json})
        require(200 <= status < 300, 'HTTP preparation failed: '+method+' '+path+' status '+str(status))
        return json.loads(body)

    def wait_ready(self, process, path, mock=False):
        deadline = time.monotonic()+60
        while time.monotonic()<deadline:
            require(process.poll() is None, 'owned process exited before ready')
            try:
                self.http(path, admin=False, mock=mock)
                return
            except (OSError, ValueError):
                time.sleep(.2)
        raise RuntimeError('owned readiness deadline')

    def start_process(self, name, command):
        log = (self.prep/(name+'.log')).open('w')
        self.log_files.append(log)
        process = subprocess.Popen(command, cwd=self.prep, env=self.env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        self.processes.append((name, process))
        self.report[name+'Pid'] = process.pid
        return process

    def run(self):
        for port in (PORT, MOCK_PORT, BUSINESS_PORT):
            with socket.socket() as sock:
                sock.bind(('127.0.0.1', port))
        self.report['dependencies'] = [self.dependency_identity(PG_CONTAINER, 5432, 35432), self.dependency_identity(OBS_CONTAINER, 6379, 36379)]
        require(self.sql("SELECT count(*) FROM pg_namespace WHERE nspname='"+self.schema+"'") == '0', 'schema already exists')
        require(not self.namespace_keys(), 'new observability Redis namespace must be empty')
        self.namespace_owned = True
        self.sql('CREATE SCHEMA "'+self.schema+'" AUTHORIZATION claude_pool')
        self.schema_owned = True
        self.sql('COMMENT ON SCHEMA "'+self.schema+'" IS \''+self.ownership+'\'')
        image = self.command(['docker', 'inspect', '--format', '{{.Image}}', OBS_CONTAINER], capture_output=True, text=True).stdout.strip()
        self.container_id = self.command(['docker', 'run', '--pull=never', '-d', '--name', self.container,
            '--label', 'platform-refactor.g7.owner='+self.ownership, '-p', f'127.0.0.1:{BUSINESS_PORT}:6379', image,
            'redis-server', '--save', '', '--appendonly', 'no'], capture_output=True, text=True).stdout.strip()
        self.container_owned = True
        deadline = time.monotonic()+20
        while True:
            try:
                require(self.redis('PING', container=self.container, database=0) == 'PONG', 'owned business Redis not ready')
                break
            except Exception:
                if time.monotonic()>deadline:
                    raise
                time.sleep(.2)
        observed_id = parse_info(self.redis('INFO', 'server')).get('run_id')
        business_id = parse_info(self.redis('INFO', 'server', container=self.container, database=0)).get('run_id')
        require(observed_id and business_id and observed_id != business_id, 'business and observability Redis must be different processes')
        self.report['redisProcessesDistinct'] = True
        self.config_path.write_text(json.dumps(self.config, indent=2)+'\n')
        self.config_path.chmod(0o600)
        candidate = self.prep/'claude-pool'
        shutil.copyfile(self.args.binary, candidate)
        candidate.chmod(0o700)
        require(digest(candidate) == self.args.sha256, 'owned candidate copy hash mismatch')
        with (self.prep/'migrate.log').open('w') as log:
            self.command([str(candidate), '-c', str(self.config_path), 'maintenance', 'migrate'],
                         stdout=log, stderr=subprocess.STDOUT, timeout=120)
        node = self.command(['node', '-p', 'process.execPath'], capture_output=True, text=True).stdout.strip()
        mock = self.start_process('mock', [node, str(HERE/'sdk/upstream-mock.mjs'), '--port', str(MOCK_PORT),
            '--control-key', self.admin, '--cli-workspace', str(self.parent/'cli-workspace'), '--logs', str(self.parent/'mock-logs')])
        self.wait_ready(mock, '/__g7/events', mock=True)
        gateway = self.start_process('gateway', [str(candidate), '-c', str(self.config_path)])
        self.wait_ready(gateway, '/readyz')
        mapped = self.command(['lsof', '-nP', '-a', '-p', str(gateway.pid), '-d', 'txt', '-Fn'], capture_output=True, text=True).stdout.splitlines()
        require(any(line.startswith('n') and Path(line[1:]).resolve() == candidate.resolve() for line in mapped), 'gateway PID not mapped to copied candidate')
        self.report['mappedCandidateVerified'] = True
        self.report['accounts'] = []
        for letter in ('a', 'b'):
            item = self.http('/api/admin/accounts', account_payload(self.run_id, letter), 'POST')
            require(item.get('platform') == 'gemini' and isinstance(item.get('id'), int), 'created Gemini account identity missing')
            require(item.get('authType') == 'x_goog_api_key' and item.get('usageProjectionMode') == 'pass_through', 'account auth/projection changed')
            self.report['accounts'].append(item['id'])
        accounts = self.http('/api/admin/accounts?platform=gemini').get('accounts', [])
        require(len(accounts) == 2 and {item.get('id') for item in accounts} == set(self.report['accounts'])
                and all(item.get('baseUrl') == f'http://127.0.0.1:{MOCK_PORT}' and item.get('platform') == 'gemini' for item in accounts),
                'exact two-account mock readback failed')
        model = self.http('/api/admin/model-capabilities/manual', model_payload(), 'POST')
        require(model.get('success') is True and model.get('model') == MODEL, 'manual model creation failed')
        self.http('/api/admin/model-capabilities/'+MODEL+'/listed?platform=gemini', {'listed': True}, 'PATCH')
        models = self.http('/api/admin/model-capabilities?platform=gemini')
        require(any(item.get('platform') == 'gemini' and item.get('model') == MODEL and item.get('listed') is True
                    for item in models.get('models', [])), 'manual model listed readback failed')
        policy = configured_runtime(self.http('/api/admin/config/runtime'))
        self.http('/api/admin/config/runtime', policy, 'PUT')
        applied = self.http('/api/admin/config/runtime')
        for key in ('samePoolRetryCount', 'retryMaxAttempts', 'streamFirstOutputTimeoutSecs', 'usageProjectionCostFloorEnabled'):
            require(applied['accounts'][key] == policy['accounts'][key], 'runtime readback failed: '+key)
        routes = configured_routes(self.http('/api/admin/routes'))
        self.http('/api/admin/routes', routes, 'PUT')
        cc = next(route for route in self.http('/api/admin/routes') if route.get('prefix') == '/cc')
        require(cc['platforms']['gemini']['enabled'] and cc['cachePolicy']['cacheType'] == 'no_cache'
                and cc['reportedUsage']['enabled'] is False, '/cc Gemini route readback failed')
        results = self.parent/'results'
        args = [node, str(HERE/'sdk/matrix.mjs'), '--base-url', f'http://127.0.0.1:{PORT}/cc', '--mock-url', f'http://127.0.0.1:{MOCK_PORT}',
            '--request-key', self.request, '--admin-key', self.admin, '--cli-workspace', str(self.parent/'cli-workspace'),
            '--out', str(results), '--clients', self.args.clients, '--versions', self.args.versions]
        matrix = self.start_process('matrix', args)
        try:
            matrix.wait(timeout=self.args.timeout)
        except subprocess.TimeoutExpired:
            raise RuntimeError('SDK matrix exceeded lifecycle timeout')
        self.report['matrixExit'] = matrix.returncode
        postflight_pass = self.postflight(results)
        completeness_error = None
        try:
            self.report['caseCounts'] = matrix_summary(results, self.args.clients.split(','), self.args.versions.split(','))
            self.report['matrixComplete'] = True
        except Exception as error:
            self.report['matrixComplete'] = False
            completeness_error = str(error)
            self.report['matrixCompletenessError'] = {'errorType': type(error).__name__, 'error': completeness_error}
        require(matrix.returncode == 0, 'SDK/CLI matrix failed; retain original client results and postflight')
        require(completeness_error is None, 'matrix completeness failed: '+str(completeness_error))
        require(postflight_pass, 'real dispatch summary/overview postflight failed')
        self.report['allRequestedCasesPass'] = True

    def postflight(self, results):
        normals = successful_sdk_normals(results)
        report = {'source': 'real dispatch through SDK matrix; no direct rollup writes',
                  'successfulSdkNormal': normals, 'positiveCountsRequired': bool(normals), 'attempts': []}
        paths = {'geminiSummary': '/api/admin/usage-summary?platform=gemini',
                 'claudeSummary': '/api/admin/usage-summary?platform=claude',
                 'geminiOverview': '/api/admin/usage-dashboard/overview?timezone=UTC&range=last24h&platform=gemini'}
        deadline = time.monotonic()+30
        while True:
            snapshot, errors = {}, {}
            for name, path in paths.items():
                try:
                    snapshot[name] = self.http(path)
                except Exception as error:
                    errors[name] = {'errorType': type(error).__name__, 'error': str(error)}
            attempt = {'snapshots': snapshot, 'httpErrors': errors}
            try:
                require(not errors, 'postflight HTTP failed')
                report['counts'] = postflight_counts(snapshot['geminiSummary'], snapshot['claudeSummary'],
                                                    snapshot['geminiOverview'], bool(normals))
                report['passed'] = True
                report['attempts'].append(attempt)
                break
            except Exception as error:
                attempt['validationError'] = {'errorType': type(error).__name__, 'error': str(error)}
                report['attempts'].append(attempt)
                if time.monotonic() >= deadline:
                    report['passed'] = False
                    break
                time.sleep(1)
        self.report['postflight'] = report
        path = self.parent/'postflight.json'
        path.write_text(json.dumps(redact(report), indent=2)+'\n')
        path.chmod(0o600)
        return report['passed']

    def cleanup_step(self, resource, callback):
        try:
            callback()
            self.report['cleanup'].append({'resource': resource, 'passed': True})
        except Exception as error:
            self.report['cleanup'].append({'resource': resource, 'passed': False, 'errorType': type(error).__name__})

    def cleanup(self):
        for name, process in reversed(self.processes):
            def stop(process=process):
                rows = self.command(['ps', '-axo', 'pid=,ppid='], capture_output=True, text=True).stdout
                descendants = process_descendants(rows, process.pid)
                for pid in descendants:
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=5)
                for pid in descendants:
                    try:
                        os.kill(pid, 0)
                    except ProcessLookupError:
                        continue
                    os.kill(pid, signal.SIGKILL)
                require(process.poll() is not None, 'owned process remains alive')
            self.cleanup_step(name, stop)
        for log in self.log_files:
            log.close()
        if self.schema_owned:
            def schema():
                require(self.sql("SELECT obj_description(oid,'pg_namespace') FROM pg_namespace WHERE nspname='"+self.schema+"'") == self.ownership,
                        'schema ownership marker changed')
                self.sql('DROP SCHEMA "'+self.schema+'" CASCADE')
                require(self.sql("SELECT count(*) FROM pg_namespace WHERE nspname='"+self.schema+"'") == '0', 'schema remained')
            self.cleanup_step('schema', schema)
        if self.namespace_owned:
            def namespace():
                for _ in range(8):
                    keys = self.namespace_keys()
                    if not keys:
                        return
                    for start in range(0, len(keys), 100):
                        self.redis('UNLINK', *keys[start:start+100])
                require(not self.namespace_keys(), 'observability namespace did not converge after gateway stopped')
            self.cleanup_step('observabilityNamespace', namespace)
        if self.container_owned:
            def container():
                value = self.command(['docker', 'inspect', '--format', '{{.Id}} {{index .Config.Labels "platform-refactor.g7.owner"}}', self.container],
                                     capture_output=True, text=True).stdout.strip().split()
                require(value == [self.container_id, self.ownership], 'business container ownership changed')
                self.command(['docker', 'rm', '-f', self.container_id], capture_output=True, text=True)
            self.cleanup_step('businessRedis', container)
        def config():
            if self.config_path.exists():
                self.config_path.unlink()
            require(not self.config_path.exists(), 'config remained')
        self.cleanup_step('config', config)
        self.cleanup_step('candidateIntegrity', lambda: require(digest(self.args.binary) == self.args.sha256, 'input candidate changed'))
        self.report['listenerPostflight'] = []
        for port in (PORT, MOCK_PORT, BUSINESS_PORT):
            def port_free(port=port):
                observed = self.command(['lsof', '-nP', '-iTCP:'+str(port), '-sTCP:LISTEN', '-t'],
                                        capture_output=True, text=True, check=False)
                pids = listener_pids(observed.returncode, observed.stdout, observed.stderr)
                self.report['listenerPostflight'].append({'port': port, 'listenerPids': pids})
                require(not pids, 'listener remains; preserve PID evidence without killing unknown process')
            self.cleanup_step('port-'+str(port), port_free)
        self.report['httpPreparation'] = self.http_events
        self.report['cleanupAllPass'] = all(item['passed'] for item in self.report['cleanup'])
        self.report['allRequestedCasesPass'] = bool(self.report.get('allRequestedCasesPass') and self.report['cleanupAllPass'])
        target = self.parent/'lifecycle.json'
        target.write_text(json.dumps(redact(self.report), indent=2)+'\n')
        target.chmod(0o600)


def selfcheck():
    run_id = '012345abcdef'
    checks = []
    def check(name, condition):
        require(condition, 'selfcheck '+name)
        checks.append(name)
    pg = 'postgresql://claude_pool:<REDACTED_PASSWORD>@127.0.0.1:35432/claude_pool_test?options=old'
    config = config_for(pg, run_id, 'synthetic-admin', 'synthetic-request')
    check('schema search_path replaces old option', urllib.parse.parse_qs(urllib.parse.urlsplit(config['postgres']['url']).query)['options'] == ['-csearch_path=g7_sdk_'+run_id])
    check('Redis separate processes', config['redis']['url'] != config['observabilityRedis']['url'])
    check('Gemini auth DTO', account_payload(run_id, 'a')['authType'] == 'x_goog_api_key')
    check('account pass-through', account_payload(run_id, 'b')['usageProjectionMode'] == 'pass_through')
    check('manual listed DTO', model_payload()['listed'] is True and model_payload()['platform'] == 'gemini')
    routes = [{'prefix': '/cc', 'platforms': {'claude': {'enabled': True}}, 'cachePolicy': {}, 'features': {}}]
    changed = configured_routes(routes)
    check('enable Gemini /cc', changed[0]['platforms']['gemini']['enabled'] is True)
    check('routes input immutable', 'gemini' not in routes[0]['platforms'])
    check('route shaping disabled', changed[0]['cachePolicy']['cacheType'] == 'no_cache' and changed[0]['reportedUsage']['enabled'] is False)
    check('no listener exit1 is clear', listener_pids(1, '', '') == [])
    check('listener PID preserved', listener_pids(0, '12345\n', '') == [12345])
    try:
        listener_pids(1, '', 'permission denied')
    except ValueError:
        checks.append('listener inspection error fails closed')
    else:
        raise AssertionError('lsof error accepted')
    check('server INFO run id parse', parse_info('# Server\r\nrun_id:synthetic\r\n')['run_id'] == 'synthetic')
    check('SCAN cursor and keys parse', parse_scan('0\nkey-one\nkey-two\n') == ('0', ['key-one', 'key-two']))
    for invalid in ['/tmp/g7', '/private/tmp/g7', str(RUNTIME), str(RUNTIME/'../escape')]:
        try:
            owned_path(invalid)
        except ValueError:
            checks.append('reject path '+invalid)
        else:
            raise AssertionError(invalid)
    for invalid in ['postgres://claude_pool:<REDACTED_PASSWORD>@example.com:35432/claude_pool_test', 'postgres://claude_pool:<REDACTED_PASSWORD>@127.0.0.1:5432/claude_pool_test']:
        try:
            pg_info(invalid)
        except ValueError:
            checks.append('reject PG endpoint')
        else:
            raise AssertionError(invalid)
    # Validate the matrix aggregator using in-memory fixture reports, without files or child clients.
    class FixturePath:
        def __init__(self, value): self.value = value
        def __truediv__(self, name): return FixturePath(name)
        def read_text(self):
            if self.value == 'matrix-results.json': return json.dumps({'runs': [{'client': 'js', 'code': 0, 'signal': None}]})
            return json.dumps({'results': [{'version': 'v1', 'scenario': scenario, 'status': 'PASS'} for scenario in (
                'normal', 'stream', 'tool', 'countTokens', 'models', 'failover', 'heartbeat', 'posterror')]})
    check('HTTP preparation redacts keys', redact({'apiKey': 'secret', 'text': 'synthetic-g7-upstream-012345abcdef-a'}) == {'apiKey': '[redacted]', 'text': '[synthetic-secret]'})
    check('root is implementation worktree', (ROOT / 'Cargo.toml').is_file() and ROOT.name == '2ue_kiro.rs-platform-refactor')
    check('owned descendant tree', set(process_descendants('11 10\n12 11\n13 10\n19 1', 10)) == {11, 12, 13})
    check('strict matrix completeness', matrix_summary(FixturePath('fixture'), ['js'], ['v1']) == {'js': 8})
    class BadFixture(FixturePath):
        def __truediv__(self, name): return BadFixture(name)
        def read_text(self):
            data = json.loads(super().read_text())
            if self.value != 'matrix-results.json':
                data['results'][0]['status'] = 'FAIL'
            return json.dumps(data)
    try:
        matrix_summary(BadFixture('fixture'), ['js'], ['v1'])
    except ValueError:
        checks.append('SDK FAIL cannot become lifecycle PASS')
    else:
        raise AssertionError('SDK oracle failure was accepted')
    coverage = {'platform': 'gemini', 'generation': 1, 'totalsExact': True, 'exactFrom': '2026-12-05T00:00:00Z', 'detailAvailableFrom': '2026-12-05T00:00:00Z', 'r6SourceExact': True, 'source': 'empty_database'}
    gemini = {'platform': 'gemini', 'coverage': coverage, 'totalRequests': 2}
    claude = {'platform': 'claude', 'coverage': dict(coverage, platform='claude'), 'totalRequests': 0}
    overview = {'platform': 'gemini', 'coverage': coverage, 'totals': {'requests': 2}}
    check('real postflight public counts', postflight_counts(gemini, claude, overview, True)['geminiSummaryRequests'] == 2)
    for g, c, o in ((dict(gemini, totalRequests=0), claude, overview), (gemini, dict(claude, totalRequests=1), overview), (gemini, claude, dict(overview, platform='claude')), (gemini, claude, dict(overview, coverage=dict(coverage, totalsExact=False)))):
        try:
            postflight_counts(g, c, o, True)
        except ValueError:
            checks.append('reject invalid dispatch postflight')
        else:
            raise AssertionError('invalid postflight accepted')
    class NormalFixture(FixturePath):
        def __truediv__(self, name): return NormalFixture(name)
        def read_text(self): return json.dumps({'results': [{'scenario': 'normal', 'status': 'PASS', 'version': 'v1'}, {'scenario': 'stream', 'status': 'PASS', 'version': 'v1'}]})
    check('only SDK normal enables positive postflight', len(successful_sdk_normals(NormalFixture('fixture'))) == 2)
    source = Path(__file__).read_text()
    run_method = next(node for node in ast.parse(source).body if isinstance(node, ast.ClassDef) and node.name == 'Lifecycle')
    run_method = next(node for node in run_method.body if isinstance(node, ast.FunctionDef) and node.name == 'run')
    text = ast.get_source_segment(source, run_method)
    check('postflight precedes all matrix verdict checks', text.index('self.postflight(results)') < text.index('matrix_summary(results') < text.index("require(matrix.returncode == 0"))
    ast.parse(source)
    print(json.dumps({'mode': 'pure offline functions; no Docker/sockets/services/clients/Cargo', 'checks': len(checks), 'pass': True}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--selfcheck', action='store_true')
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--sha256')
    parser.add_argument('--output', type=owned_path)
    parser.add_argument('--pg-url-env', default='CLAUDE_POOL_TEST_POSTGRES_URL')
    parser.add_argument('--clients', default='python,js,cli')
    parser.add_argument('--versions', default='v1beta,v1')
    parser.add_argument('--timeout', type=int, default=1800)
    args = parser.parse_args()
    if args.selfcheck:
        selfcheck()
        return 0
    require(args.binary and args.sha256 and args.output, '--binary --sha256 --output required')
    args.binary = args.binary.resolve()
    require(args.binary.is_relative_to(ROOT) and args.binary.is_file() and os.access(args.binary, os.X_OK), 'binary must be an executable frozen within this worktree')
    require(re.fullmatch(r'[a-f0-9]{64}', args.sha256) and digest(args.binary) == args.sha256, 'explicit candidate SHA mismatch')
    require(args.pg_url_env in os.environ, 'explicit test PG URL environment missing')
    require(120 <= args.timeout <= 3600, 'lifecycle timeout must be 120..3600 seconds')
    clients, versions = args.clients.split(','), args.versions.split(',')
    require(len(clients) == len(set(clients)) and all(item in ('python', 'js', 'cli') for item in clients), 'invalid client subset')
    require(len(versions) == len(set(versions)) and all(item in ('v1beta', 'v1') for item in versions), 'invalid version subset')
    pg_info(os.environ[args.pg_url_env])
    os.umask(0o077)
    lifecycle = Lifecycle(args)
    exit_code = 1
    def interrupt(signum, frame):
        raise KeyboardInterrupt('signal '+str(signum))
    for signum in (signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, interrupt)
    try:
        lifecycle.run()
        exit_code = 0
    except BaseException as error:
        lifecycle.report['errorType'] = type(error).__name__
        lifecycle.report['error'] = str(error).replace(lifecycle.pg_url, '[test-pg-url]')
    finally:
        lifecycle.cleanup()
    print(json.dumps({'output': str(lifecycle.parent), 'allRequestedCasesPass': lifecycle.report.get('allRequestedCasesPass', False),
                      'cleanupAllPass': lifecycle.report.get('cleanupAllPass', False)}))
    return exit_code if lifecycle.report.get('allRequestedCasesPass') else 1


if __name__ == '__main__':
    raise SystemExit(main())
