#!/usr/bin/env python3
"""Audit explicit existing B2/B16 evidence without invoking clients or services."""
from pathlib import Path
import collections
import hashlib
import importlib.util
import json
import math
import sys

sys.dont_write_bytecode = True
G7 = Path(__file__).resolve().parent.parent
CANDIDATE = '96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7'
CASES = ('normal', 'stream', 'tools', 'failover', 'long_stream', 'disconnect')
SOURCES = {
    'b2': 'runtime/mixed-final_20261205_c-results/mixed_platform_isolation.json',
    'b2Lifecycle': 'runtime/mixed-final_20261205_c-results/lifecycle.json',
    'b2SecondFailure': 'runtime/mixed-final_20261205_b-results/mixed_platform_isolation.json',
    'b2SecondLifecycle': 'runtime/mixed-final_20261205_b-results/lifecycle.json',
    'b2Diagnosis': 'b2-auth-fixture-diagnosis.json',
    'current': 'runtime/claude-current-final-20261205-b/g7-claude-evidence-bwxdk22g/report.json',
    'baseline': 'runtime/claude-baseline-final-20261205-b/g7-claude-evidence-frchmmyb/report.json',
    'comparison': 'runtime/claude-comparison-final-20261205-b.json',
}
checks = []


def check(label, value):
    if not value:
        raise AssertionError(label)
    checks.append(label)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def drained(partition):
    return partition == dict.fromkeys(('globalInFlight', 'queuedRequests', 'inFlightTotal', 'accountInFlight'), 0)


def saturated(partition):
    return partition == {'globalInFlight': 1, 'queuedRequests': 2, 'inFlightTotal': 1, 'accountInFlight': 1}


def percentile(rows, field, p):
    values = sorted(row[field] for row in rows)
    return values[max(0, math.ceil(len(values) * p / 100) - 1)]


data = {name: json.loads((G7 / path).read_text()) for name, path in SOURCES.items()}
b2 = data['b2']
policy = b2['policy']
check('B2 original policy unchanged', all(policy[key] == value for key, value in {
    'globalMax': 1, 'queueMax': 2, 'requestsPerPhase': 20, 'warmupRequests': 3,
    'okRateMin': .99, 'maxOkRateDrop': .01, 'p95Ratio': 2, 'p95SlackMs': 150,
    'saturationSamples': 3}.items()))
expected_phases = tuple(f'{platform}_{phase}' for platform in ('claude', 'gemini')
                        for phase in ('baseline', 'other_saturated', 'recovery'))
check('B2 exact six ordered phases', tuple(row['phase'] for row in b2['phases']) == expected_phases)
check('B2 report verdict PASS', b2['verdict'] == 'PASS' and not b2['problems'])
check('B2 real required storage readiness', b2['storage']['postgresEnabled'] is True
      and b2['storage']['accepting'] is True
      and all(b2['storage']['readinessChecks'].get(key) is True for key in ('postgres', 'redis', 'redisRuntimeEvents')))
