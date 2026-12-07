import ast
import importlib.util
import json
from pathlib import Path
import subprocess
root = Path(__file__).parent
spec = importlib.util.spec_from_file_location('matrix', root / 'run_cli_matrix.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
summary = {'text': 'A13_TOOLS_DONE', 'errors': [], 'result_count': 1,
           'usage': [], 'terminal_usage': [{'input_tokens': 1234, 'output_tokens': 24}],
           'partial_text_events': 4, 'tools': [{'id': f'toolu_a13_read_{n}', 'name': 'Read'} for n in (1, 2)]}
trace = {'events': [{'pairs': 2, 'completed': True, 'account_hash': 'a', 'status': 200}]}
assert not m.verdict('tools', 0, False, summary, trace)
assert m.verdict('tools', 0, False, summary, {'events': [{'pairs': 1}]})
long = dict(summary, text='A13_LONG_STREAM_DONE')
assert not m.verdict('long_stream', 0, False, long, {'events': [{'completed': True, 'startedMs': 100, 'finishedMs': 34100}]})
assert m.verdict('long_stream', 0, False, long, {'events': [{'completed': True, 'startedMs': 100, 'finishedMs': 29999}]})
failover = dict(summary, text='A13_FAILOVER_DONE')
assert not m.verdict('failover', 0, False, failover, {'events': [{'status': 500, 'account_hash': 'a'}, {'status': 200, 'completed': True, 'account_hash': 'b'}]})
assert m.verdict('failover', 0, False, failover, {'events': [{'status': 500, 'account_hash': 'a'}, {'status': 200, 'completed': True, 'account_hash': 'a'}]})
disconnect = dict(summary, errors=['error_during_execution'])
reset = {'events': [{'reset': True, 'emittedTextChunks': 1}]}
assert not m.verdict('disconnect', 1, False, disconnect, reset)
assert m.verdict('disconnect', 0, False, summary, reset)
assert not m.verdict('disconnect', 0, False, summary, {'events': reset['events'] + [{'completed': True}]})
parsed = m.inspect_output([{'type': 'result', 'usage': {'input_tokens': 0, 'output_tokens': 0}, 'result': 'A13_NORMAL_DONE'}, {'type': 'assistant', 'message': {'usage': {'input_tokens': 1, 'output_tokens': 1}}}])
assert m.verdict('normal', 0, False, parsed, {'events': [{}]})
fixture_checks = 0

def check(value):
    global fixture_checks
    assert value
    fixture_checks += 1

result = {'type': 'result', 'subtype': 'success', 'is_error': False,
          'result': 'A13_NORMAL_DONE', 'usage': {'input_tokens': 1234, 'output_tokens': 24}}
assistant = {'type': 'assistant', 'message': {'content': [{'type': 'text', 'text': 'A13_NORMAL_DONE'}]}}
for raw in (json.dumps([assistant, result]).encode(),
            json.dumps([assistant, result], indent=2).encode()):
    events, evidence = m.parse_cli_output(raw, 'json')
    check(events == [assistant, result])
    check(evidence['container'] == 'array' and evidence['event_count'] == 2)
    check(not evidence['json_errors'] and not evidence['shape_errors'])
    check(not m.verdict('normal', 0, False, m.inspect_output(events), {'events': [{}]}))
events, evidence = m.parse_cli_output(json.dumps(result).encode(), 'json')
check(events == [result] and evidence['container'] == 'object')
events, evidence = m.parse_cli_output((json.dumps(assistant) + '\n' + json.dumps(result) + '\n').encode(), 'stream-json')
check(events == [assistant, result] and evidence['container'] == 'jsonl' and evidence['documents'] == 2)
for raw, fmt in ((b'', 'json'), (b'not-json', 'json'), (b'[', 'json'),
                 (b'null', 'json'), (b'[]', 'json'), (b'[{}]', 'json'),
                 (b'[null]', 'json'), (b'42', 'json'), (b'{"type":"result"}\nnot-json', 'stream-json'),
                 (b'[{"type":"result"}]', 'stream-json'), (b'null', 'stream-json'),
                 (b'{"type":1}', 'stream-json'), (b'\xff', 'json')):
    events, evidence = m.parse_cli_output(raw, fmt)
    check(evidence['json_errors'] + evidence['shape_errors'] > 0)
events, evidence = m.parse_cli_output(json.dumps([result, None]).encode(), 'json')
check(events == [result] and evidence['shape_errors'] == 1)
check(m.terminal_diagnostics([result]) == [{'type': 'result', 'subtype': 'success', 'is_error': False, 'stop_reason': None}])
check('result' not in m.terminal_diagnostics([result])[0])
owned_spec = importlib.util.spec_from_file_location('owned', root / 'run_owned_instance.py')
owned = importlib.util.module_from_spec(owned_spec)
owned_spec.loader.exec_module(owned)
redacted = owned.redact_excerpt(bytearray(b'warning token=example-secret /tmp/synthetic-owned/path'), Path('/tmp/synthetic-owned'))
check(redacted == 'warning token=<redacted> <owned-directory>/path')
check(not redacted.startswith('bytearray('))
evidence = {'package_version': '2.1.280', 'native_binary_sha256': 'native'}
check(owned.cli_package_identity('native', '2.1.280 (Claude Code)', True, evidence))
check(not owned.cli_package_identity('shim', '2.1.280 (Claude Code)', True, evidence))
check(not owned.cli_package_identity('native', '2.1.279 (Claude Code)', True, evidence))
check(not owned.cli_package_identity('native', '2.1.280 (Claude Code)', False, evidence))
check('shim_target_identity_proven' not in (root / 'run_owned_instance.py').read_text())
source_root = root.parent / 'r9-original'
old_ast = ast.parse((source_root / 'run_cli_matrix.py').read_text())
new_ast = ast.parse((root / 'run_cli_matrix.py').read_text())
for name in ('verdict', 'inspect_output'):
    old = next(node for node in old_ast.body if isinstance(node, ast.FunctionDef) and node.name == name)
    new = next(node for node in new_ast.body if isinstance(node, ast.FunctionDef) and node.name == name)
    check(ast.dump(old, include_attributes=False) == ast.dump(new, include_attributes=False))
original_mock = (source_root / 'cli-controlled-upstream.mjs').read_text()
local_mock = (root / 'cli-controlled-upstream.mjs').read_text()
check(local_mock[local_mock.index("import { createHash }"):] == original_mock[original_mock.index("import { createHash }"):].replace("typeof body.fixtureDir !== 'string' || !body.fixtureDir.startsWith('/tmp/')", "!ownedFixture(body.fixtureDir)"))
subprocess.run(['node', '--input-type=module', '-e', '''
import assert from 'node:assert/strict';
import { toolRound, CASES } from './cli-controlled-upstream.mjs';
const d='/static-only-fixture';
const body={messages:[]};
let r=toolRound(body,d); assert.equal(r.tool.id,'toolu_a13_read_1');
body.messages.push({role:'assistant',content:[r.tool]});
body.messages.push({role:'user',content:[{type:'tool_result',tool_use_id:r.tool.id,content:'A13_TOOL_ONE'}]});
r=toolRound(body,d); assert.equal(r.tool.id,'toolu_a13_read_2');
body.messages.push({role:'assistant',content:[r.tool]});
body.messages.push({role:'user',content:[{type:'tool_result',tool_use_id:r.tool.id,content:'A13_TOOL_TWO'}]});
r=toolRound(body,d); assert.equal(r.text,'A13_TOOLS_DONE'); assert.equal(r.pairs,2);
body.messages.at(-1).content[0].is_error=true;
assert.throws(()=>toolRound(body,d));
assert.equal(CASES.length,6);
'''], cwd=root, check=True)
import usage_association as association
marker = 'a13-123abc'
session = 'capture-fixture'
def client(seq, request_id, case_marker=marker, stream=True):
    return {'seq': seq, 'session': session, 'type': 'client_request', 'requestId': request_id,
            'data': {'endpoint': '/cc/v1/messages', 'stream': stream,
                     'rawBody': {'encoding': 'json', 'json': {'messages': [
                         {'role': 'user', 'content': case_marker + ' fixture'}]}}}}
def raw(events):
    return b''.join((json.dumps(item) + '\n').encode() for item in events)
def row(request_id, status=200, pool='synthetic-a13-account-a', stream=True):
    return {'id': request_id, 'endpoint': '/cc/v1/messages', 'stream': stream,
            'externalAttempts': [{'status': status, 'poolName': pool}]}
requests, evidence, problems = association.capture_identity(raw([client(1, 'req_tools1'), client(2, 'req_tools2'), client(3, 'req_tools3')]), session, marker)
check(not problems and evidence['request_count'] == 3)
response = {item['id']: {'total': 1, 'records': [row(item['id'])]} for item in requests}
records, missing, problems = association.exact_usage_snapshot(requests, response)
check(not missing and not problems and len(records) == 3)
del response['req_tools3']
response['req_tools3'] = {'total': 0, 'records': []}
records, missing, problems = association.exact_usage_snapshot(requests, response)
check(missing == ['req_tools3'] and not problems and len(records) == 2)
response['req_tools3'] = {'total': 1, 'records': [row('req_previous_case')]}
check(association.exact_usage_snapshot(requests, response)[2])
response['req_tools3'] = {'total': 2, 'records': [row('req_tools3'), row('req_tools3')]}
check(association.exact_usage_snapshot(requests, response)[2])
response['req_tools3'] = {'total': 1, 'records': [row('req_tools3', stream=False)]}
check(association.exact_usage_snapshot(requests, response)[2])
request = [{'id': 'req_failover', 'stream': True}]
record = row('req_failover', 500)
record['externalAttempts'].append({'status': 200, 'poolName': 'synthetic-a13-account-b'})
trace = {'events': [{'status': 500, 'account_hash': association.digest('synthetic-a13-account-a')},
                    {'status': 200, 'account_hash': association.digest('synthetic-a13-account-b')}]}
identity, problems = association.association_evidence(request, [record], [association.digest('req_failover')], trace)
check(not problems and identity['complete'] and identity['matched_attempt_count'] == 2)
check(association.association_evidence(request, [row('req_previous_tools')], [], trace)[1])
check(association.association_evidence(request, [row('req_failover')], [], trace)[1])
wrong_pool = dict(record, externalAttempts=[{'status': 500, 'poolName': 'synthetic-a13-account-b'}, {'status': 200, 'poolName': 'synthetic-a13-account-b'}])
check(association.association_evidence(request, [wrong_pool], [], trace)[1])
check(association.association_evidence(request, [record], [association.digest('req_foreign')], trace)[1])
request = [{'id': 'req_disconnect_stream', 'stream': True}, {'id': 'req_disconnect_recovery', 'stream': False}]
response = {item['id']: {'total': 1, 'records': [row(item['id'], stream=item['stream'])]} for item in request}
records, missing, problems = association.exact_usage_snapshot(request, response)
check(not missing and not problems and len(records) == 2)
check(association.association_evidence(request, records, [association.digest('req_disconnect_recovery')],
      {'events': [{'status': 200, 'account_hash': association.digest('synthetic-a13-account-a')}] * 2})[0]['complete'])
for data, expected_session in ((raw([client(1, 'req_ok', 'a13-foreign')]), session),
                               (raw([client(1, 'req_ok')]), 'capture-foreign'),
                               (raw([client(1, 'req_ok'), client(1, 'req_again')]), session),
                               (raw([client(2, 'req_ok')]), session),
                               (raw([client(1, 'req_ok'), client(2, 'req_ok')]), session),
                               (b'not-json\n', session), (b'', session)):
    check(association.capture_identity(data, expected_session, marker)[2])
check(association.capture_identity(raw([client(1, 'wrong_id')]), session, marker)[2])
try:
    association.capture_file('/tmp/owned-capture', '../foreign')
except ValueError:
    check(True)
else:
    check(False)
check('if records:\n                    break' not in (root / 'run_owned_instance.py').read_text())
check('requestId' in (root / 'run_owned_instance.py').read_text())
check('complete exact case usage association required' in (root / 'compare_reports.py').read_text())
for bad in ('/tmp/g7', '/private/tmp/g7', str(owned.RUNTIME_ROOT), str(owned.RUNTIME_ROOT / '..' / 'escape')):
    try:
        owned.owned_path(bad)
    except ValueError:
        check(True)
    else:
        check(False)
check(owned.owned_path(owned.RUNTIME_ROOT / 'fixture') == owned.RUNTIME_ROOT / 'fixture')
print(json.dumps({'scope': 'pure function fixtures only; no server or Claude tasks', 'original_checks': 17, 'parser_and_boundary_checks': fixture_checks, 'pass': True}))
