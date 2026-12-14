#!/usr/bin/env python3
"""Verify this frozen documentation bundle offline; no production or model calls."""

import collections
import csv
import hashlib
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent


def require(condition, message):
    if not condition:
        raise ValueError(message)


def read(name):
    return json.loads((ROOT / name).read_text(encoding='utf-8'))


def verify_manifest():
    listed = {}
    for line in (ROOT / 'SHA256SUMS').read_text().splitlines():
        digest, name = line.split('  ', 1)
        require(name not in listed, 'Duplicate manifest path: ' + name)
        require('/' not in name and name not in ('.', '..'), 'Unsafe manifest path')
        path = ROOT / name
        require(path.is_file(), 'Missing attachment: ' + name)
        require(hashlib.sha256(path.read_bytes()).hexdigest() == digest, 'Hash mismatch: ' + name)
        listed[name] = digest
    actual = {p.name for p in ROOT.iterdir() if p.is_file() and p.name != 'SHA256SUMS'}
    require(set(listed) == actual, 'Manifest does not cover every evidence attachment')
    return len(listed)


def verify_redaction(value):
    forbidden = {
        'accesstoken', 'refreshtoken', 'clientsecret', 'secretaccesskey', 'password',
        'authorization', 'x-api-key', 'adminapikey', 'clientip', 'useragent',
        'rawbody', 'effectivebody', 'requestbody', 'credential_label', 'headers',
    }
    if isinstance(value, dict):
        require(not (set(key.lower() for key in value) & forbidden), 'Private field in evidence')
        for item in value.values():
            verify_redaction(item)
    elif isinstance(value, list):
        for item in value:
            verify_redaction(item)
    elif isinstance(value, str):
        require(not re.search(r'[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}', value), 'Email in evidence')
        require(not re.search(r'\b(?:\d{1,3}\.){3}\d{1,3}\b', value), 'IPv4 in evidence')
        require('-----BEGIN' not in value, 'Key material in evidence')