requests = b2['requests']
arrivals = b2['upstreamArrivals']
check('B2 unique request markers', len({row['marker'] for row in requests}) == len(requests) == 132)
check('B2 unique upstream arrivals', len({row['marker'] for row in arrivals}) == len(arrivals) == 128)
by_marker = {row['marker']: row for row in arrivals}
check('B2 all arrivals belong to downstream requests', set(by_marker) <= {row['marker'] for row in requests})
check('B2 ordered status observations', all(a['atMs'] <= b['atMs'] for a, b in zip(b2['observations'], b2['observations'][1:])))
phase_rows = []
saturation_rows = []
for phase in b2['phases']:
    label = phase['phase']
    platform = phase['platform']
    other = 'gemini' if platform == 'claude' else 'claude'
    phase_name = label[len(platform) + 1:]
    rows = [row for row in requests if row['platform'] == platform and row['phase'] == phase_name]
    check(label + ' complete valid successes with service IDs', len(rows) == 20 and all(
        row['status'] == 200 and row['validBody'] and row.get('requestId') for row in rows))
    check(label + ' unique service IDs', len({row['requestId'] for row in rows}) == 20)
    for row in rows:
        arrival = by_marker.get(row['marker'], {})
        check(label + ' marker arrival ' + row['marker'], arrival.get('platform') == platform
              and arrival.get('outcome') == 'completed'
              and arrival.get('arrivedAtMs', -1) - row['startedAtMs'] == row['arrivalMs'] >= 0)
    metrics = phase['metrics']
    check(label + ' exact count and success metrics', metrics['total'] == 20 and metrics['okRate'] == 1
          and metrics['byStatus'] == {'200': 20} and phase['verdict'] == 'PASS' and not phase['problems'])
    for field in ('arrivalMs', 'ttfbMs', 'totalMs'):
        for p in (50, 95, 99):
            check(label + f' recomputed {field} p{p}', metrics[field][f'p{p}'] == percentile(rows, field, p))
    samples = [row for row in b2['observations'] if row['label'] == label]
    check(label + ' target observed in flight', bool(samples) and any(
        row['partitions'][platform]['globalInFlight'] == 1
        and row['partitions'][platform]['queuedRequests'] == 0 for row in samples))
    if phase_name == 'other_saturated':
        stable = [row for row in b2['observations'] if row['label'] == other + '_fully_saturated']
        check(label + ' three consecutive saturation samples', len(stable) == 3 and all(
            saturated(row['partitions'][other]) and drained(row['partitions'][platform])
            and row['held'] == 1 and row['upstreamActive'][other] == 1 for row in stable))
        check(label + ' all measurement samples preserve saturation', all(
            saturated(row['partitions'][other]) and row['held'] == 1
            and row['upstreamActive'][other] == 1 for row in samples))
        check(label + ' measurement follows saturation', stable[-1]['atMs'] <= min(row['startedAtMs'] for row in rows))
        saturation_rows.append({'target': platform, 'blocked': other, 'preMeasurementSamples': len(stable),
                                'measurementSamples': len(samples), 'allSaturated': True})
    else:
        check(label + ' other platform drained throughout samples', all(drained(row['partitions'][other]) for row in samples))
    limits = None
    if phase_name != 'baseline':
        baseline = next(row for row in b2['phases'] if row['phase'] == platform + '_baseline')['metrics']
        limits = {field: baseline[field]['p95'] * 2 + 150 for field in ('arrivalMs', 'ttfbMs', 'totalMs')}
        check(label + ' all latency and success budgets', metrics['okRate'] >= max(.99, baseline['okRate'] - .01)
              and all(metrics[field]['p95'] <= limit for field, limit in limits.items()))
    phase_rows.append({'phase': label, 'requests': len(rows), 'successes': 20,
                       'p95Ms': {field: metrics[field]['p95'] for field in ('arrivalMs', 'ttfbMs', 'totalMs')},
                       'p95LimitsMs': limits, 'observationSamples': len(samples), 'verdict': 'PASS'})
for platform in ('claude', 'gemini'):
    warmup = [row for row in requests if row['platform'] == platform and row['phase'] == 'warmup']
    blockers = [row for row in requests if row['platform'] == platform and row['phase'].endswith(('_held', '_queued'))]
    check(platform + ' three valid warmups', len(warmup) == 3 and all(row['status'] == 200 and row['validBody'] for row in warmup))
    check(platform + ' one held two queued cancelled', len(blockers) == 3
          and collections.Counter(row['phase'].split('_')[-1] for row in blockers) == {'held': 1, 'queued': 2}
          and all(row['status'] == 'cancelled' for row in blockers))
    check(platform + ' only held blocker reaches upstream', all(
        (row['marker'] in by_marker) == row['phase'].endswith('_held') for row in blockers)
          and all(by_marker[row['marker']]['outcome'] == 'client_closed' for row in blockers if row['marker'] in by_marker))
final_samples = [row for row in b2['observations'] if row['label'] == 'final_drained']
check('B2 final three samples fully drained', len(final_samples) == 3 and all(
    all(drained(partition) for partition in row['partitions'].values())
    and row['pendingRedisReleases'] == 0 and row['held'] == 0
    and all(value == 0 for value in row['upstreamActive'].values()) for row in final_samples))
check('B2 restored runtime and drained configured partitions', b2['cleanup'] == {
    'drainMode': 'configured_partitions', 'partitionDrain': True, 'restored': True, 'errors': []})
for name, exit_code in (('b2Lifecycle', 0), ('b2SecondLifecycle', 1)):
    lifecycle = data[name]
    check(name + ' original lifecycle cleanup6/6', lifecycle['exitCode'] == exit_code
          and lifecycle['sha256'] == CANDIDATE and lifecycle['cleanupAllPass'] is True
          and len(lifecycle['cleanup']) == 6 and all(value is True for value in lifecycle['cleanup'].values()))
