#!/usr/bin/env python3
"""Run the existing A13 six-case runner with one disposable, owned local proxy."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
import urllib.request
import urllib.parse

import usage_association as association
import urllib.error
import uuid

HERE = Path(__file__).resolve().parent
RUNTIME_ROOT = HERE.parent.parent / 'runtime'

def owned_path(value):
    path = Path(value).resolve()
    if not path.is_relative_to(RUNTIME_ROOT) or path == RUNTIME_ROOT:
        raise ValueError('path must be owned under worktree G7 runtime')
    return path
REPO = Path('<ORIGINAL_WORKTREE>')
PG = 'platform-refactor-test-pg'
REDIS = 'platform-refactor-test-redis'
PORT, MOCK_PORT, PG_PORT, REDIS_PORT, REDIS_DB = 19391, 39191, 35432, 36379, 13
ADMIN = 'synthetic-a13-admin'
MODEL = 'claude-sonnet-4-20250514'
HTTP_EVENTS = []


def digest(value):
    return hashlib.sha256(value if isinstance(value, bytes) else str(value).encode()).hexdigest()


def cli_package_identity(sha256, version, explicit, evidence):
    expected_version = str(evidence.get('package_version', '')) + ' (Claude Code)'
    return bool(explicit and sha256 == evidence.get('native_binary_sha256')
                and version == expected_version)


def redact_excerpt(value, owned_directory):
    text = bytes(value).decode(errors='replace') if isinstance(value, (bytes, bytearray)) else str(value)
    text = text.replace(str(owned_directory), '<owned-directory>')
    for token in ('synthetic-a13-client', 'synthetic-a13-admin',
                  'synthetic-a13-account-a', 'synthetic-a13-account-b', 'claude_pool_test'):
        text = text.replace(token, '<synthetic-secret>')
    text = re.sub(r'(?i)(Bearer\s+|(?:api[_-]?key|token|password)[\s"\x27:=]+)[^\s,"\x27}]+',
                  r'\1<redacted>', text)
    text = re.sub(r'\bsk-[A-Za-z0-9_-]+', '<redacted-key>', text)
    text = re.sub(r'(?i)(postgres(?:ql)?://)[^@\s]+@', r'\1<redacted>@', text)
    return text[:8192]


def redact_tree(value, owned_directory):
    if isinstance(value, str):
        return redact_excerpt(value, owned_directory)
    if isinstance(value, list):
        return [redact_tree(item, owned_directory) for item in value[:10]]
    if isinstance(value, dict):
        return {key: redact_tree(item, owned_directory) for key, item in value.items()}
    return value


class DiagnosticStream:
    def __init__(self, stream):
        self.stream = stream
        self.prefix = bytearray()
        self.tail = bytearray()

    def read(self, size):
        chunk = self.stream.read(size)
        self.prefix.extend(chunk[:max(0, 4096 - len(self.prefix))])
        self.tail.extend(chunk)
        if len(self.tail) > 8192:
            del self.tail[:-8192]
        return chunk

    def close(self):
        self.stream.close()


def run(command, *, timeout=20, check=True, input=None):
    result = subprocess.run(command, input=input, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError('command failed: ' + Path(command[0]).name + ' (' + str(result.returncode) + ')')
    return result


def write_json(path, value):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(value, stream, indent=2, ensure_ascii=False)
        stream.write('\n')


def port_free(port):
    result = run(['lsof', '-nP', '-iTCP:' + str(port), '-sTCP:LISTEN', '-t'], check=False)
    if result.returncode not in (0, 1) or result.stderr.strip():
        raise RuntimeError('cannot determine LISTEN ownership for port ' + str(port))
    return not result.stdout.strip()


def container_identity(name, internal_port, host_port):
    # Select fields inside docker; never emit the container's environment or credentials.
    item = json.loads(run(['docker', 'inspect', '--format',
                           '{{json .State.Running}} {{json .NetworkSettings.Ports}}', name]).stdout.decode()
                      .split(' ', 1)[1])
    running = run(['docker', 'inspect', '--format', '{{.State.Running}}', name]).stdout.strip() == b'true'
    bindings = item.get(str(internal_port) + '/tcp') or []
    if not running or not any(binding['HostPort'] == str(host_port) and
                              binding['HostIp'] in ('127.0.0.1', '0.0.0.0', '::')
                              for binding in bindings):
        raise RuntimeError('dedicated container/port identity mismatch: ' + name)
    return {'container': name, 'internal_port': internal_port, 'host_port': host_port, 'running': True}


def sql(statement):
    return run(['docker', 'exec', '-i', PG, 'psql', '-X', '-U', 'claude_pool', '-d',
                'postgres', '-v', 'ON_ERROR_STOP=1', '-Atq'], input=(statement + '\n').encode()).stdout.decode().strip()


def redis(*args):
    return run(['docker', 'exec', REDIS, 'redis-cli', '--raw', '-n', str(REDIS_DB), *map(str, args)]).stdout.decode().strip()


def http(path, payload=None, method=None, admin=False):
    data = None if payload is None else json.dumps(payload).encode()
    headers = {'content-type': 'application/json'}
    if admin:
        headers['x-api-key'] = ADMIN
    request = urllib.request.Request('http://127.0.0.1:' + str(PORT) + path,
                                     data=data, method=method, headers=headers)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    started = time.monotonic()
    query = urllib.parse.urlsplit(path)
    safe_path = query.path + ('?requestId=<sha256:' + digest(urllib.parse.parse_qs(query.query)['requestId'][0]) + '>'
                              if 'requestId' in urllib.parse.parse_qs(query.query) else ('?' + query.query if query.query else ''))
    event = {'method': request.get_method(), 'path': safe_path,
             'request_body_sha256': digest(data or b''), 'request_body_bytes': len(data or b'')}
    try:
        with opener.open(request, timeout=10) as response:
            event['status'] = response.status
            return json.load(response)
    except urllib.error.HTTPError as error:
        raw = error.read(4097)
        event.update(status=error.code,
                     error_body=redact_excerpt(raw[:4096], '<no-owned-path>'),
                     error_body_truncated=len(raw) > 4096,
                     url='http://127.0.0.1:' + str(PORT) + safe_path)
        raise RuntimeError('owned HTTP request failed: ' + json.dumps(event, ensure_ascii=False)) from error
    finally:
        event['elapsed_seconds'] = time.monotonic() - started
        HTTP_EVENTS.append(event)


def wait_ready(process, url):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError('owned child exited before readiness')
        try:
            with opener.open(url, timeout=1) as response:
                if response.status == 200:
                    return
        except (OSError, ValueError):
            pass
        time.sleep(0.5)
    raise RuntimeError('owned child readiness deadline exceeded')


def process_sample(process):
    sample = {'pid': process.pid, 'alive': process.poll() is None}
    if not sample['alive']:
        return sample
    rss = run(['ps', '-o', 'rss=', '-p', str(process.pid)], check=False)
    sample['rss_kib'] = int(rss.stdout.strip()) if rss.returncode == 0 and rss.stdout.strip().isdigit() else None
    files = run(['lsof', '-nP', '-a', '-p', str(process.pid), '-F', 'fnt'], check=False)
    entries, current = [], None
    for line in files.stdout.decode(errors='replace').splitlines():
        if line.startswith('f'):
            if current is not None:
                entries.append(current)
            current = {'fd': line[1:]}
        elif current is not None and line[:1] in ('n', 't'):
            current[line[0]] = line[1:]
    if current is not None:
        entries.append(current)
    counts = dict(downstream=0, upstream=0, db=0, other=0)
    for entry in entries:
        if entry['fd'].isdigit():
            name = entry.get('n', '')
            if entry.get('t') not in ('IPv4', 'IPv6'):
                counts['other'] += 1
            elif re.search(r':19391(?:->|$)', name):
                counts['downstream'] += 1
            elif re.search(r'->[^ ]*:39191$', name):
                counts['upstream'] += 1
            elif re.search(r'->[^ ]*:(?:35432|36379)$', name):
                counts['db'] += 1
            else:
                counts['other'] += 1
    sample.update(fd_count=sum(counts.values()), fd_by_kind=counts,
                  lsof_sha256=digest(files.stdout), lsof_exit_code=files.returncode)
    return sample


def usage_sanitized(records):
    result = []
    for item in records:
        row = {key: item.get(key) for key in (
            'createdAt', 'platform', 'endpoint', 'stream', 'model', 'status', 'usageSource',
            'totalInputTokens', 'compatInputTokens', 'billableInputTokens', 'outputTokens',
            'cacheReadInputTokens', 'cacheCreationInputTokens', 'durationMs', 'usageProjectionApplied')}
        row['request_id_sha256'] = digest(item.get('id', ''))
        row['account_id_sha256'] = digest(item.get('accountId', ''))
        row['account_label_sha256'] = digest(item.get('accountName', ''))
        row['attempts'] = [{**{key: attempt.get(key) for key in (
            'attempt', 'outboundModel', 'status', 'action', 'durationMs', 'errorType')},
            'pool_id_sha256': digest(attempt.get('poolId', '')),
            'pool_label_sha256': digest(attempt.get('poolName', '')),
            'error_message_sha256': digest(attempt.get('errorMessage', ''))}
            for attempt in item.get('externalAttempts', [])]
        row['inference_attempts'] = (item.get('latencyTrace') or {}).get('inferenceAttempts')
        result.append(row)
    return result


def stop_owned(process):
    if process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=35)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
    return {'pid': process.pid, 'exit_code': process.returncode, 'alive': process.poll() is None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, help='absolute explicitly frozen executable path')
    parser.add_argument('--sha256', required=True, help='expected SHA256 of frozen executable')
    parser.add_argument('--api-schema', required=True, choices=('platform-refactor', 'claude-v1.0.19'),
                        help='explicitly selected management response schema; never inferred from missing fields')
    parser.add_argument('--runtime-root', required=True, type=owned_path, help='fresh run parent under worktree G7 runtime')
    parser.add_argument('--cli', required=True, help='absolute native Claude executable; requires --cli-sha256')
    parser.add_argument('--cli-sha256', required=True, help='expected native Claude executable SHA256; requires --cli')
    args = parser.parse_args()
    binary = Path(args.binary).resolve()
    if binary.is_relative_to('/private/tmp') or binary.is_relative_to('/tmp'):
        parser.error('binary must be copied into the worktree before execution')
    if not binary.is_absolute() or not binary.is_file() or not os.access(binary, os.X_OK):
        parser.error('binary must be an absolute executable file')
    if not re.fullmatch('[a-f0-9]{64}', args.sha256) or digest(binary.read_bytes()) != args.sha256:
        parser.error('explicit frozen binary SHA256 mismatch')
    if bool(args.cli) != bool(args.cli_sha256):
        parser.error('--cli and --cli-sha256 must be supplied together')
    if args.cli:
        cli_path = Path(args.cli).resolve()
        if cli_path.is_relative_to('/private/tmp') or cli_path.is_relative_to('/tmp'):
            parser.error('CLI must be copied into the worktree before execution')
        if not cli_path.is_absolute() or not cli_path.is_file() or not os.access(cli_path, os.X_OK):
            parser.error('--cli must be an absolute executable file')
        if not re.fullmatch('[a-f0-9]{64}', args.cli_sha256) or digest(cli_path.read_bytes()) != args.cli_sha256:
            parser.error('explicit native Claude executable SHA256 mismatch')
    cli = str(Path(args.cli).resolve()) if args.cli else shutil.which('claude')
    if not cli:
        parser.error('Claude executable not found; use --cli with --cli-sha256')
    for tool in ('docker', 'node', 'lsof', 'ps'):
        if not shutil.which(tool):
            parser.error('required installed tool missing: ' + tool)
    binary_version = run([str(binary), '--version'], timeout=10).stdout.decode().strip()
    if args.api_schema == 'claude-v1.0.19' and binary_version != 'claude-pool 1.0.19':
        parser.error('claude-v1.0.19 schema requires frozen binary version claude-pool 1.0.19')
    os.umask(0o077)
    tag = uuid.uuid4().hex[:16]
    db = 'claude_pool_r9_cli_' + tag
    prefix = 'platform-refactor-r9-cli-' + tag
    ownership = 'a13-owned-' + tag
    args.runtime_root.mkdir(parents=True, exist_ok=False, mode=0o700)
    directory = Path(tempfile.mkdtemp(prefix='g7-claude-owned-', dir=args.runtime_root))
    output = Path(tempfile.mkdtemp(prefix='g7-claude-evidence-', dir=args.runtime_root))
    directory.chmod(0o700)
    output.chmod(0o700)
    processes, log_files, cli_processes, accounts, cases = [], [], [], [], []
    database_created = False
    redis_owned = False
    report = {'scope': 'real_claude_cli_with_controlled_synthetic_upstream',
              'not_proven': ['real_upstream_compatibility', '1.0.19_baseline_equivalence',
                             'signed_thinking', 'real_subscription_or_Gemini_accounts'],
              'frozen_binary_path': str(binary), 'expected_binary_sha256': args.sha256,
              'binary_version': binary_version, 'management_schema': args.api_schema,
              'baseline_source_commit': '6ed4599d6a5f862fdbd1c629693d2a0958e095b0' if args.api_schema == 'claude-v1.0.19' else None,
              'account_schema_checks': [],
              'database': db, 'redis_db': REDIS_DB, 'key_prefix': prefix,
              'proxy_port': PORT, 'mock_port': MOCK_PORT, 'cases': cases,
              'admin_http_events': HTTP_EVENTS}

    def interrupt(signum, frame):
        raise KeyboardInterrupt('signal ' + str(signum))

    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, interrupt)

    try:
        if not port_free(PORT) or not port_free(MOCK_PORT):
            raise RuntimeError('owned proxy/mock port occupied; no existing process was touched')
        report['dependency_identity'] = [container_identity(PG, 5432, PG_PORT),
                                          container_identity(REDIS, 6379, REDIS_PORT)]
        if redis('DBSIZE') != '0':
            raise RuntimeError('dedicated Redis DB13 not empty; no keys were deleted')
        if sql("SELECT count(*) FROM pg_database WHERE datname='" + db + "';") != '0':
            raise RuntimeError('generated exclusive database already exists')
        # A failed CREATE never authorizes DROP of an existing database.
        sql('CREATE DATABASE ' + db + ';')
        database_created = True
        sql("COMMENT ON DATABASE " + db + " IS '" + ownership + "';")
        redis_owned = True
        config = dict(host='127.0.0.1', port=PORT, apiKey='synthetic-a13-client', adminApiKey=ADMIN,
                      postgres=dict(url=f'postgres://claude_pool:<REDACTED_PASSWORD>@127.0.0.1:{PG_PORT}/{db}',
                                    maxConnections=10, usageMaxConnections=6),
                      redis=dict(url=f'redis://127.0.0.1:{REDIS_PORT}/{REDIS_DB}', keyPrefix=prefix),
                      observabilityRedis=dict(url=None, keyPrefix=prefix + '-observability'),
                      proxyUrl=None, compatProfile='claude-code', usageRecordLimit=10000)
        write_json(directory / 'config.json', config)
        executable = directory / 'claude-pool'
        shutil.copyfile(binary, executable)
        executable.chmod(0o700)
        if digest(executable.read_bytes()) != args.sha256:
            raise RuntimeError('owned binary copy SHA256 mismatch')
        env = {key: os.environ[key] for key in ('PATH', 'LANG', 'LC_ALL', 'TMPDIR', 'SHELL') if key in os.environ}
        capture_root = directory / 'capture'
        temp_root = directory / 'temp'
        temp_root.mkdir(mode=0o700)
        env.update(TMPDIR=str(temp_root), A13_RUNTIME_ROOT=str(RUNTIME_ROOT), RUST_LOG='info', RUST_MIN_STACK='8388608', CLAUDE_POOL_CAPTURE_DIR=str(capture_root),
                   NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')
        node = run([shutil.which('node'), '-p', 'process.execPath']).stdout.decode().strip()
        mock_log = open(directory / 'mock.log', 'wb')
        log_files.append(mock_log)
        mock = subprocess.Popen([node, str(HERE / 'cli-controlled-upstream.mjs')],
                                cwd=directory, env={**env, 'A13_MOCK_PORT': str(MOCK_PORT)},
                                stdout=mock_log, stderr=subprocess.STDOUT, start_new_session=True)
        processes.append(('mock', mock))
        wait_ready(mock, f'http://127.0.0.1:{MOCK_PORT}/__a13')
        proxy_log = open(directory / 'proxy.log', 'wb')
        log_files.append(proxy_log)
        proxy = subprocess.Popen([str(executable), '-c', str(directory / 'config.json')],
                                 cwd=directory, env=env, stdout=proxy_log,
                                 stderr=subprocess.STDOUT, start_new_session=True)
        processes.append(('proxy', proxy))
        wait_ready(proxy, f'http://127.0.0.1:{PORT}/readyz')
        report['proxy_process'] = {'pid': proxy.pid, 'executable_path': str(executable),
                                   'sha256': digest(executable.read_bytes()),
                                   'command_sha256': digest(run(['ps', '-o', 'command=', '-p', str(proxy.pid)]).stdout)}
        mapped = run(['lsof', '-nP', '-a', '-p', str(proxy.pid), '-d', 'txt', '-Fn']).stdout.decode().splitlines()
        if not any(line.startswith('n') and Path(line[1:]).resolve() == executable.resolve()
                   for line in mapped):
            raise RuntimeError('owned PID does not map the copied frozen executable')
        report['proxy_process']['mapped_executable_verified'] = True
        report['mock_process'] = {'pid': mock.pid, 'node_path': node,
                                  'script_sha256': digest((HERE / 'cli-controlled-upstream.mjs').read_bytes())}
        for letter in ('a', 'b'):
            account = http('/api/admin/accounts', dict(
                name='synthetic-a13-account-' + letter,
                baseUrl=f'http://127.0.0.1:{MOCK_PORT}', apiKey='synthetic-a13-account-' + letter,
                authType='x_api_key', headerProfile='generic', enabled=True, priority=0,
                maxConcurrentRequests=8, usageProjectionMode='pass_through',
                rawUsageSource='upstream_last', supportedModels=[MODEL],
                overrides=dict(requestTimeoutSecs=180, streamRequestTimeoutSecs=180,
                               streamIdleTimeoutSecs=120, streamFirstOutputTimeoutSecs=120)),
                method='POST', admin=True)
            if account.get('usageProjectionMode') != 'pass_through':
                raise RuntimeError('synthetic account create did not retain required projection')
            if args.api_schema == 'platform-refactor':
                if account.get('platform') != 'claude':
                    raise RuntimeError('platform-refactor account must explicitly report platform=claude')
            elif 'platform' in account:
                raise RuntimeError('claude-v1.0.19 account unexpectedly reports a platform field')
            report['account_schema_checks'].append({
                'account_id_sha256': digest(account['id']), 'schema': args.api_schema,
                'platform_field_present': 'platform' in account,
                'platform_value': account.get('platform'), 'projection': account['usageProjectionMode']})
            accounts.append(account['id'])
        current = http('/api/admin/config/runtime', admin=True)
        policy = current['accounts']
        policy.update(enabled=True, samePoolRetryCount=0, retryMaxAttempts=4,
                      retryStatusCodes=[500, 502, 503, 504], retryOnNetworkError=True,
                      globalMaxConcurrentRequests=32, maxQueuedRequests=64,
                      capacityMode='wait', dispatchMaxWaitSecs=120, requestTimeoutSecs=180,
                      streamRequestTimeoutSecs=180, streamIdleTimeoutSecs=120,
                      streamFirstOutputTimeoutSecs=120, usageProjectionUpliftPercent=0,
                      usageProjectionCostFloorEnabled=False, usageProjectionOutputUpliftMinTokens=0,
                      usageProjectionOutputUpliftPercent=0, qualityAwareSchedulingEnabled=False)
        http('/api/admin/config/runtime', dict(accounts=policy,
             requestAdmission=dict(rpm=0, maxConcurrentRequests=0, maxQueuedRequests=0, queueTimeoutMs=0),
             streamPreOutputHoldSecs=0, inferenceUpstreamMaxAttempts=4), method='PUT', admin=True)
        applied = http('/api/admin/config/runtime', admin=True)
        for key in ('samePoolRetryCount', 'requestTimeoutSecs', 'streamRequestTimeoutSecs',
                    'streamIdleTimeoutSecs', 'streamFirstOutputTimeoutSecs'):
            if applied['accounts'][key] != policy[key]:
                raise RuntimeError('runtime policy readback mismatch: ' + key)
        report['applied_accounts_policy'] = {key: applied['accounts'][key] for key in policy}
        routes = http('/api/admin/routes', admin=True)
        for route in routes:
            if route['prefix'] == '/cc':
                route['cachePolicy']['cacheType'] = 'no_cache'
                route['reportedUsage']['enabled'] = False
                route['features'] = dict(historySanitize=False, thinkingModelName=False,
                                         thinkingTrigger='off', payloadShaping=dict(enabled=False),
                                         payloadGuard=dict(enabled=False), reasoningCompat=None,
                                         missingMaxTokens=None, imageProcessing=None)
                route['promptInjection'] = {name: dict(enabled=False) for name in (
                    'taskQuality', 'languageConstraint', 'custom', 'identityPrompt')}
        http('/api/admin/routes', routes, method='PUT', admin=True)
        cc = next(route for route in http('/api/admin/routes', admin=True) if route['prefix'] == '/cc')
        if cc['cachePolicy']['cacheType'] != 'no_cache' or cc['reportedUsage']['enabled']:
            raise RuntimeError('owned /cc route shaping-disable readback mismatch')
        report['owned_cc_route'] = cc
        report['ready_before'] = http('/readyz')
        report['resources_before'] = process_sample(proxy)
        spec = importlib.util.spec_from_file_location('a13_matrix', HERE / 'run_cli_matrix.py')
        matrix = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(matrix)
        # Capture actual CLI handles from the existing runner for interruption cleanup.
        def tracked_popen(*positional, **named):
            child = subprocess.Popen(*positional, **named)
            cli_processes.append(child)
            child.stdout = DiagnosticStream(child.stdout)
            child.stderr = DiagnosticStream(child.stderr)
            return child
        matrix.subprocess = SimpleNamespace(Popen=tracked_popen, PIPE=subprocess.PIPE,
                                            TimeoutExpired=subprocess.TimeoutExpired)
        cli_static_raw = (HERE / 'cli-static-output-evidence.json').read_bytes()
        cli_static = json.loads(cli_static_raw)
        launch_sha256 = digest(Path(cli).read_bytes())
        if args.cli and launch_sha256 != args.cli_sha256:
            raise RuntimeError('frozen Claude executable changed before version check')
        report['cli_version'] = run([cli, '--version'], timeout=10).stdout.decode().strip()
        report['cli_binary_sha256'] = digest(Path(cli).read_bytes())
        if args.cli and report['cli_binary_sha256'] != args.cli_sha256:
            raise RuntimeError('frozen Claude executable changed after version check')
        report['cli_provenance'] = {
            'launch_path': cli, 'resolved_launch_path': str(Path(cli).resolve()),
            'launch_file_sha256': report['cli_binary_sha256'],
            'explicit_frozen_executable': bool(args.cli),
            'declared_sha256': args.cli_sha256,
            'integrity_before_cases': bool(args.cli and report['cli_binary_sha256'] == args.cli_sha256),
            'package_version': cli_static.get('package_version'),
            'package_native_sha256': cli_static.get('native_binary_sha256'),
            'package_evidence_sha256': digest(cli_static_raw),
            'known_native_package_binary': cli_package_identity(
                report['cli_binary_sha256'], report['cli_version'], bool(args.cli), cli_static),
            'note': 'explicit launch file; native package identity requires matching recorded package hash/version'
                    if args.cli else 'PATH launch file only; a shim hash does not identify its actual target',
        }
        runner_args = SimpleNamespace(base_url=f'http://127.0.0.1:{PORT}/cc',
                                       mock_url=f'http://127.0.0.1:{MOCK_PORT}',
                                       model=MODEL, timeout=180)
        cli_directory = directory / 'cli'
        cli_directory.mkdir(mode=0o700)
        for case in matrix.CASES:
            # Only the two owned IDs are eligible for any administrative reset.
            for account_id in accounts:
                http(f'/api/admin/accounts/{account_id}/cooldown/clear', {}, method='POST', admin=True)
            if args.cli and digest(Path(cli).read_bytes()) != args.cli_sha256:
                raise RuntimeError('frozen Claude executable changed before case ' + case)
            capture_started = http('/api/admin/diagnostics/capture/start',
                                   dict(maxDurationSecs=240, maxBytes=16 * 1024 * 1024,
                                        maxEvents=10000, includeSecrets=False), method='POST', admin=True)
            if capture_started.get('state') != 'running':
                raise RuntimeError('owned case capture did not start')
            try:
                result = matrix.run_case(runner_args, case, cli_directory, cli)
            finally:
                capture_stopped = http('/api/admin/diagnostics/capture/stop', {}, method='POST', admin=True)
            cli_child = cli_processes[-1]
            result['cli_diagnostics'] = {
                'stderr_prefix': redact_excerpt(cli_child.stderr.prefix, directory),
                'stderr_tail': redact_excerpt(cli_child.stderr.tail, directory),
                'terminal_results': redact_tree(result['cli_output']['terminal_results'], directory),
            }
            session_id = capture_started.get('sessionId')
            if (capture_stopped.get('sessionId') != session_id or capture_stopped.get('state') != 'stopped'
                    or capture_stopped.get('droppedEvents') != 0
                    or capture_stopped.get('stopReason') != 'admin_stop'):
                raise RuntimeError('owned case capture did not stop without drops')
            capture_raw = association.capture_file(capture_root, session_id).read_bytes()
            requests, capture_evidence, capture_problems = association.capture_identity(
                capture_raw, session_id, result['case_marker'])
            if capture_evidence['event_count'] != capture_stopped.get('eventCount'):
                capture_problems.append('flushed capture event count differs from stopped status')
            result['problems'].extend(capture_problems)
            responses, records, missing, query_problems = {}, [], [], []
            deadline = time.monotonic() + 15
            polls = 0
            if not capture_problems:
                while time.monotonic() < deadline:
                    polls += 1
                    for request in requests:
                        request_id = request['id']
                        if request_id not in responses or not responses[request_id].get('records'):
                            responses[request_id] = http('/api/admin/usage-records?' + urllib.parse.urlencode(
                                {'requestId': request_id, 'limit': 2}), admin=True)
                    records, missing, query_problems = association.exact_usage_snapshot(requests, responses)
                    if query_problems or not missing:
                        break
                    time.sleep(0.5)
            result['problems'].extend(query_problems)
            if missing:
                result['problems'].append('owned proxy usage records missing for captured case requests')
            associated, association_problems = association.association_evidence(
                requests, records, result['cli_output']['assistant_request_id_sha256'],
                result['controlled_upstream'])
            result['problems'].extend(association_problems)
            result['proxy_usage_association'] = {
                **associated, 'complete': bool(associated['complete'] and not capture_problems
                                               and not query_problems and not missing),
                'capture': capture_evidence,
                'capture_session_id_sha256': digest(session_id), 'capture_dropped_events': capture_stopped['droppedEvents'],
                'capture_stop_reason': capture_stopped['stopReason'], 'exact_usage_poll_count': polls,
                'missing_request_id_sha256': [digest(value) for value in missing],
            }
            result['proxy_usage_records'] = usage_sanitized(records)
            if case == 'failover':
                same_request_failover = any(
                    any(attempt.get('status') == 500 for attempt in record.get('externalAttempts', []))
                    and any(attempt.get('status') == 200 for attempt in record.get('externalAttempts', []))
                    and len({attempt.get('poolId') for attempt in record.get('externalAttempts', [])}) >= 2
                    for record in records)
                result['same_downstream_request_failover_verified'] = same_request_failover
                if not same_request_failover:
                    result['problems'].append('usage attempts did not prove 500-to-200 cross-account within one request')
            result['verdict'] = 'PASS' if not result['problems'] else 'FAIL'
            cases.append(result)
            write_json(output / ('case-' + case + '.json'), result)
            print(json.dumps({'case': case, 'verdict': result['verdict']}), flush=True)
        report['ready_after'] = http('/readyz')
        report['resources_after'] = process_sample(proxy)
        report['resource_settle'] = []
        settle_start = time.monotonic()
        for offset in (0, 10, 30, 100):
            while time.monotonic() - settle_start < offset:
                time.sleep(max(0, min(0.5, offset - (time.monotonic() - settle_start))))
            report['resource_settle'].append({'offset_seconds': offset,
                                              'ready': http('/readyz'),
                                              'process': process_sample(proxy)})
        report['all_requested_cases_pass'] = len(cases) == 6 and all(item['verdict'] == 'PASS' for item in cases)
    except BaseException as error:
        report['failure'] = {'type': type(error).__name__, 'message': redact_excerpt(str(error), directory)}
        report['all_requested_cases_pass'] = False
    finally:
        # Cleanup operations are independent: one failed check never prevents the other five.
        for signum in (signal.SIGINT, signal.SIGTERM):
            signal.signal(signum, signal.SIG_IGN)
        cleanup = []
        def cleanup_step(name, function):
            try:
                detail = function()
                cleanup.append({'check': name, 'passed': bool(detail.get('passed')), 'detail': detail})
            except BaseException as error:
                cleanup.append({'check': name, 'passed': False, 'error_type': type(error).__name__})
        def clean_processes():
            children = [('cli', child) for child in cli_processes] + list(reversed(processes))
            entries = [{'role': role, **stop_owned(child)} for role, child in children]
            for stream in log_files:
                stream.close()
            report['private_log_hashes'] = {path.name: {'sha256': digest(path.read_bytes()), 'bytes': path.stat().st_size}
                                           for path in directory.glob('*.log')}
            report['private_log_tail_excerpts'] = {
                path.name: redact_excerpt(path.read_bytes()[-4096:], directory)
                for path in directory.glob('*.log')}
            report['cli_process_diagnostics'] = [
                {'pid': child.pid, 'exit_code': child.returncode,
                 'stderr_prefix': redact_excerpt(child.stderr.prefix, directory),
                 'stderr_tail': redact_excerpt(child.stderr.tail, directory)}
                for child in cli_processes]
            return {'passed': all(not item['alive'] for item in entries), 'processes': entries}
        cleanup_step('owned_processes_stopped', clean_processes)
        cleanup_step('owned_ports_released', lambda: {'passed': port_free(PORT) and port_free(MOCK_PORT),
                                                     'proxy_free': port_free(PORT), 'mock_free': port_free(MOCK_PORT)})
        def clean_database():
            if not database_created:
                return {'passed': True, 'not_created': True}
            marker = sql("SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname='" + db + "';")
            if marker != ownership:
                return {'passed': False, 'ownership_marker_mismatch': True}
            sql('DROP DATABASE ' + db + ' WITH (FORCE);')
            return {'passed': sql("SELECT count(*) FROM pg_database WHERE datname='" + db + "';") == '0', 'database': db}
        cleanup_step('owned_database_removed', clean_database)
        def clean_redis():
            if not redis_owned:
                return {'passed': True, 'not_claimed': True}
            keys = redis('KEYS', prefix + '*').splitlines()
            for index in range(0, len(keys), 100):
                redis('DEL', *keys[index:index + 100])
            remaining = int(redis('DBSIZE'))
            return {'passed': remaining == 0, 'deleted_owned_keys': len(keys),
                    'remaining_db13_keys': remaining, 'foreign_keys_deleted': 0}
        cleanup_step('owned_redis_namespace_removed', clean_redis)
        cleanup_step('frozen_binary_integrity', lambda: {'passed': digest(binary.read_bytes()) == args.sha256,
                                                        'sha256_after': digest(binary.read_bytes())})
        if args.cli:
            provenance = report.setdefault('cli_provenance', {'launch_path': cli, 'declared_sha256': args.cli_sha256})
            try:
                provenance['sha256_after'] = digest(Path(cli).read_bytes())
                provenance['integrity_after'] = provenance['sha256_after'] == args.cli_sha256
            except OSError as error:
                provenance['integrity_after'] = False
                provenance['integrity_error_type'] = type(error).__name__
            if not provenance['integrity_after']:
                report['all_requested_cases_pass'] = False
        def clean_directory():
            if not directory.name.startswith('g7-claude-owned-') or directory.parent != args.runtime_root:
                raise RuntimeError('owned directory identity mismatch')
            shutil.rmtree(directory)
            return {'passed': not directory.exists(), 'directory_removed': str(directory)}
        cleanup_step('owned_directory_removed', clean_directory)
        report['cleanup'] = cleanup
        report['cleanup_all_pass'] = len(cleanup) == 6 and all(item['passed'] for item in cleanup)
        write_json(output / 'cleanup.json', {'checks': cleanup, 'all_pass': report['cleanup_all_pass']})
        write_json(output / 'report.json', report)
        print(json.dumps({'output': str(output), 'all_requested_cases_pass': report.get('all_requested_cases_pass', False),
                          'cleanup_all_pass': report['cleanup_all_pass']}), flush=True)
    return 0 if report.get('all_requested_cases_pass') and report['cleanup_all_pass'] else 1


if __name__ == '__main__':
    sys.exit(main())
