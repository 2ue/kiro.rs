#!/usr/bin/env python3
"""Offline static and fake-HTTP checks; no sockets, processes or storage."""
import argparse
import ast
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('g2_runtime_selfcheck_subject', HERE / 'g2_runtime.py')
g2 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(g2)
CHECKS = []


def check(label, condition):
    if not condition:
        raise AssertionError(label)
    CHECKS.append({'label': label, 'status': 'passed'})


def rejects(label, function):
    try:
        function()
    except (AssertionError, ValueError, FileNotFoundError):
        check(label, True)
        return
    raise AssertionError(label)


class FakeOwned:
    def __init__(self):
        self.key, self.restricted_key = 'offline-main-key', 'offline-restricted-key'
        self.admin = 'offline-admin-key'
        self.token = 'offline'
        self.sink = SimpleNamespace(proxy_calls=[], upstream_calls=[])
        self.summary = {'checks': []}
        self.routes = [{'id': i + 1, 'prefix': prefix, 'name': prefix, 'enabled': True,
                        'modelRule': {'mode': 'allow_all', 'rules': []},
                        'accountRule': {'mode': 'allow_all', 'rules': []}}
                       for i, prefix in enumerate(['', '/cc', '/ha', '/na'])]
        self.scenarios, self.accounts = [], []
        self.events = []
        self.package = None
        self.runtime_fields = {'promptCacheMaxEntriesGlobal': 10000}
        self.invalid_scenario_imports = []

    def check(self, label, condition=True, **details):
        g2.require(condition, label)
        self.summary['checks'].append({'label': label, 'status': 'passed'})

    def create_db(self, label):
        self.events.append('create-owned-db')
        return 'offline-owned-db'

    def run_migration(self, database, iteration):
        self.events.append('official-maintenance')

    def start(self, database, migrate):
        self.events.append('start')
        self.sink.proxy_calls.append(('GET', 'redacted'))

    def stop(self):
        self.events.append('stop')

    def request(self, label, method, path, payload=None, headers=None, admin=False, status=200):
        # Shape-only Claude check, pure mock never uses the network.
        return {'object': 'list', 'data': [], 'has_more': False, 'first_id': None, 'last_id': None}, {}

    def admin_api(self, label, method, path, payload=None, status=200):
        from urllib.parse import parse_qs, urlsplit
        split = urlsplit(path)
        route, query = split.path, parse_qs(split.query)
        if route == '/routes':
            if method == 'PUT':
                candidate = copy.deepcopy(payload)
                invalid = False
                for row in candidate:
                    for platform, conf in row.get('platforms', {}).items():
                        rule = conf.get('modelRule')
                        if not rule:
                            continue
                        values = []
                        for value in rule['rules']:
                            trimmed = value.strip()
                            if '*' in trimmed.removesuffix('*'):
                                invalid = True
                            normalized = trimmed.lower().removeprefix('models/') if platform == 'gemini' else trimmed
                            if any(character.isspace() for character in normalized) or '/' in normalized:
                                invalid = True
                            values.append(normalized)
                        rule['rules'] = sorted(set(values))
                if invalid:
                    check('invalid rule mock expected HTTP400', status == 400)
                    return {'error': 'static mock'}
                for i, row in enumerate(candidate):
                    row.setdefault('id', i + 1)
                self.routes = candidate
            return copy.deepcopy(self.routes)
        if route == '/routes/effective':
            prefix = query.get('prefix', [''])[0]
            row = g2.routes_by_prefix(self.routes)[prefix]
            platforms = {}
            for platform in ['claude', 'gemini']:
                item = g2.route_platform(row, platform)
                platforms[platform] = {'enabled': row['enabled'] and item['enabled'],
                    'modelRule': item['modelRule'] if item['modelRule'] is not None else row['modelRule']}
            return {'platforms': platforms}
        if route == '/accounts' and method == 'POST':
            row = copy.deepcopy(payload) | {'id': len(self.accounts) + 1}
            self.accounts.append(row)
            return copy.deepcopy(row)
        if route.startswith('/accounts/') and route.endswith('/enabled') and method == 'POST':
            account_id = int(route.split('/')[2])
            row = next(item for item in self.accounts if item['id'] == account_id)
            row['enabled'] = payload['enabled']
            self.events.append('account enabled ' + str(payload['enabled']))
            return copy.deepcopy(row)
        if route == '/route-scenarios':
            if method == 'POST':
                row = copy.deepcopy(payload) | {'id': len(self.scenarios) + 1}
                self.scenarios.append(row)
                return copy.deepcopy(row)
            return {'scenarios': copy.deepcopy(self.scenarios)}
        if route.startswith('/route-scenarios/'):
            scenario_id = int(route.split('/')[2])
            row = next(item for item in self.scenarios if item['id'] == scenario_id)
            if method == 'PUT':
                row.update(copy.deepcopy(payload))
            if route.endswith('/preview'):
                covered = {account['platform'] for account in self.accounts if account['enabled']}
                external = {item['id']: item for item in row['content']['externalAccounts']}
                by_platform = {}
                for platform in ['claude', 'gemini']:
                    missing = []
                    for item in row['content']['routes']:
                        if not item['enabled'] or not g2.route_platform(item, platform)['enabled']:
                            continue
                        eligible = [account for account in self.accounts if account['enabled'] and account['platform'] == platform]
                        allowed = any(not (external.get(account['id'], {}).get('routeMode') == 'deny_list'
                            and item['prefix'] in external[account['id']]['routeRules']) for account in eligible)
                        if not allowed:
                            missing.append(item['prefix'])
                    by_platform[platform] = missing
                legacy = []
                for item in row['content']['routes']:
                    if not item['enabled'] or not g2.route_platform(item, 'claude')['enabled']:
                        continue
                    eligible = [account for account in self.accounts if account['platform'] == 'claude']
                    allowed = any(not (external.get(account['id'], {}).get('routeMode') == 'deny_list'
                        and item['prefix'] in external[account['id']]['routeRules']) for account in eligible)
                    if not allowed:
                        legacy.append(item['prefix'])
                return {'uncoveredExternalRoutesByPlatform': by_platform,
                    'uncoveredExternalRoutes': legacy, 'missingAccounts': [], 'unknownRoutes': []}
            return copy.deepcopy(row)
        if route == '/config/export':
            return {'formatVersion': 2, 'runtimeConfig': copy.deepcopy(self.runtime_fields) | {'routes': copy.deepcopy(self.routes)},
                'routeScenarios': copy.deepcopy(self.scenarios), 'accounts': copy.deepcopy(self.accounts),
                'modelPricing': [], 'manualModels': [], 'requestApiKeys': [{'name': 'offline', 'apiKey': self.key}]}
        if route == '/config/import':
            normalized = copy.deepcopy(payload)
            for scenario in normalized['routeScenarios']:
                for row in scenario['content']['routes']:
                    for platform, config in row.get('platforms', {}).items():
                        rule = config.get('modelRule')
                        if not rule:
                            continue
                        values = []
                        for value in rule['rules']:
                            stripped = value.strip()
                            model = stripped.lower().removeprefix('models/') if platform == 'gemini' else stripped
                            invalid = '*' in stripped.removesuffix('*') or '/' in model or any(c.isspace() for c in model)
                            if invalid:
                                check('invalid scenario mock expected HTTP400', status == 400)
                                self.invalid_scenario_imports.append(query.get('dry_run', [''])[0])
                                return {'error': 'offline fixed mock'}
                            values.append(model)
                        rule['rules'] = sorted(set(values))
            check('valid import mock expected HTTP200', status == 200)
            changes = []
            if normalized['runtimeConfig']['routes'] != self.routes or {k: v for k, v in normalized['runtimeConfig'].items() if k != 'routes'} != self.runtime_fields:
                changes.append({'kind': 'runtimeConfig'})
            if normalized['routeScenarios'] != self.scenarios:
                changes.append({'kind': 'routeScenario'})
            if query.get('dry_run') == ['false']:
                self.routes = copy.deepcopy(normalized['runtimeConfig']['routes'])
                self.runtime_fields = {k: copy.deepcopy(v) for k, v in normalized['runtimeConfig'].items() if k != 'routes'}
                self.scenarios = copy.deepcopy(normalized['routeScenarios'])
            return {'changes': changes}
        raise AssertionError('unexpected offline endpoint')

    def exported(self):
        return self.admin_api('exported', 'GET', '/config/export')