failed = data['b2SecondFailure']
diagnosis = data['b2Diagnosis']
check('B2 second original FAIL retained with exact source hash', failed['verdict'] == 'FAIL'
      and len(failed['phases']) == 1 and len(failed['requests']) == 24
      and sha(G7 / SOURCES['b2SecondFailure']) == diagnosis['sourceSha256'])
held = [row for row in failed['requests'] if row['platform'] == 'gemini' and row['phase'].endswith('_held')]
check('B2 second FAIL is pre-dispatch Gemini auth rejection', len(held) == 1 and held[0]['status'] == 401
      and not any(row['platform'] == 'gemini' for row in failed['upstreamArrivals'])
      and diagnosis['b2ThresholdsChanged'] is False and diagnosis['productionSourceChanged'] is False)

spec = importlib.util.spec_from_file_location('g7_compare_read_only', G7 / 'claude/tools/compare_reports.py')
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)
b16 = {}
expected_counts = {'normal': (1, 1), 'stream': (1, 1), 'tools': (3, 3), 'failover': (1, 2),
                   'long_stream': (1, 1), 'disconnect': (2, 2)}
for name in ('current', 'baseline'):
    report = data[name]
    loaded, loaded_sha = compare.load_report(G7 / SOURCES[name])
    check(name + ' exact loaded six-case PASS report', loaded == report
          and tuple(row['case'] for row in report['cases']) == CASES)
    provenance = report['cli_provenance']
    cli_sha = report['cli_binary_sha256']
    check(name + ' actual native CLI identity before and after', report['cli_version'] == '2.1.280 (Claude Code)'
          and all(provenance[key] is True for key in ('explicit_frozen_executable', 'integrity_before_cases',
                                                      'integrity_after', 'known_native_package_binary'))
          and provenance['package_version'] == '2.1.280'
          and all(provenance[key] == cli_sha for key in ('launch_file_sha256', 'declared_sha256',
                                                        'package_native_sha256', 'sha256_after')))
    check(name + ' recorded mapped executable identity', report['proxy_process']['mapped_executable_verified'] is True
          and report['proxy_process']['sha256'] == report['expected_binary_sha256'])
    summaries = []
    all_ids = []
    for case in report['cases']:
        label = name + '/' + case['case']
        assoc = case['proxy_usage_association']
        capture = assoc['capture']
        rows = case['proxy_usage_records']
        trace = case['controlled_upstream']['events']
        count, attempts = expected_counts[case['case']]
        check(label + ' original verdict and CLI parser', case['verdict'] == 'PASS'
              and case['exit_code'] == 0 and case['timeout'] is False and not case['problems']
              and not case['client']['errors'] and case['client']['result_count'] == 1
              and case['cli_output']['json_errors'] == case['cli_output']['shape_errors'] == 0
              and case['cli_output']['overflow'] is False)
        check(label + ' exact usage association population', assoc['method'] == 'per_case_capture_marker_to_proxy_request_id_exact_admin_query'
              and assoc['complete'] is True and assoc['expected_request_count'] == assoc['matched_record_count'] == len(rows) == count
              and assoc['upstream_call_count'] == len(trace) == assoc['matched_attempt_count'] == attempts
              and sum(len(row['attempts']) for row in rows) == attempts)
        ids = [row['request_id_sha256'] for row in rows]
        cli_ids = case['cli_output']['assistant_request_id_sha256']
        check(label + ' exact request hashes and legitimate CLI subset', len(set(ids)) == count
              and set(ids) == set(assoc['request_id_sha256'])
              and set(cli_ids) == set(assoc['cli_assistant_request_id_sha256'])
              and bool(cli_ids) and set(cli_ids) <= set(ids)
              and assoc['cli_ids_are_capture_subset'] is True and not assoc['missing_request_id_sha256'])
        all_ids.extend(ids)
        check(label + ' complete captured evidence fields', assoc['capture_dropped_events'] == 0
              and assoc['capture_stop_reason'] == 'admin_stop' and capture['request_count'] == count
              and capture['unrelated_inference_count'] == 0 and capture['event_count'] == sum(capture['event_types'].values())
              and len(capture['events_sha256']) == 64 and capture['events_bytes'] > 0
              and capture['event_types']['client_request'] == count
              and capture['event_types']['external_upstream_request'] == attempts)
        statuses = sorted(str(attempt['status']) for row in rows for attempt in row['attempts'])
        check(label + ' upstream attempts agree with usage and capture', statuses == sorted(str(event['status']) for event in trace)
              and statuses == assoc['attempt_status_multiset']
              and all(row['platform'] == ('claude' if name == 'current' else None)
                      and row['endpoint'] == '/cc/v1/messages' for row in rows))
        if case['case'] == 'tools':
            check(label + ' two real Read results accepted by strict mock', case['client']['tools'] == [
                {'id': 'toolu_a13_read_1', 'name': 'Read'}, {'id': 'toolu_a13_read_2', 'name': 'Read'}]
                  and [event['pairs'] for event in trace] == [0, 1, 2]
                  and [event.get('toolId') for event in trace[:2]] == ['toolu_a13_read_1', 'toolu_a13_read_2']
                  and all(event['status'] == 200 and event['completed'] and not event.get('pairingError') for event in trace))
        if case['case'] == 'failover':
            chain = rows[0]['attempts']
            check(label + ' same downstream usage row crosses distinct pools', case['same_downstream_request_failover_verified'] is True
                  and [attempt['status'] for attempt in chain] == [500, 200]
                  and [attempt['action'] for attempt in chain] == ['retry_next', 'success']
                  and len({attempt['pool_id_sha256'] for attempt in chain}) == 2
                  and [attempt['pool_label_sha256'] for attempt in chain] == [event['account_hash'] for event in trace]
                  and trace[0]['inputSha256'] == trace[1]['inputSha256']
                  and rows[0]['inference_attempts']['consumed'] == rows[0]['inference_attempts']['externalAttempts'] == 2)
        if case['case'] == 'long_stream':
            check(label + ' actual long stream over30seconds', trace[0]['completed'] and not trace[0]['reset']
                  and trace[0]['finishedMs'] - trace[0]['startedMs'] >= 30000
                  and trace[0]['emittedTextChunks'] == case['client']['partial_text_events'] == 35)
        if case['case'] == 'disconnect':
            check(label + ' real stream reset followed by nonstream recovery', trace[0]['reset'] and not trace[0]['completed']
                  and trace[0]['requestedStream'] and not trace[1]['requestedStream'] and trace[1]['completed']
                  and [row['status'] for row in rows] == ['stream_error', 'success']
                  and [row['usageSource'] for row in rows] == ['request_estimate', 'upstream_metadata']
                  and cli_ids == [rows[1]['request_id_sha256']] and rows[1]['compatInputTokens'] == 1234
                  and rows[1]['outputTokens'] == 24)
        summaries.append({'case': case['case'], 'requests': count, 'usageRecords': len(rows), 'attempts': attempts,
                          'upstreamCalls': len(trace), 'captureEvents': capture['event_count'],
                          'captureSha256': capture['events_sha256'], 'verdict': case['verdict'],
                          'partialTextEvents': case['client']['partial_text_events'],
                          'longStreamMs': trace[0]['finishedMs'] - trace[0]['startedMs'] if case['case'] == 'long_stream' else None})
    check(name + ' usage IDs disjoint across cases', len(all_ids) == len(set(all_ids)) == 9)
    cleanup = {item['check']: item for item in report['cleanup']}
    check(name + ' all six cleanup checks', len(cleanup) == 6 and report['cleanup_all_pass'] is True
          and all(item['passed'] is True and item['detail']['passed'] is True for item in cleanup.values()))
    processes = cleanup['owned_processes_stopped']['detail']['processes']
    check(name + ' all owned processes gone', len(processes) == 8 and all(item['alive'] is False for item in processes))
    redis = cleanup['owned_redis_namespace_removed']['detail']
    check(name + ' only owned Redis keys removed', redis['foreign_keys_deleted'] == redis['remaining_db13_keys'] == 0
          and redis['deleted_owned_keys'] == 2)
    check(name + ' frozen binary unchanged', cleanup['frozen_binary_integrity']['detail']['sha256_after'] == report['expected_binary_sha256'])
    b16[name] = {'reportSha256': loaded_sha, 'candidateSha256': report['expected_binary_sha256'],
                  'cliVersion': report['cli_version'], 'cliSha256': cli_sha,
                  'mockSha256': report['mock_process']['script_sha256'], 'cases': summaries,
                  'cleanupChecks': len(cleanup), 'cleanupAllPass': True}
