#!/usr/bin/env python3
"""G2 isolated HTTP gate. Only `run` starts resources; never builds."""
import argparse
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = Path(__file__).resolve().parent
AUTHORITY = json.loads((HERE / 'authority.json').read_text())
class FixedCheckFailure(AssertionError):
    def __init__(self, label):
        super().__init__(label)
        self.label = label


def require(condition, label):
    if not condition:
        raise FixedCheckFailure(label)


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':'), ensure_ascii=False)


def load_owned():
    path = HERE / 'owned_lifecycle.py'
    require(sha(path) == AUTHORITY['copied_sha256'], 'lifecycle authority hash')
    spec = importlib.util.spec_from_file_location('g2_owned_authority', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


LIFE = load_owned()


def validate_run(args):
    require(args.binary.is_absolute(), 'explicit absolute frozen executable')
    binary = args.binary.resolve(strict=True)
    require(re.fullmatch('[a-f0-9]{64}', args.sha256) is not None, 'explicit frozen SHA256')
    require(binary.is_file() and os.access(binary, os.X_OK) and sha(binary) == args.sha256,
            'frozen executable SHA256 matches')
    require(args.repo.is_absolute() and args.repo.resolve(strict=True).is_dir(), 'explicit repository')
    output = args.output
    require(output.is_absolute() and output.parent == Path('/tmp')
            and re.fullmatch('platform-refactor-g2-[a-zA-Z0-9_-]+', output.name) is not None,
            'exact owned output root')
    require(not output.exists(), 'refuse existing output')
    require(re.fullmatch('[a-z_][a-z0-9_]*', args.pg_user) is not None, 'explicit PostgreSQL role')
    require(re.fullmatch('[A-Z][A-Z0-9_]*', args.pg_password_env) is not None
            and args.pg_password_env in os.environ, 'explicit test password environment')
    require(sha(HERE / 'psql-owned') == AUTHORITY['wrapper_copied_sha256'], 'wrapper authority hash')
    require(sha(HERE / 'owned_lifecycle.py') == AUTHORITY['copied_sha256'], 'lifecycle authority hash')
    if args.psql is None:
        args.psql = str(HERE / 'psql-owned')
    require(Path(args.psql).is_absolute() and Path(args.psql).is_file()
            and os.access(args.psql, os.X_OK), 'explicit existing psql executable')


class Owned(LIFE.Owned):
    def __init__(self, args):
        super().__init__(args)
        self.summary = {'status': 'running', 'hash': args.sha256, 'checks': []}
        self.restricted_key = 'g2-restricted-' + self.token

    def config(self, database, migrate):
        value = super().config(database, migrate)
        value['requestApiKeyPolicies'] = [
            {'apiKey': self.key, 'name': 'synthetic unrestricted', 'enabled': True,
             'allowedRoutes': [], 'usageLimits': []},
            {'apiKey': self.restricted_key, 'name': 'synthetic cc only', 'enabled': True,
             'allowedRoutes': ['/cc'], 'usageLimits': []},
        ]
        value['apiKey'] = None
        value['apiKeys'] = [self.key, self.restricted_key]
        return value

    def check(self, label, condition=True, **details):
        require(condition, label)
        item = {'label': label, 'status': 'passed'}
        for key in ('count', 'hash'):
            if key in details:
                item[key] = details[key]
        self.summary['checks'].append(item)

    def request(self, label, method, path, payload=None, headers=None, admin=False, status=200):
        wire_headers = {'Content-Type': 'application/json'}
        if admin:
            wire_headers['x-api-key'] = self.admin
        if headers:
            wire_headers.update(headers)
        route = ('/api/admin' if admin else '') + path
        request = urllib.request.Request('http://127.0.0.1:19392' + route,
            data=None if payload is None else json.dumps(payload).encode(),
            headers=wire_headers, method=method)
        try:
            with self.opener.open(request, timeout=30) as response:
                code, raw, response_headers = response.status, response.read(), response.headers
        except urllib.error.HTTPError as error:
            code, raw, response_headers = error.code, error.read(), error.headers
        self.check(label + ' status', code == status, count=code)
        try:
            value = json.loads(raw)
        except ValueError:
            raise FixedCheckFailure(label + ' JSON shape') from None
        return value, response_headers

    def admin_api(self, label, method, path, payload=None, status=200):
        return self.request(label, method, path, payload, admin=True, status=status)[0]

    def exported(self):
        return self.admin_api('config export', 'GET', '/config/export?include_secrets=true')


def gemini(owned, label, method, path, status, word, headers=None, payload=None):
    value, response_headers = owned.request(label, method, path, payload, headers, status=status)
    error = value.get('error', {})
    owned.check(label + ' Google error envelope', error.get('code') == status
        and error.get('status') == word and isinstance(error.get('message'), str)
        and set(error) == {'code', 'message', 'status'})
    request_id = response_headers.get('request-id')
    owned.check(label + ' request identity headers', bool(request_id)
        and response_headers.get('x-request-id') == request_id
        and response_headers.get('x-error-id') == request_id
        and error['message'].endswith('(error id: ' + request_id + ')'))
    if 400 <= status < 500:
        owned.check(label + ' no retry header', response_headers.get('x-should-retry') == 'false')
    return value


def routes_by_prefix(routes):
    require(isinstance(routes, list), 'routes array shape')
    result = {item['prefix']: item for item in routes}
    require(len(result) == len(routes), 'routes prefixes unique')
    return result


def set_platform(route, enabled, model_rule=None):
    route['platforms'] = {'claude': {'enabled': True}, 'gemini': {'enabled': enabled}}
    if model_rule is not None:
        route['platforms']['gemini']['modelRule'] = model_rule


def route_platform(route, platform):
    value = route.get('platforms', {}).get(platform, {})
    return {'enabled': value.get('enabled', platform == 'claude'),
            'modelRule': value.get('modelRule')}


def route_business(routes):
    rows = copy.deepcopy(routes)
    for row in rows:
        row.pop('id', None)
    return sorted(rows, key=lambda row: row['prefix'])


def scenario_business(value):
    return {'name': value['name'], 'description': value.get('description'),
            'content': {'routes': route_business(value['content']['routes']),
                        'externalAccounts': value['content'].get('externalAccounts', [])}}


def package_business_hash(package):
    value = copy.deepcopy(package)
    value.pop('exportedAt', None)
    for name in ['accounts', 'routeScenarios', 'requestApiKeys']:
        require(isinstance(value.get(name), list), 'complete business collection ' + name)
        value[name].sort(key=lambda row: row['name'])
    for name in ['modelPricing', 'manualModels']:
        require(isinstance(value.get(name), list), 'complete business collection ' + name)
        value[name].sort(key=lambda row: (row['platform'], row['model']))
    require(isinstance(value.get('runtimeConfig'), dict), 'complete business runtime configuration')
    return hashlib.sha256(canonical(value).encode()).hexdigest()


def scenario_in_package(package, name):
    matches = [row for row in package['routeScenarios'] if row['name'] == name]
    require(len(matches) == 1, 'scenario package contains exactly one target')
    return matches[0]


def scenario_import_gate(owned, package, scenario_name):
    stable_hash = package_business_hash(package)
    for case, rule in [('wildcard', 'foo*bar'), ('resource path', 'tunedModels/foo'),
                       ('model whitespace', 'bad model')]:
        for dry in ['true', 'false']:
            invalid = copy.deepcopy(package)
            scenario = scenario_in_package(invalid, scenario_name)
            routes_by_prefix(scenario['content']['routes'])['/cc']['platforms']['gemini']['modelRule'] = {
                'mode': 'allow_list', 'rules': [rule]}
            invalid['runtimeConfig']['promptCacheMaxEntriesGlobal'] = (
                package['runtimeConfig'].get('promptCacheMaxEntriesGlobal', 10000) + 1)
            owned.admin_api('invalid scenario import ' + case + ' dry ' + dry,
                'POST', '/config/import?dry_run=' + dry, invalid, status=400)
            after = owned.exported()
            after_hash = package_business_hash(after)
            owned.check('invalid scenario import atomic ' + case + ' dry ' + dry,
                after_hash == stable_hash, hash=after_hash)
    normalized = copy.deepcopy(package)
    scenario = scenario_in_package(normalized, scenario_name)
    routes_by_prefix(scenario['content']['routes'])['/cc']['platforms']['gemini']['modelRule'] = {
        'mode': 'allow_list', 'rules': ['models/Foo*', 'foo*']}
    preview_report = owned.admin_api('noncanonical scenario import preview', 'POST',
        '/config/import?dry_run=true', normalized)
    owned.check('noncanonical scenario preview observes scenario difference',
        any(change['kind'] == 'routeScenario' for change in preview_report['changes']))
    owned.check('noncanonical scenario preview does not mutate',
        package_business_hash(owned.exported()) == stable_hash)
    owned.admin_api('noncanonical scenario import apply', 'POST', '/config/import?dry_run=false', normalized)
    persisted = owned.exported()
    persisted_scenario = scenario_in_package(persisted, scenario_name)
    owned.check('noncanonical scenario import canonical persistence',
        route_platform(routes_by_prefix(persisted_scenario['content']['routes'])['/cc'], 'gemini')['modelRule']
        == {'mode': 'allow_list', 'rules': ['foo*']})
    expected = copy.deepcopy(package)
    expected_scenario = scenario_in_package(expected, scenario_name)
    routes_by_prefix(expected_scenario['content']['routes'])['/cc']['platforms']['gemini']['modelRule'] = {
        'mode': 'allow_list', 'rules': ['foo*']}
    owned.check('normalized scenario import preserves other business content',
        package_business_hash(persisted) == package_business_hash(expected))
    owned.admin_api('restore original scenario package', 'POST', '/config/import?dry_run=false', package)
    owned.check('original package business fully restored',
        package_business_hash(owned.exported()) == stable_hash, hash=stable_hash)


def expect_effective(owned, prefix, enabled, inherited, gemini_rule):
    value = owned.admin_api('effective route', 'GET',
        '/routes/effective?prefix=' + urllib.parse.quote(prefix, safe=''))
    owned.check('effective platform enablement ' + (prefix or 'root'),
        value['platforms']['gemini']['enabled'] is enabled)
    owned.check('effective platform inherited rule ' + (prefix or 'root'),
        value['platforms']['claude']['modelRule'] == inherited)
    owned.check('effective platform override rule ' + (prefix or 'root'),
        value['platforms']['gemini']['modelRule'] == gemini_rule)
    return value


def preview(owned, scenario_id):
    return owned.admin_api('scenario preview', 'GET', f'/route-scenarios/{scenario_id}/preview')


def assert_preview(owned, label, value, claude, gemini_routes):
    by_platform = value.get('uncoveredExternalRoutesByPlatform', {})
    owned.check(label, set(by_platform.get('claude', [])) == set(claude)
        and set(by_platform.get('gemini', [])) == set(gemini_routes)
        and value.get('uncoveredExternalRoutes') == by_platform.get('claude')
        and value.get('missingAccounts') == [] and value.get('unknownRoutes') == [])


def gate(owned):
    database = owned.create_db('http')
    owned.run_migration(database, 1)
    proxy_before = len(owned.sink.proxy_calls)
    owned.start(database, False)
    deadline = time.monotonic() + 15
    while len(owned.sink.proxy_calls) == proxy_before and time.monotonic() < deadline:
        time.sleep(.1)
    owned.check('startup sync reached local deny proxy', len(owned.sink.proxy_calls) > proxy_before)
    routes = owned.admin_api('initial routes', 'GET', '/routes')
    indexed = routes_by_prefix(routes)
    owned.check('builtin routes initially present', set(indexed) == {'', '/cc', '/ha', '/na'})
    default_custom = copy.deepcopy(indexed[''])
    default_custom.pop('id', None)
    default_custom['prefix'], default_custom['name'] = '/dfcache/g2', 'G2 synthetic custom'
    routes.append(default_custom)
    routes = owned.admin_api('save default custom route without platform fields', 'PUT', '/routes', routes)
    indexed = routes_by_prefix(routes)
    owned.check('default custom route exists', '/dfcache/g2' in indexed)
    for item in routes:
        owned.check('Gemini initially disabled', route_platform(item, 'gemini')['enabled'] is False)
    for prefix in ['', '/cc', '/ha', '/na', '/dfcache/g2']:
        for version in ['v1', 'v1beta']:
            gemini(owned, 'default closed generation', 'POST',
                prefix + '/' + version + '/models/gemini-2.5-flash:generateContent',
                404, 'NOT_FOUND', {'x-goog-api-key': owned.key}, {})
            marker = '?key=' + urllib.parse.quote(owned.key, safe='') if version == 'v1' else ''
            gemini(owned, 'default closed model list', 'GET', prefix + '/' + version + '/models' + marker,
                404, 'NOT_FOUND')
    data, _ = owned.request('Bearer only shared model list remains Claude', 'GET', '/v1/models',
        headers={'Authorization': 'Bearer ' + owned.key})
    owned.check('Claude empty model directory exact shape', isinstance(data.get('data'), list)
        and data['data'] == [] and 'error' not in data)
    shared = {'mode': 'deny_list', 'rules': ['shared-blocked']}
    override = {'mode': 'allow_list', 'rules': ['gemini-*', 'gemini-2.5-flash']}
    indexed['']['modelRule'] = shared
    set_platform(indexed[''], True)
    indexed['/cc']['modelRule'] = shared
    set_platform(indexed['/cc'], True, {'mode': 'allow_list',
        'rules': [' MODELS/GEMINI-2.5-FLASH ', 'models/Gemini-*', 'models/gemini-2.5-flash']})
    custom = indexed['/dfcache/g2']
    custom['modelRule'] = shared
    set_platform(custom, True)
    custom['platforms']['gemini']['modelRule'] = None
    saved = owned.admin_api('save platform routes', 'PUT', '/routes', routes)
    indexed = routes_by_prefix(saved)
    owned.check('Gemini model rule canonical normalization',
        route_platform(indexed['/cc'], 'gemini')['modelRule'] == override)
    owned.check('default Claude rule untouched', indexed['/cc']['modelRule'] == shared)
    expect_effective(owned, '', True, shared, shared)
    expect_effective(owned, '/cc', True, shared, override)
    expect_effective(owned, '/dfcache/g2', True, shared, shared)
    expect_effective(owned, '/ha', False, indexed['/ha']['modelRule'], indexed['/ha']['modelRule'])
    for prefix in ['', '/cc', '/dfcache/g2']:
        for version in ['v1', 'v1beta']:
            for action in ['generateContent', 'streamGenerateContent', 'countTokens']:
                gemini(owned, 'enabled valid action unavailable', 'POST',
                    prefix + '/' + version + '/models/gemini-2.5-flash:' + action,
                    503, 'UNAVAILABLE', {'x-goog-api-key': owned.key}, {})
            for tail in ['/models', '/models/gemini-2.5-flash']:
                gemini(owned, 'enabled model query marker', 'GET',
                    prefix + '/' + version + tail + '?key=' + owned.key, 503, 'UNAVAILABLE')
    gemini(owned, 'enabled model header marker', 'GET', '/v1/models', 503, 'UNAVAILABLE',
        {'x-goog-api-key': owned.key})
    gemini(owned, 'enabled bad key', 'GET', '/v1beta/models', 401, 'UNAUTHENTICATED',
        {'x-goog-api-key': 'g2-invalid-synthetic'})
    gemini(owned, 'empty higher priority header', 'GET', '/v1/models?key=' + owned.key,
        401, 'UNAUTHENTICATED', {'x-goog-api-key': '', 'Authorization': 'Bearer ' + owned.key})
    gemini(owned, 'empty higher priority bearer', 'GET', '/v1/models?key=' + owned.key,
        401, 'UNAUTHENTICATED', {'Authorization': 'Bearer'})
    gemini(owned, 'invalid first duplicate query', 'GET', '/v1/models?key=%FF&key=' + owned.key,
        401, 'UNAUTHENTICATED')
    gemini(owned, 'empty first duplicate query', 'GET', '/v1/models?key=&key=' + owned.key,
        401, 'UNAUTHENTICATED')
    gemini(owned, 'allowed route accepts cc', 'GET', '/cc/v1beta/models?key=' + owned.restricted_key,
        503, 'UNAVAILABLE')
    gemini(owned, 'allowed route denies root', 'GET', '/v1beta/models?key=' + owned.restricted_key,
        403, 'PERMISSION_DENIED')
    gemini(owned, 'allowed route denies custom', 'GET', '/dfcache/g2/v1beta/models?key=' + owned.restricted_key,
        403, 'PERMISSION_DENIED')
    for prefix in ['/ha', '/na', '/dfcache/missing']:
        gemini(owned, 'disabled or missing route', 'GET', prefix + '/v1beta/models?key=' + owned.key,
            404, 'NOT_FOUND')
    for suffix in ['gemini:unknownAction', 'tunedModels%2Ffoo:generateContent']:
        gemini(owned, 'unsupported action or resource', 'POST', '/cc/v1/models/' + suffix,
            404, 'NOT_FOUND', {'x-goog-api-key': owned.key}, {})
    for model in ['%GG', '%00', '%FF', 'models%2F']:
        gemini(owned, 'invalid decoded model', 'POST', '/cc/v1/models/' + model + ':generateContent',
            400, 'INVALID_ARGUMENT', {'x-goog-api-key': owned.key}, {})
    stable = owned.admin_api('routes baseline before rejection', 'GET', '/routes')
    for rule in ['gem*ini', 'gemini**', 'models/gem ini', 'models/tunedModels/secret']:
        invalid = copy.deepcopy(stable)
        routes_by_prefix(invalid)['/cc']['platforms']['gemini']['modelRule']['rules'] = [rule]
        routes_by_prefix(invalid)['']['name'] = 'must-not-persist-invalid-route'
        owned.admin_api('invalid platform rule rejected', 'PUT', '/routes', invalid, status=400)
        after = owned.admin_api('routes after invalid write', 'GET', '/routes')
        owned.check('invalid platform rule rejection is atomic', after == stable)
    disabled = copy.deepcopy(stable)
    routes_by_prefix(disabled)['/cc']['enabled'] = False
    owned.admin_api('disable shared route', 'PUT', '/routes', disabled)
    gemini(owned, 'shared total off overrides Gemini on', 'GET', '/cc/v1beta/models?key=' + owned.key,
        404, 'NOT_FOUND')
    effective = owned.admin_api('disabled effective route', 'GET', '/routes/effective?prefix=%2Fcc')
    owned.check('shared total off overrides both effective platforms',
        all(effective['platforms'][platform]['enabled'] is False for platform in ['claude', 'gemini']))
    owned.admin_api('restore shared route', 'PUT', '/routes', stable)
    account = {'name': 'g2-claude-cover', 'platform': 'claude', 'authType': 'x_api_key',
        'baseUrl': 'http://127.0.0.1:19393/synthetic-upstream', 'apiKey': 'g2-synthetic-account-only',
        'enabled': True, 'headerProfile': 'generic', 'appendBetaQuery': False}
    claude = owned.admin_api('create synthetic Claude account', 'POST', '/accounts', account)
    owned.check('synthetic Claude account enabled', claude['enabled'] is True and claude['platform'] == 'claude')
    scenario_routes = copy.deepcopy(stable)
    scenario_cc = routes_by_prefix(scenario_routes)['/cc']
    scenario_cc['platforms']['gemini']['modelRule'] = {'mode': 'deny_list', 'rules': ['scenario-only']}
    scenario_request = {'name': 'g2-platform-roundtrip', 'description': 'synthetic G2 routes',
        'content': {'routes': scenario_routes, 'externalAccounts': []}}
    scenario = owned.admin_api('create platform scenario', 'POST', '/route-scenarios', scenario_request)
    scenario_id = scenario['id']
    owned.check('scenario create preserves platform rules',
        route_platform(routes_by_prefix(scenario['content']['routes'])['/cc'], 'gemini')['modelRule']
        == {'mode': 'deny_list', 'rules': ['scenario-only']})
    scenarios = owned.admin_api('list platform scenarios', 'GET', '/route-scenarios')
    matching = [row for row in scenarios['scenarios'] if row['id'] == scenario_id]
    owned.check('scenario list roundtrip', len(matching) == 1
        and scenario_business(matching[0]) == scenario_business(scenario))
    expected_gemini = ['', '/cc', '/dfcache/g2']
    assert_preview(owned, 'Claude account cannot cover Gemini routes', preview(owned, scenario_id), [], expected_gemini)
    disabled_claude = owned.admin_api('temporarily disable only Claude account', 'POST',
        f'/accounts/{claude["id"]}/enabled', {'enabled': False})
    owned.check('only Claude account temporarily disabled', disabled_claude['enabled'] is False)
    disabled_preview = preview(owned, scenario_id)
    available_by_platform = disabled_preview.get('uncoveredExternalRoutesByPlatform', {})
    expected_claude = [row['prefix'] for row in scenario['content']['routes']
        if row['enabled'] and route_platform(row, 'claude')['enabled']]
    owned.check('disabled Claude preserves legacy rule coverage',
        disabled_preview.get('uncoveredExternalRoutes') == [])
    owned.check('disabled Claude is uncovered by available platform map',
        set(available_by_platform.get('claude', [])) == set(expected_claude)
        and set(available_by_platform.get('gemini', [])) == set(expected_gemini))
    enabled_claude = owned.admin_api('restore Claude account enabled state', 'POST',
        f'/accounts/{claude["id"]}/enabled', {'enabled': True})
    owned.check('Claude account enabled state restored', enabled_claude['enabled'] is True)
    assert_preview(owned, 'restored Claude coverage matches original', preview(owned, scenario_id), [], expected_gemini)
    gemini_account = owned.admin_api('create synthetic Gemini account', 'POST', '/accounts',
        account | {'name': 'g2-gemini-cover', 'platform': 'gemini', 'authType': 'x_goog_api_key'})
    owned.check('synthetic Gemini account enabled', gemini_account['enabled'] is True
        and gemini_account['platform'] == 'gemini')
    assert_preview(owned, 'same platform Gemini account covers Gemini routes', preview(owned, scenario_id), [], [])
    total_off = copy.deepcopy(scenario_request)
    routes_by_prefix(total_off['content']['routes'])['/cc']['enabled'] = False
    owned.admin_api('scenario total route switch off', 'PUT', f'/route-scenarios/{scenario_id}', total_off)
    assert_preview(owned, 'scenario total switch removes both platform coverage requirements',
        preview(owned, scenario_id), [], [])
    owned.admin_api('restore scenario total route switch', 'PUT', f'/route-scenarios/{scenario_id}', scenario_request)
    # A scenario policy can deny only the Gemini account without allowing Claude to fill that coverage.
    restricted_scenario = copy.deepcopy(scenario_request)
    restricted_scenario['content']['externalAccounts'] = [
        {'id': gemini_account['id'], 'routeMode': 'deny_list', 'routeRules': ['/cc']}]
    scenario = owned.admin_api('update platform scenario', 'PUT', f'/route-scenarios/{scenario_id}', restricted_scenario)
    assert_preview(owned, 'Gemini scenario account rule independent', preview(owned, scenario_id), [], ['/cc'])
    package = owned.exported()
    owned.check('export runtime platforms persist', route_business(package['runtimeConfig']['routes']) == route_business(stable))
    exported_scenarios = [row for row in package['routeScenarios'] if row['name'] == scenario['name']]
    owned.check('export scenario platforms persist', len(exported_scenarios) == 1
        and scenario_business(exported_scenarios[0]) == scenario_business(scenario))
    scenario_import_gate(owned, package, scenario['name'])
    # Distinct valid data proves import really restores both runtime and scenario route payloads.
    changed = copy.deepcopy(stable)
    routes_by_prefix(changed)['/cc']['platforms']['gemini']['enabled'] = False
    owned.admin_api('mutate routes before import', 'PUT', '/routes', changed)
    mutation = copy.deepcopy(restricted_scenario)
    mutation['content']['routes'] = changed
    owned.admin_api('mutate scenario before import', 'PUT', f'/route-scenarios/{scenario_id}', mutation)
    report = owned.admin_api('preview platform configuration import', 'POST', '/config/import?dry_run=true', package)
    owned.check('preview observes runtime and scenario differences',
        any(change['kind'] == 'runtimeConfig' for change in report['changes'])
        and any(change['kind'] == 'routeScenario' for change in report['changes']))
    owned.admin_api('apply platform configuration import', 'POST', '/config/import?dry_run=false', package)
    restored = owned.exported()
    owned.check('configuration import restores runtime route platforms',
        route_business(restored['runtimeConfig']['routes']) == route_business(stable))
    restored_scenarios = [row for row in restored['routeScenarios'] if row['name'] == scenario['name']]
    owned.check('configuration import restores scenario route platforms', len(restored_scenarios) == 1
        and scenario_business(restored_scenarios[0]) == scenario_business(scenario))
    preview_stable = owned.admin_api('idempotent platform configuration preview', 'POST',
        '/config/import?dry_run=true', restored)
    owned.check('configuration import is idempotent', preview_stable['changes'] == [])
    before_routes = owned.admin_api('routes before restart', 'GET', '/routes')
    before_scenarios = owned.admin_api('scenarios before restart', 'GET', '/route-scenarios')
    owned.stop()
    owned.start(database, False)
    after_routes = owned.admin_api('routes after restart', 'GET', '/routes')
    after_scenarios = owned.admin_api('scenarios after restart', 'GET', '/route-scenarios')
    owned.check('restart persists platform routes', route_business(before_routes) == route_business(after_routes),
        hash=hashlib.sha256(canonical(route_business(after_routes)).encode()).hexdigest())
    owned.check('restart persists platform scenarios',
        sorted([scenario_business(row) for row in before_scenarios['scenarios']], key=lambda row: row['name'])
        == sorted([scenario_business(row) for row in after_scenarios['scenarios']], key=lambda row: row['name']),
        count=len(after_scenarios['scenarios']))
    gemini(owned, 'restarted Gemini enabled route', 'GET', '/cc/v1beta/models?key=' + owned.key,
        503, 'UNAVAILABLE')
    assert_preview(owned, 'restart preserves per-platform preview',
        preview(owned, restored_scenarios[0]['id']), [], ['/cc'])
    owned.check('synthetic upstream requests remain zero', len(owned.sink.upstream_calls) == 0, count=0)
    owned.stop()


def compact_summary(owned):
    cleanup = owned.summary.get('cleanup', {})
    return {'status': owned.summary['status'], 'hash': owned.args.sha256,
        'count': len(owned.summary['checks']), 'checks': owned.summary['checks'],
        'network': {'count': len(owned.sink.proxy_calls) if owned.sink else 0,
                    'checks': [{'label': 'synthetic upstream requests',
                                'count': len(owned.sink.upstream_calls) if owned.sink else 0,
                                'status': 'passed' if not owned.sink or not owned.sink.upstream_calls else 'failed'}]},
        'cleanup': {'count': cleanup.get('count', 0), 'status': 'passed' if cleanup.get('ok') else 'failed',
            'checks': [{'label': item['name'], 'status': 'passed' if item['ok'] else 'failed'}
                       for item in cleanup.get('checks', [])]}}


def record_failure(owned, error):
    owned.summary['status'] = 'failed'
    label = error.label if isinstance(error, FixedCheckFailure) else 'run failed ' + type(error).__name__
    owned.summary['checks'].append({'label': label, 'status': 'failed'})


def run(args):
    validate_run(args)
    owned = None
    handlers = {}
    try:
        owned = Owned(args)
        def signal_exit(signum, frame):
            raise KeyboardInterrupt()
        for signum in [signal.SIGTERM, signal.SIGINT]:
            handlers[signum] = signal.signal(signum, signal_exit)
        owned.preflight()
        gate(owned)
        owned.summary['status'] = 'passed'
    except BaseException as error:
        if owned is None:
            # Constructor cannot acquire external resources; remove only this validated fresh output.
            import shutil
            shutil.rmtree(args.output, ignore_errors=True)
            raise
        record_failure(owned, error)
    finally:
        if owned is not None:
            for signum in handlers:
                signal.signal(signum, signal.SIG_IGN)
            # The committed lifecycle performs all six checks and removes raw evidence first.
            owned.cleanup()
            summary = compact_summary(owned)
            path = owned.output / 'summary.json'
            path.write_text(json.dumps(summary, ensure_ascii=False, indent=2) + '\n')
            path.chmod(0o600)
        for signum, handler in handlers.items():
            signal.signal(signum, handler)
    print(json.dumps({'status': summary['status'], 'count': summary['count'], 'hash': args.sha256}))
    return 0 if summary['status'] == 'passed' else 1


def parser():
    command = argparse.ArgumentParser(description=__doc__)
    command.add_argument('--repo', type=Path,
        default=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor'))
    subcommands = command.add_subparsers(dest='command', required=True)
    dynamic = subcommands.add_parser('run')
    dynamic.add_argument('--binary', type=Path, required=True)
    dynamic.add_argument('--sha256', required=True)
    dynamic.add_argument('--output', type=Path, required=True)
    dynamic.add_argument('--pg-user', default='claude_pool')
    dynamic.add_argument('--pg-password-env', default='G2_TEST_PG_PASSWORD')
    dynamic.add_argument('--psql')
    return command


if __name__ == '__main__':
    try:
        raise SystemExit(run(parser().parse_args()))
    except Exception as error:
        print(json.dumps({'status': 'failed', 'label': 'preflight ' + type(error).__name__}))
        raise SystemExit(1)