def main():
    attachment_count = verify_manifest()
    for path in ROOT.glob('*.json'):
        verify_redaction(read(path.name))
    summary = read('snapshot-summary.json')
    rows = read('error-records.json')['records']
    unique = {(r['service'], r['requestId']) for r in rows}
    require(len(rows) == len(unique) == 423, 'Error records missing or duplicated')
    known = sum(bool(row['identities']) for row in rows)
    require(known == summary['exactIdentityKnown'] == 270, 'Identity count mismatch')
    require(len(rows) - known == summary['exactIdentityUnknown'] == 153, 'Unknown identity count mismatch')
    require(summary['windowStartUTC'] == '2026-12-08T02:30:00+00:00', 'Wrong start')
    require(summary['windowEndUTC'] == '2026-12-08T03:30:00+00:00', 'Wrong end')
    for row in rows:
        require(summary['windowStartUTC'] <= row['recordedAtUTC'] < summary['windowEndUTC'], 'Record outside frozen window')
        require(row['association'] == ('exact_request_id_only' if row['identities'] else 'unknown'), 'Identity association mismatch')
        if not row['identities']:
            require(row['status'] == 'client_dropped', 'Unexpected unknown-identity category')
        for identity in row['identities']:
            for key in ['userName', 'groupName', 'keyName', 'entryAccountName']:
                require(bool(identity.get(key)), 'Missing identity name: ' + key)
            require(identity['userNameKind'] == 'stable_pseudonym', 'Pseudonym not declared')
        require(bool(row['lastCredentialName']), 'Missing account name')
        require(all(bool(x['credentialName']) for x in row['attempts']), 'Missing attempt account name')
        actual = row['actual']
        require((actual.get('consumed') or 0) == sum(actual.get(k) or 0 for k in ['localAttempts', 'mcpAttempts', 'externalAttempts']),
                'Send accounting mismatch: ' + row['requestId'])
    with (ROOT / 'error-records.csv').open(encoding='utf-8-sig', newline='') as stream:
        flat = list(csv.DictReader(stream))
    require(len(flat) == 423, 'CSV record count mismatch')
    require({(r['服务'], r['请求ID']) for r in flat} == unique, 'CSV request identities differ from JSON')
    lookup = {(r['service'], r['requestId']): r for r in rows}
    for line in flat:
        record = lookup[(line['服务'], line['请求ID'])]
        if record['identities']:
            require(line['名称口径'] == '脱敏别名' and line['用户名称'] == record['identities'][0]['userName'], 'CSV alias mismatch')
            require(all(line[k] not in ('', '未知') for k in ['分组名称', 'Key名称', '入口名称']), 'CSV identity name missing')
        else:
            require(line['用户名称'] == '未知', 'CSV unknown identity fabricated')
    total_records = successes = non_successes = 0
    for service in summary['services']:
        subset = [r for r in rows if r['service'] == service['service']]
        counts = collections.Counter(r['category'] for r in subset)
        require(dict(counts) == service['categories'], 'Per-service categories mismatch')
        require(len(subset) == service['nonSuccess'], 'Per-service non-success mismatch')
        for status in service['statuses']:
            total_records += status['records']
            if status['status'] == 'success':
                successes += status['records']
            else:
                non_successes += status['records']
                matches = [r for r in subset if r['status'] == status['status']]
                require(len(matches) == status['records'], 'Per-status count mismatch')
                for target, key in [('consumed', 'consumed'), ('local', 'localAttempts'), ('mcp', 'mcpAttempts'), ('external', 'externalAttempts')]:
                    require(sum(r['actual'].get(key) or 0 for r in matches) == status[target], 'Per-status send mismatch')
    require((total_records, successes, non_successes) == (48082, 47659, 423), 'Census totals mismatch')
    for category, expected in summary['categories'].items():
        matches = [r for r in rows if r['category'] == category]
        require(len(matches) == expected['records'], 'Category total mismatch')
        require(sum(r['actual'].get('downstreamCommitted') is True for r in matches) == expected['committed'], 'Committed count mismatch')
        require(sum(r['actual'].get('downstreamCommitted') is False for r in matches) == expected['uncommitted'], 'Uncommitted count mismatch')
        require(sum(r['actual'].get('downstreamCommitted') is None for r in matches) == expected['commitUnknown'], 'Unknown commit count mismatch')
        for key in ['consumed', 'localAttempts', 'mcpAttempts', 'externalAttempts']:
            require(sum(r['actual'].get(key) or 0 for r in matches) == expected[key], 'Category send mismatch')
    source = read('private-source-sha256.json')
    require(source['verifiedSourceFiles'] == len(source['files']) == 60, 'Private source manifest mismatch')
    require(all(re.fullmatch(r'[a-f0-9]{64}', value) for value in source['files'].values()), 'Invalid private source hash')
    schema = read('tool-schema-limits.json')
    wires = schema['wireDiagnostics']
    complete = [w for w in wires if w['violations']]
    require(len(wires) == 34 and len(complete) == schema['completeWithViolations'] == 33, 'Schema coverage mismatch')
    require(all(not w['truncated'] and w['contentSha256Matches'] is True for w in complete), 'Invalid complete-wire proof flag')
    for wire in complete:
        require(wire['privateDiagnosticFile'] in source['files'], 'Missing diagnostic source hash')
        for violation in wire['violations']:
            require(violation['value'] > violation['upstreamCeiling'], 'Schema value not over limit')
    require(sum(w['truncated'] is True for w in wires) == 1, 'Schema truncated count mismatch')
    structured = read('structured-output.json')
    require(structured['privateCaptureSha256'] == source['files'][structured['privateCaptureFile']], 'Capture source hash mismatch')
    require(len(structured['frames']) == structured['eventTypes']['upstream_frame'] == 14, 'Frame coverage mismatch')
    tool = structured['toolInputs'][0]
    require((tool['name'], tool['stop'], tool['fragments'], tool['inputBytes'], tool['jsonValid'], tool['jsonErrorPos'])
            == ('structured_output', True, 11, 1656, False, 1080), 'Structured JSON evidence mismatch')
    structured_row = lookup[(structured['service'], structured['requestId'])]
    require(structured_row['actual']['downstreamCommitted'] is True, 'Structured output was not marked committed')
    search = read('websearch-budget.json')
    require(len(search['records']) == 4, 'WebSearch count mismatch')
    require(sum(x['actual']['localAttempts'] for x in search['records']) == search['totalModelSends'] == 19, 'WebSearch model count mismatch')
    require(sum(x['actual']['mcpAttempts'] for x in search['records']) == search['totalMcpSends'] == 89, 'WebSearch MCP count mismatch')
    for item in search['records']:
        a = item['actual']; events = item['logEvents']
        require(a['consumed'] == a['maxAttempts'] == 27 and a['exhausted'] is True, 'WebSearch budget not exhausted')
        require(a == lookup[(item['service'], item['requestId'])]['actual'], 'WebSearch usage mismatch')
        require(sum(e['event'] == 'model_response_headers_200' for e in events) == a['localAttempts'], 'WebSearch log call count mismatch')
        require([e['event'] for e in events[-2:]] == ['mcp_failure_websearch_mcp_upstream_error', 'local_inference_budget_rejected_next_call'],
                'WebSearch failure sequence mismatch')
        require([e['atUTC'] for e in events] == sorted(e['atUTC'] for e in events), 'Log time order mismatch')
    recovered = read('filtered-output-recovery.json')
    dist = [entry for entries in recovered['countsByServiceAndTotalConsumed'].values() for entry in entries]
    require(sum(x['records'] for x in dist) == recovered['successRecords'] == 80, 'Recovery count mismatch')
    require(max(x['consumed'] for x in dist) == recovered['highestConsumed'] == 12, 'Recovery maximum mismatch')
    print(json.dumps({'result': 'ok', 'attachmentsHashVerified': attachment_count, 'records': 423,
                      'exactIdentities': 270, 'completeSchemaDiagnostics': 33, 'structuredFlowCases': 1,
                      'webSearchBudgetCases': 4, 'recoverySuccessRecords': 80,
                      'runtimeFixTestsPerformed': False}, ensure_ascii=False))


if __name__ == '__main__':
    main()