current, baseline = data['current'], data['baseline']
check('B16 current candidate and baseline identity', current['expected_binary_sha256'] == CANDIDATE
      and baseline['management_schema'] == 'claude-v1.0.19' and baseline['binary_version'] == 'claude-pool 1.0.19'
      and baseline['baseline_source_commit'] == '6ed4599d6a5f862fdbd1c629693d2a0958e095b0')
check('B16 same actual CLI and mock', current['cli_binary_sha256'] == baseline['cli_binary_sha256']
      and current['cli_version'] == baseline['cli_version']
      and current['mock_process']['script_sha256'] == baseline['mock_process']['script_sha256'])
check('B16 current local mock source equals recorded source', sha(G7 / 'claude/tools/cli-controlled-upstream.mjs') == current['mock_process']['script_sha256'])
comparison = data['comparison']
check('B16 comparison bound to exact original reports', comparison['current_report_sha256'] == b16['current']['reportSha256']
      and comparison['baseline_report_sha256'] == b16['baseline']['reportSha256']
      and comparison['all_compared_semantic_fields_equal'] is True
      and tuple(row['case'] for row in comparison['cases']) == CASES)
for old_case, new_case, recorded in zip(baseline['cases'], current['cases'], comparison['cases']):
    old, new = compare.semantics(old_case), compare.semantics(new_case)
    check('B16 independently recomputed semantics ' + old_case['case'], old == new
          and recorded['baseline'] == old and recorded['current'] == new and recorded['differences'] == [])