def main():
    source = (HERE / 'g2_runtime.py').read_text()
    tree = ast.parse(source)
    names = {node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.ClassDef))}
    for name in ['validate_run', 'Owned', 'gate', 'gemini', 'assert_preview', 'compact_summary', 'run',
                 'package_business_hash', 'scenario_import_gate', 'record_failure']:
        check('required callable ' + name, name in names)
    for marker in ['empty higher priority header', 'invalid platform rule rejection is atomic',
                   'Claude account cannot cover Gemini routes', 'same platform Gemini account covers Gemini routes',
                   'restart persists platform routes', 'restart persists platform scenarios',
                   'synthetic upstream requests remain zero', 'default closed generation',
                   'configuration import restores scenario route platforms', 'allowed route denies custom',
                   'invalid scenario import atomic ', 'noncanonical scenario import canonical persistence',
                   'disabled Claude preserves legacy rule coverage', 'disabled Claude is uncovered by available platform map']:
        check('required assertion ' + marker, marker in source)
    check('no build command in runner', 'cargo ' not in source and "['cargo'" not in source)
    check('no inherited proxy in HTTP client', 'urllib.request.ProxyHandler({})' in (HERE / 'owned_lifecycle.py').read_text())
    env = g2.LIFE.candidate_environment('G2_TEST_PG_PASSWORD')
    check('loopback host fixed', env['CLAUDE_POOL_HOST'] == '127.0.0.1' and env['CLAUDE_POOL_PORT'] == '19392')
    check('service proxy fixed local', all(env[key] == 'http://127.0.0.1:19393' for key in ['HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY']))
    check('CGI proxy bypass removed', 'REQUEST_METHOD' not in env)
    # Verify the copied authority is exactly the committed source plus declared fixed substitutions.
    original = __import__('subprocess').check_output(['git', 'show', g2.AUTHORITY['authority_commit'] + ':' + g2.AUTHORITY['source_path']], cwd=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor')).decode()
    for old, new in {'/tmp/platform-refactor-g1-': '/tmp/platform-refactor-g2-', 'claude_pool_g1_': 'claude_pool_g2_',
        "self.namespace = 'platform-refactor-g1-'": "self.namespace = 'platform-refactor-g2-'",
        "self.admin = 'g1-admin-'": "self.admin = 'g2-admin-'", "self.key = 'g1-request-'": "self.key = 'g2-request-'"}.items():
        original = original.replace(old, new)
    check('committed lifecycle exact fixed substitutions', original == (HERE / 'owned_lifecycle.py').read_text())
    with tempfile.TemporaryDirectory(prefix='platform-refactor-g2-static-') as temp:
        temp_path = Path(temp)
        binary = temp_path / 'frozen'; binary.write_text('synthetic inert file'); binary.chmod(0o700)
        args = SimpleNamespace(binary=binary, sha256=g2.sha(binary), repo=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor'),
            output=Path('/tmp/platform-refactor-g2-selfcheck-inert-output'), pg_user='claude_pool', pg_password_env='G2_TEST_PG_PASSWORD', psql=str(HERE / 'psql-owned'))
        with patch.dict(os.environ, {'G2_TEST_PG_PASSWORD': 'synthetic-no-network'}):
            g2.validate_run(args)
            check('valid inert frozen arguments pass validation only', True)
            for field, bad in [('sha256', '0' * 64), ('binary', Path('relative-binary')), ('output', Path('/tmp/unowned-g2')),
                               ('output', Path('/tmp/platform-refactor-g2-selfcheck-inert-output/child')), ('pg_user', 'role;bad')]:
                changed = copy.copy(args); setattr(changed, field, bad)
                rejects('reject tampered ' + field + str(len(CHECKS)), lambda: g2.validate_run(changed))
            binary.write_text('modified executable content')
            rejects('reject changed frozen executable bytes', lambda: g2.validate_run(args))
            binary.write_text('synthetic inert file')
            with patch.object(g2, 'sha', side_effect=lambda path: '0' * 64 if Path(path).name == 'owned_lifecycle.py' else hashlib.sha256(Path(path).read_bytes()).hexdigest()):
                rejects('reject lifecycle tampering', lambda: g2.validate_run(args))
            with patch.object(g2, 'sha', side_effect=lambda path: '0' * 64 if Path(path).name == 'psql-owned' else hashlib.sha256(Path(path).read_bytes()).hexdigest()):
                rejects('reject psql wrapper tampering', lambda: g2.validate_run(args))
    seen = []
    def mock_gemini(owned, label, method, path, status, word, headers=None, payload=None):
        seen.append((label, status, word))
    fake = FakeOwned()
    with patch.object(g2, 'gemini', side_effect=mock_gemini):
        g2.gate(fake)
    check('whole gate pure mock completes', len(fake.summary['checks']) >= 25)
    check('all default prefixes covered', sum(label.startswith('default closed') for label, _, _ in seen) == 20)
    check('Gemini auth matrix covered', {status for _, status, _ in seen} >= {400, 401, 403, 404, 503})
    check('restart actually invoked in mock', fake.events.count('start') == 2 and fake.events.count('stop') == 2)
    check('gate does not probe synthetic account', fake.sink.upstream_calls == [])
    primary_gemini_count = len(seen)
    check('invalid scenario dry and apply matrix covered', sorted(fake.invalid_scenario_imports) == ['false'] * 3 + ['true'] * 3)
    check('disabled Claude account restored in mock', fake.events.count('account enabled False') == 1
        and fake.events.count('account enabled True') == 1 and all(account['enabled'] for account in fake.accounts))
    failure = SimpleNamespace(summary={'status': 'running', 'checks': []})
    g2.record_failure(failure, g2.FixedCheckFailure('fixed failing business assertion'))
    check('fixed assertion failure label retained', failure.summary['checks'][-1]
        == {'label': 'fixed failing business assertion', 'status': 'failed'})
    g2.record_failure(failure, RuntimeError('raw-secret-query=http://secret.test/?key=private'))
    check('raw runtime exception detail absent', failure.summary['checks'][-1]['label'] == 'run failed RuntimeError'
        and 'private' not in json.dumps(failure.summary))
    # Counterexamples must fail if a fake server accepts illegal scenario packages or skips canonicalization.
    class AcceptsInvalidScenario(FakeOwned):
        def admin_api(self, label, method, path, payload=None, status=200):
            if path.startswith('/config/import') and status == 400:
                self.runtime_fields['promptCacheMaxEntriesGlobal'] += 1
                return {'error': 'incorrectly accepted offline write'}
            return super().admin_api(label, method, path, payload, status)
    with patch.object(g2, 'gemini', side_effect=mock_gemini):
        rejects('mutation cannot accept invalid scenario business writes', lambda: g2.gate(AcceptsInvalidScenario()))
    class OmitsScenarioNormalization(FakeOwned):
        def admin_api(self, label, method, path, payload=None, status=200):
            result = super().admin_api(label, method, path, payload, status)
            if label == 'noncanonical scenario import apply':
                self.scenarios = copy.deepcopy(payload['routeScenarios'])
            return result
    with patch.object(g2, 'gemini', side_effect=mock_gemini):
        rejects('mutation cannot omit scenario canonical persistence', lambda: g2.gate(OmitsScenarioNormalization()))
    class LegacyUsesAvailableOnly(FakeOwned):
        def admin_api(self, label, method, path, payload=None, status=200):
            result = super().admin_api(label, method, path, payload, status)
            if path.endswith('/preview'):
                result['uncoveredExternalRoutes'] = result['uncoveredExternalRoutesByPlatform']['claude']
            return result
    with patch.object(g2, 'gemini', side_effect=mock_gemini):
        rejects('mutation cannot change legacy disabled Claude semantics', lambda: g2.gate(LegacyUsesAvailableOnly()))
    fake.args = SimpleNamespace(sha256='a' * 64)
    fake.summary['status'] = 'passed'
    fake.summary['cleanup'] = {'count': 6, 'ok': True, 'checks': [{'name': str(i), 'ok': True} for i in range(6)]}
    compact = g2.compact_summary(fake)
    encoded = json.dumps(compact)
    for secret in [fake.key, fake.restricted_key, fake.admin, 'http://', 'postgresql://', 'redis://']:
        check('summary excludes private literal ' + str(len(CHECKS)), secret not in encoded)
    check('cleanup count six', compact['cleanup']['count'] == 6 and compact['cleanup']['status'] == 'passed')
    # Exercise production cleanup with mocks: success and storage failures both retain six results.
    class FakeProcess:
        def poll(self): return 0
    class FakeRedis:
        def __init__(self, fail=False): self.fail = fail; self.cleaned = []
        def cleanup_owned(self, namespace):
            self.cleaned.append(namespace)
            if self.fail: raise RuntimeError('mock Redis failure')
        def command(self, *parts): return 0
    for storage_failure in [False, True]:
        with tempfile.TemporaryDirectory(prefix='platform-refactor-g2-static-cleanup-') as temporary:
            root = Path(temporary)
            obj = g2.Owned.__new__(g2.Owned)
            obj.proc = None; obj.processes = [FakeProcess()]; obj.sink = None; obj.sink_thread = None
            obj.databases = ['claude_pool_g2_http_mock']; obj.namespace = 'platform-refactor-g2-mock'
            obj.redis = FakeRedis(storage_failure); obj.raw = root / 'raw'; obj.raw.mkdir()
            obj.output = root; obj.binary = root / 'frozen'; obj.binary.write_text('inert cleanup bytes')
            obj.args = SimpleNamespace(sha256=g2.sha(obj.binary))
            obj.summary = {'status': 'passed', 'checks': []}
            calls = []
            def mocked_psql(database, sql):
                calls.append((database, sql))
                if storage_failure: raise RuntimeError('mock PG failure')
                return '0'
            obj.psql = mocked_psql
            with patch.object(g2.LIFE, 'free_port', return_value=True):
                obj.cleanup()
            check('cleanup emits all six checks ' + str(storage_failure), obj.summary['cleanup']['count'] == 6
                and len(obj.summary['cleanup']['checks']) == 6)
            check('cleanup removes raw even after storage failure ' + str(storage_failure), not obj.raw.exists())
            check('cleanup owns database list ' + str(storage_failure), all(database == 'postgres' for database, _ in calls)
                and all('claude_pool_g2_http_mock' in sql for _, sql in calls))
            check('cleanup owns Redis namespace ' + str(storage_failure), obj.redis.cleaned == ['platform-refactor-g2-mock'])
            check('cleanup reflects storage result ' + str(storage_failure), obj.summary['cleanup']['ok'] is (not storage_failure))
    result = {'status': 'passed', 'count': len(CHECKS), 'checks': CHECKS,
        'mock_gate_count': len(fake.summary['checks']), 'mock_gemini_count': primary_gemini_count, 'dynamic_executed': False}
    destination = HERE / 'static-selfcheck.json'
    destination.write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
    destination.chmod(0o600)
    print(json.dumps({'status': 'passed', 'count': len(CHECKS), 'hash': hashlib.sha256(destination.read_bytes()).hexdigest()}))


if __name__ == '__main__':
    main()
