#!/usr/bin/env python3
"""Real Claude CLI against an already owned proxy and controlled synthetic upstream."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
import uuid

RUNTIME_ROOT = Path(__file__).resolve().parent.parent.parent / 'runtime'

def owned_path(value):
    path = Path(value).resolve()
    if not path.is_relative_to(RUNTIME_ROOT) or path == RUNTIME_ROOT:
        raise ValueError('path must be owned under worktree G7 runtime')
    return path

CASES = ('normal', 'stream', 'tools', 'failover', 'long_stream', 'disconnect')
SYNTHETIC_CLIENT_KEY = 'synthetic-a13-client'


def loopback_url(value):
    url = urllib.parse.urlsplit(value)
    if (url.scheme != 'http' or url.hostname != '127.0.0.1' or not url.port or
            url.username or url.password or url.query or url.fragment):
        raise argparse.ArgumentTypeError('explicit http://127.0.0.1:PORT loopback URL required')
    return value.rstrip('/')


def control(url, payload=None):
    raw = None if payload is None else json.dumps(payload).encode()
    request = urllib.request.Request(url + '/__a13', data=raw,
                                     headers={'content-type': 'application/json'})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=5) as response:
        return json.load(response)


def parse_cli_output(raw, output_format):
    if output_format not in ('json', 'stream-json'):
        raise ValueError('explicit json or stream-json output format required')
    raw = bytes(raw)
    events = []
    evidence = {'format': output_format, 'container': None, 'documents': 0,
                'json_errors': 0, 'shape_errors': 0, 'event_count': 0,
                'event_types': {}, 'first_nonspace_byte': None, 'last_nonspace_byte': None}
    stripped = raw.strip()
    if stripped:
        evidence['first_nonspace_byte'] = stripped[0]
        evidence['last_nonspace_byte'] = stripped[-1]

    def accept(item):
        if not isinstance(item, dict) or not isinstance(item.get('type'), str) or not item['type']:
            evidence['shape_errors'] += 1
            return
        events.append(item)
        kind = item['type'] if item['type'] in ('system', 'assistant', 'user', 'result', 'stream_event') else 'other'
        evidence['event_types'][kind] = evidence['event_types'].get(kind, 0) + 1

    if not stripped:
        evidence['container'] = 'empty'
        evidence['json_errors'] += 1
    elif output_format == 'json':
        try:
            item = json.loads(raw)
        except (ValueError, UnicodeError):
            evidence['container'] = 'invalid_json'
            evidence['json_errors'] += 1
        else:
            evidence['documents'] = 1
            if isinstance(item, list):
                evidence['container'] = 'array'
                if not item:
                    evidence['shape_errors'] += 1
                for event in item:
                    accept(event)
            else:
                evidence['container'] = 'object' if isinstance(item, dict) else 'scalar'
                accept(item)
    else:
        evidence['container'] = 'jsonl'
        for line in raw.splitlines():
            if not line.strip():
                continue
            try:
                item = json.loads(line)
            except (ValueError, UnicodeError):
                evidence['json_errors'] += 1
            else:
                evidence['documents'] += 1
                accept(item)
    evidence['event_count'] = len(events)
    return events, evidence


def terminal_diagnostics(events):
    return [{key: event.get(key) for key in ('type', 'subtype', 'is_error', 'stop_reason')}
            for event in events if event.get('type') == 'result'][-3:]


def inspect_output(events):
    texts, usage, terminal_usage, tools, partial = [], [], [], [], 0
    errors, result_count = [], 0
    for event in events:
        if event.get('type') == 'assistant':
            message = event.get('message', {})
            if message.get('usage'):
                usage.append(message['usage'])
            for block in message.get('content', []):
                if block.get('type') == 'text':
                    texts.append(block.get('text', ''))
                elif block.get('type') == 'tool_use':
                    tools.append({'id': block.get('id'), 'name': block.get('name')})
        if event.get('type') == 'stream_event':
            delta = event.get('event', {}).get('delta', {})
            if delta.get('type') == 'text_delta' and delta.get('text'):
                partial += 1
        if event.get('type') == 'result':
            result_count += 1
            texts.append(event.get('result', ''))
            if event.get('usage'):
                usage.append(event['usage'])
                terminal_usage.append(event['usage'])
            if event.get('is_error'):
                errors.append(event.get('subtype', 'result_error'))
    return {'text': '\n'.join(texts), 'usage': usage, 'terminal_usage': terminal_usage, 'tools': tools,
            'partial_text_events': partial, 'errors': errors, 'result_count': result_count}


def verdict(case, code, timed_out, summary, trace):
    problems = []
    calls = trace.get('events', [])
    success = code == 0 and not summary['errors'] and summary['result_count'] > 0
    if timed_out:
        problems.append('CLI exceeded bounded timeout')
    if not calls:
        problems.append('controlled upstream saw no marked inference')
    if case != 'disconnect':
        if not success:
            problems.append('CLI did not terminate with a successful result')
        if f'A13_{case.upper()}_DONE' not in summary['text']:
            problems.append('final deterministic marker missing')
        if not any(value.get('input_tokens', 0) > 0 and value.get('output_tokens', 0) > 0
                   for value in summary['terminal_usage']):
            problems.append('nonzero terminal input/output usage missing')
    if case in ('stream', 'long_stream') and summary['partial_text_events'] < 2:
        problems.append('real CLI partial text stream evidence missing')
    if case == 'tools':
        ids = {tool['id'] for tool in summary['tools'] if tool['name'] == 'Read'}
        if not {'toolu_a13_read_1', 'toolu_a13_read_2'} <= ids:
            problems.append('two real Read tool_use blocks missing')
        if not any(call.get('pairs') == 2 and call.get('completed') for call in calls):
            problems.append('two matching successful tool_result roundtrips missing')
        if any(call.get('pairingError') for call in calls):
            problems.append('controlled upstream rejected tool pairing/content')
    if case == 'failover':
        failed = [call for call in calls if call.get('status') == 500]
        ok = [call for call in calls if call.get('status') == 200 and call.get('completed')]
        if not failed or not ok or failed[0].get('account_hash') == ok[0].get('account_hash'):
            problems.append('failure and success did not cross two synthetic accounts')
    if case == 'long_stream':
        spans = [call.get('finishedMs', 0) - call.get('startedMs', 0)
                 for call in calls if call.get('completed')]
        if not spans or max(spans) < 30_000:
            problems.append('controlled stream active duration was below 30 seconds')
    if case == 'disconnect':
        if not any(call.get('reset') and call.get('emittedTextChunks', 0) > 0 for call in calls):
            problems.append('no forced reset after visible output recorded')
        # Recovery is observed separately: a reset must never be reported as uninterrupted success.
        recovered = success and any(call.get('completed') for call in calls)
        failed_terminal = not timed_out and (code != 0 or bool(summary['errors']))
        if not recovered and not failed_terminal:
            problems.append('reset produced neither a recorded recovery nor terminal CLI error')
    return problems


def run_case(args, case, directory, cli):
    marker = 'a13-' + uuid.uuid4().hex
    fixture = directory / case
    fixture.mkdir(mode=0o700)
    for number, word in ((1, 'ONE'), (2, 'TWO')):
        (fixture / f'tool-{number}.txt').write_text(f'A13_TOOL_{word}\n')
    config = fixture / 'claude-config'
    config.mkdir(mode=0o700)
    temp = fixture / 'temp'
    temp.mkdir(mode=0o700)
    isolated_home = fixture / 'isolated-home'
    isolated_home.mkdir(mode=0o700)
    control(args.mock_url, {'case': case, 'marker': marker, 'fixtureDir': str(fixture)})
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(('ANTHROPIC_', 'CLAUDE_', 'AWS_', 'GOOGLE_', 'VERTEX_'))
           and key not in ('CLAUDECODE', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY',
                           'http_proxy', 'https_proxy', 'all_proxy')}
    env.update(TMPDIR=str(temp), XDG_CONFIG_HOME=str(isolated_home / 'xdg-config'),
               XDG_CACHE_HOME=str(isolated_home / 'xdg-cache'), CLAUDE_CONFIG_DIR=str(config), ANTHROPIC_BASE_URL=args.base_url,
               ANTHROPIC_API_KEY=SYNTHETIC_CLIENT_KEY, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC='1',
               DISABLE_AUTOUPDATER='1', DISABLE_ERROR_REPORTING='1', DISABLE_TELEMETRY='1',
               NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')
    command = [cli, '--bare', '--print', '--verbose', '--no-session-persistence',
               '--setting-sources', '', '--strict-mcp-config', '--mcp-config', '{"mcpServers":{}}',
               '--disable-slash-commands', '--no-chrome', '--model', args.model,
               '--system-prompt', 'Follow the synthetic local response. Do not use any unavailable tool.',
               '--output-format', 'json' if case == 'normal' else 'stream-json',
               '--tools', 'Read' if case == 'tools' else '']
    if case != 'normal':
        command.append('--include-partial-messages')
    if case == 'tools':
        command += ['--allowedTools', 'Read']
    command += ['--', f'{marker} Complete synthetic case {case}; follow required Read calls if present.']
    started = time.monotonic()
    process = subprocess.Popen(command, cwd=fixture, env=env, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, start_new_session=True)
    buffers = {'stdout': bytearray(), 'stderr': bytearray()}
    limit = 8 * 1024 * 1024
    overflow = []

    def collect(stream, key):
        for chunk in iter(lambda: stream.read(4096), b''):
            if len(buffers[key]) + len(chunk) <= limit:
                buffers[key].extend(chunk)
            else:
                overflow.append(True)
        stream.close()

    readers = [threading.Thread(target=collect, args=(process.stdout, 'stdout')),
               threading.Thread(target=collect, args=(process.stderr, 'stderr'))]
    for reader in readers:
        reader.start()
    timed_out = False
    try:
        code = process.wait(timeout=args.timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        os.killpg(process.pid, signal.SIGKILL)
        code = process.wait()
    for reader in readers:
        reader.join(timeout=5)
    elapsed = time.monotonic() - started
    events, output_evidence = parse_cli_output(buffers['stdout'],
                                              'json' if case == 'normal' else 'stream-json')
    summary = inspect_output(events)
    trace = control(args.mock_url)
    problems = verdict(case, code, timed_out, summary, trace)
    if output_evidence['json_errors'] or output_evidence['shape_errors'] or overflow:
        problems.append('malformed or excessive CLI output')
    forbidden = ('credential', 'fallback pool', 'upstream pool', 'private scheduler')
    if any(value in summary['text'].lower() for value in forbidden):
        problems.append('internal diagnostic term leaked to CLI text')
    summary.pop('text')
    return {'case': case, 'elapsed_seconds': elapsed, 'exit_code': code, 'timeout': timed_out,
            'client': summary, 'controlled_upstream': trace, 'problems': problems,
            'case_marker': marker,
            'cli_output': {**output_evidence, 'overflow': bool(overflow),
                           'assistant_request_id_sha256': sorted({
                               hashlib.sha256(event['request_id'].encode()).hexdigest()
                               for event in events if event.get('type') == 'assistant'
                               and isinstance(event.get('request_id'), str) and event['request_id']}),
                           'terminal_results': terminal_diagnostics(events)},
            'stdout_sha256': hashlib.sha256(buffers['stdout']).hexdigest(),
            'stderr_sha256': hashlib.sha256(buffers['stderr']).hexdigest(),
            'stdout_bytes': len(buffers['stdout']), 'stderr_bytes': len(buffers['stderr']),
            'verdict': 'PASS' if not problems else 'FAIL'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base-url', required=True, type=loopback_url, help='owned proxy URL ending /cc')
    parser.add_argument('--mock-url', required=True, type=loopback_url)
    parser.add_argument('--cli', required=True)
    parser.add_argument('--runtime-root', required=True, type=owned_path)
    parser.add_argument('--model', default='claude-sonnet-4-20250514')
    parser.add_argument('--binary-sha256', required=True)
    parser.add_argument('--source-id', required=True, help='frozen commit/diff label')
    parser.add_argument('--output', required=True)
    parser.add_argument('--timeout', type=int, default=120)
    parser.add_argument('--case', choices=CASES, action='append')
    args = parser.parse_args()
    args.output = str(owned_path(args.output))
    args.runtime_root.mkdir(parents=True, exist_ok=False, mode=0o700)
    if args.timeout < 45 or args.timeout > 600:
        parser.error('timeout must be 45..600 seconds; long stream cannot be shortened')
    if len(args.binary_sha256) != 64 or any(c not in '0123456789abcdef' for c in args.binary_sha256):
        parser.error('binary-sha256 must be a frozen binary SHA256')
    cli = shutil.which(args.cli)
    if cli and Path(cli).resolve().is_relative_to('/private/tmp'):
        parser.error('CLI must be copied into the worktree before execution')
    if not cli:
        parser.error('Claude executable not found')
    if os.path.lexists(args.output):
        parser.error('output exists; refusing overwrite')
    version = subprocess.run([cli, '--version'], check=True, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, text=True, timeout=10).stdout.strip()
    if args.case and len(set(args.case)) != len(args.case):
        parser.error('each case may run only once per report')
    results = []
    with tempfile.TemporaryDirectory(prefix='g7-claude-cli-', dir=args.runtime_root) as tmp:
        directory = Path(tmp)
        for case in args.case or CASES:
            results.append(run_case(args, case, directory, cli))
    report = {'scope': 'real_claude_cli_with_controlled_synthetic_upstream',
              'not_proven': ['real_upstream_compatibility', '1.0.19_baseline_equivalence',
                             'signed_thinking', 'real_subscription_or_Gemini_accounts'],
              'cli_version': version, 'cli_binary_sha256': hashlib.sha256(Path(cli).read_bytes()).hexdigest(),
              'proxy_binary_sha256_declared': args.binary_sha256, 'source_id': args.source_id,
              'base_url': args.base_url, 'cases': results,
              'all_requested_cases_pass': all(item['verdict'] == 'PASS' for item in results),
              'temporary_cli_state_cleaned': True}
    fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(report, stream, indent=2)
        stream.write('\n')
    print(json.dumps({'scope': report['scope'], 'all_requested_cases_pass': report['all_requested_cases_pass'],
                      'cases': [{'case': case['case'], 'verdict': case['verdict']} for case in results]}))
    return 0 if report['all_requested_cases_pass'] else 1


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError):
        print('CLI matrix failed; inspect owned local resources, no credentials were printed.', file=sys.stderr)
        sys.exit(2)