audit = {
    'status': 'B2_B16_PASS_OTHER_G7_GATES_NOT_INFERRED', 'candidateSha256': CANDIDATE,
    'b2': {'verdict': 'PASS', 'phases': phase_rows, 'measurementRequests': 120, 'measurementSuccesses': 120,
           'warmups': 6, 'cancelledBlockers': 6, 'upstreamArrivals': len(arrivals),
           'observations': len(b2['observations']), 'saturation': saturation_rows,
           'finalDrainSamples': len(final_samples), 'cleanup': data['b2Lifecycle']['cleanup'],
           'runtimeRestored': True, 'storageReadiness': b2['storage'],
           'secondFailurePreserved': {'verdict': 'FAIL', 'phaseCount': 1, 'requests': 24,
                                      'geminiHeldHttpStatus': 401, 'geminiUpstreamArrivals': 0,
                                      'cleanupChecks': 6, 'diagnosedAsToolAuthDefect': True}},
    'b16': b16, 'comparedSemanticsEqual': True,
    'auditChecks': len(checks), 'auditCheckNames': checks,
    'sources': [{'name': name, 'path': path, 'bytes': (G7 / path).stat().st_size, 'sha256': sha(G7 / path)}
                for name, path in SOURCES.items()],
    'boundaries': [
        'Read existing explicit files only; no Cargo, client invocation, service, database, network or source/oracle modification.',
        'B2 observations are periodic samples, not a proof of continuous state between samples; exact arrivals independently correlate each measurement marker.',
        'B16 raw captures were deleted by the owned-directory cleanup. This audit validates retained capture summaries, hashes, exact usage association and counts; it does not claim to parse raw event sequences again.',
        'Strict mock source validates Read tool IDs, order, successful tool_result pairing and expected fixture content before reporting pairs=1/2.',
        'Same native CLI and controlled synthetic upstream six-case semantics only; real upstream, signed thinking, agents/MCP, general equivalence and performance regression absence are not proven.',
        'The old v1.0.19 usage schema has no platform field (retained as null); current usage rows explicitly record claude. This intentional schema difference is outside the existing semantic comparator field set.',
        'B15 remains 42PASS/2FAIL; full and no-default final status belong to the main workflow and are not inferred here.',
        'Cleanup is preserved lifecycle evidence. No new probes against databases, Redis or ports were run.',
    ]}
(G7 / 'b2-b16-final-review.json').write_text(json.dumps(audit, ensure_ascii=False, indent=2) + '\n')
print(json.dumps({'status': audit['status'], 'checks': len(checks), 'b2MeasurementSuccesses': 120,
                  'b16CasesPerVersion': 6, 'cleanupAllPass': True}))
