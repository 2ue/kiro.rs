#!/usr/bin/env python3
"""Audit explicit completed full-matrix files; no service, client or mutable oracle calls."""
from pathlib import Path
import collections
import datetime
import hashlib
import json
import math
import re

G7 = Path(__file__).resolve().parent.parent
REPO = G7.parents[2]
RUN = G7 / 'runtime/full-final_20261205_d-results'
SCHEDULER = 'normal sudden_burst sustained_overload burst_with_errors_recovering burst_with_short_outage burst_with_long_outage single_account_failing connection_resets long_stream_burst mid_stream_resets client_timeouts burst_errors_then_recover burst_errors_never_recover sudden_burst_sustained heterogeneous_accounts accounts_suspended_then_restored long_streams_hold_slots long_stream_sessions mixed_chaos_soak everything_at_once mixed_platform_isolation'.split()
OVERLOAD = 'steady_ok spike_sub2api storm_5xx storm_429 queue_overflow sustained_sub2api long_spike square_sub2api storm_reset storm_midstream spike_with_errors slow_wave slow_accounts_spike spike_impatient long_overload pool_hang pool_trickle'.split()
checks = []
sources = []


def check(label, value):
    if not value:
        raise AssertionError(label)
    checks.append(label)


def digest(path):
    hasher = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            hasher.update(chunk)
    return hasher.hexdigest()


def source(path, content=True):
    path = Path(path)
    sources.append({'path': str(path.relative_to(G7)) if path.is_relative_to(G7) else str(path.relative_to(REPO)),
                    'bytes': path.stat().st_size, 'sha256': digest(path), 'contentArchived': content})
    return path.read_text() if content else None


runner = source(REPO / 'scripts/loadtest/run-acceptance-matrix.sh')
check('full exact declared38 unique population', len(SCHEDULER) == 21 and len(OVERLOAD) == 17
      and len(set(SCHEDULER + OVERLOAD)) == 38)
for name in SCHEDULER + OVERLOAD:
    check('declared case in runner ' + name, name in runner)
check('exact39 result JSON files including lifecycle', {path.stem for path in RUN.glob('*.json')} == set(SCHEDULER + OVERLOAD + ['lifecycle']))
summary = source(RUN / 'SUMMARY.md')
check('original summary retains FAIL total', summary.rstrip().endswith('总结果：**FAIL**'))
reports = {}
rows = []
for group, names in (('scheduler', SCHEDULER), ('overload', OVERLOAD)):
    for name in names:
        report = json.loads(source(RUN / (name + '.json')))
        reports[name] = report
        verdict = report['verdict']
        check(name + ' original PASS or FAIL verdict', verdict in ('PASS', 'FAIL'))
        check(name + ' summary matches original verdict', bool(re.search(
            r'^\| ' + re.escape(name) + r' \|.*\| ' + verdict + r' \|$', summary, re.M)))
        check(name + ' original verdict problems agree', bool(report['problems']) == (verdict == 'FAIL'))
        resource = report['resources']
        for stage in ('start', 'end'):
            sample = resource[stage]
            check(name + ' live measured resource ' + stage, sample['alive'] is True and sample['sampled'] is True
                  and math.isfinite(sample['rssMb']) and sample['rssMb'] > 0
                  and sample['fdByKind']['total'] == sample['fd']
                  and sum(value for key, value in sample['fdByKind'].items() if key != 'total') == sample['fd'])
        check(name + ' resource peak bounds', all(resource['peak'][key] >= max(resource[stage][key] for stage in ('start', 'end')) for key in ('rssMb', 'fd')))
        phases = report['phases']
        if group == 'scheduler' and name != 'mixed_platform_isolation':
            check(name + ' complete passing phases', bool(phases) and all(phase['verdict'] == 'PASS' and not phase['problems'] for phase in phases))
            for phase in phases:
                check(name + '/' + phase['phase'] + ' status population', phase['total'] == sum(phase['byStatus'].values()))
        if group == 'overload':
            check(name + ' complete overload structure', report['capacity'] == 40 and report['accounts'] == 10
                  and report['perConcurrency'] == 4 and bool(phases) and phases[-1]['segment'] == 'drain'
                  and report['accountsOverConcurrency'] == report['accountsOverRpm'] == 0)
            check(name + ' status population sum', all(phase['attempts'] == sum(phase['byStatus'].values()) for phase in phases))
        rows.append({'case': name, 'group': group, 'verdict': verdict, 'problems': report['problems'],
                     'phases': len(phases), 'resources': resource, 'accountsSummary': report.get('accountsSummary'),
                     'unfinishedArrivals': report.get('unfinishedArrivals'),
                     'tailFiveQueued': [sample.get('queued') for sample in report.get('timeline', [])[-5:]] if group == 'overload' else None,
                     'usageDroppedAtScenarioFirstSample': report['timeline'][0].get('usageDropped') if group == 'overload' else None,
                     'usageDroppedAtScenarioLastSample': report['timeline'][-1].get('usageDropped') if group == 'overload' else None,
                     'maxUsageBacklog': max((sample.get('usageBacklog') or 0) for sample in report.get('timeline', [])) if group == 'overload' else None})
counts = {group: dict(collections.Counter(row['verdict'] for row in rows if row['group'] == group)) for group in ('scheduler', 'overload')}
check('exact original counts20of21 and14of17', counts == {'scheduler': {'PASS': 20, 'FAIL': 1}, 'overload': {'PASS': 14, 'FAIL': 3}})
check('exact four failed cases', {row['case'] for row in rows if row['verdict'] == 'FAIL'} == {'mixed_platform_isolation', 'queue_overflow', 'square_sub2api', 'spike_with_errors'})
b2 = reports['mixed_platform_isolation']
check('embedded B2 setup failure remains unmeasured', b2['phases'] == b2['requests'] == []
      and b2['cleanup'] == {'drainMode': 'incomplete_setup_status', 'partitionDrain': True, 'restored': True, 'errors': []}
      and b2['problems'] == ['TimeoutError: The operation was aborted due to timeout'])
queue = reports['queue_overflow']
check('queue_overflow residuals remain exact', queue['accountsSummary']['inFlightTotal'] == 39
      and queue['accountsSummary']['queuedRequests'] == 8 and queue['unfinishedArrivals'] == 266)
for name, tail in (('queue_overflow', [8, 8, 8, 8, 8]), ('square_sub2api', [7, 0, 0, 0, 0]), ('spike_with_errors', [28, 0, 0, 0, 0])):
    check(name + ' exact tail-five queue rule evidence', [sample['queued'] for sample in reports[name]['timeline'][-5:]] == tail)
check('square and spike final account snapshots drained but FAIL preserved', all(
    reports[name]['accountsSummary']['inFlightTotal'] == reports[name]['accountsSummary']['queuedRequests'] == reports[name]['unfinishedArrivals'] == 0
    and reports[name]['verdict'] == 'FAIL' for name in ('square_sub2api', 'spike_with_errors')))
overload_log = source(RUN / 'overload-verdict.log')
check('original overload log exact17 rows and14pass', len(re.findall(r'^(?:PASS|FAIL)  ', overload_log, re.M)) == 17
      and overload_log.rstrip().endswith('14/17 passed'))
check('long sessions20clients30rounds600success', reports['long_stream_sessions']['phases'][0]['total'] == 600
      and reports['long_stream_sessions']['phases'][0]['byStatus'] == {'200': 600}
      and reports['long_stream_sessions']['phases'][0]['rounds'] == [30] * 20)
observer_raw = source(RUN / 'usage-observations.jsonl')
observations = [json.loads(line) for line in observer_raw.splitlines()]
stamps = [datetime.datetime.fromisoformat(row['at']) for row in observations]
check('observer710 ordered samples', len(observations) == 710 and all(a < b for a, b in zip(stamps, stamps[1:])))
valid = [row for row in observations if 'errorType' not in row['writer'] and 'errorType' not in row['ready']]
errors = [row for row in observations if row not in valid]
check('observer709 valid1terminal connection error', len(valid) == 709 and errors == [observations[-1]]
      and errors[0]['ready'] == errors[0]['writer'] == {'errorType': 'URLError'})
check('observer ready and required storage', all(row['ready']['status'] == 'ready'
      and all(row['ready']['checks'].get(key) is True for key in ('postgres', 'redis', 'redisRuntimeEvents'))
      and row['writer']['accepting'] and row['writer']['postgresEnabled'] and row['writer']['writerQueueEnabled']
      and row['writer']['redisEnabled'] is False for row in valid))
counter_names = ('writerAccepted', 'writerFinished', 'backpressuredPersistRecords', 'droppedPersistRecords',
                 'droppedRedisRecords', 'redisWriterAccepted', 'redisWriterFinished')
for key in counter_names:
    check('observer monotone ' + key, all(a['writer'][key] <= b['writer'][key] for a, b in zip(valid, valid[1:])))
last = valid[-1]
check('observer final writer drained but drops nonzero', last['writer']['writerAccepted'] == last['writer']['writerFinished'] == 105223
      and last['writer']['writerQueueAvailable'] == last['writer']['writerQueueCapacity'] == 4096
      and last['writer']['droppedPersistRecords'] == 218599 and last['writer']['backpressuredPersistRecords'] == 216538)
check('observer first already64drops and monotone increase218535', valid[0]['writer']['droppedPersistRecords'] == 64
      and last['writer']['droppedPersistRecords'] - valid[0]['writer']['droppedPersistRecords'] == 218535)
check('observer final dispatch drained', all(last['ready']['dispatch'][key] == 0 for key in ('globalInFlight', 'queuedRequests', 'pendingRedisReleases')))
writer_ranges = {key: {'first': valid[0]['writer'][key], 'last': last['writer'][key],
                       'min': min(row['writer'][key] for row in valid), 'max': max(row['writer'][key] for row in valid)}
                 for key in counter_names + ('writerQueueAvailable',)}
null_queue = [row['at'] for row in valid if row['ready']['dispatch']['queuedRequests'] is None]
check('observer null queued telemetry preserved', len(null_queue) == 1)
lifecycle = json.loads(source(RUN / 'lifecycle.json'))
check('full exit1 and lifecycle cleanup6of6', lifecycle['mode'] == 'full' and lifecycle['exitCode'] == 1
      and lifecycle['cleanupAllPass'] is True and len(lifecycle['cleanup']) == 6
      and all(value is True for value in lifecycle['cleanup'].values())
      and lifecycle['sha256'] == '96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7')
observer_source = source(G7 / 'observe-final-load.py')
check('observer source records endpoint snapshots and stops at lifecycle', '/api/admin/usage-writer-stats' in observer_source
      and "while not (root/'lifecycle.json').exists()" in observer_source)
source(REPO / 'scripts/loadtest/overload-verdict.py')
source(REPO / 'src/usage/recorder.rs', False)
source(RUN / 'server.log', False)
review = {
    'status': 'FULL_FAIL_ORIGINAL_VERDICTS_RETAINED', 'run': str(RUN.relative_to(G7)),
    'population': {'expected': 38, 'actual': 38, 'unique': True, 'scheduler': counts['scheduler'], 'overload': counts['overload'],
                   'total': {'PASS': 34, 'FAIL': 4}}, 'cases': rows,
    'schedulerInterpretation': {'existingTwentyPass': True, 'embeddedB2SetupFail': True, 'separateB2FinalCRemainsPass': True,
                                'overloadDrainFailures': ['queue_overflow', 'square_sub2api', 'spike_with_errors']},
    'usagePersistenceInterpretation': {'zeroDropGatePassed': False, 'observedDroppedPersist': 218599,
        'sampledWindowDropIncrease': 218535, 'notSameAsRejectionSamplerCounter': True,
        'cannotClassifyDroppedRowsAsBillableOrUnbillableFromAggregateSamples': True,
        'finalAcceptedFinishedEqualDoesNotUndoDrops': True},
    'observer': {'samples': len(observations), 'valid': len(valid), 'terminalErrors': errors,
                 'first': valid[0], 'lastValid': last, 'writerCounterRanges': writer_ranges,
                 'queueFullSamples': sum(row['writer']['writerQueueAvailable'] == 0 for row in valid),
                 'maxAcceptedMinusFinished': max(row['writer']['writerAccepted'] - row['writer']['writerFinished'] for row in valid),
                 'nullQueuedTimestamps': null_queue,
                 'dispatchMax': {key: max(row['ready']['dispatch'][key] for row in valid
                                         if isinstance(row['ready']['dispatch'][key], (int, float)))
                                 for key in ('globalInFlight', 'queuedRequests', 'pendingRedisReleases', 'coordinatorAdmissionSaturated')},
                 'runtimeLagMsMax': max(row['ready']['runtimeLagMs'] for row in valid)},
    'resources': {'allStartEndAliveSampled': True, 'rssPeakMb': max(row['resources']['peak']['rssMb'] for row in rows),
                  'fdPeak': max(row['resources']['peak']['fd'] for row in rows),
                  'fdEndMax': max(row['resources']['end']['fd'] for row in rows),
                  'resourceSnapshotsDoNotProveNoLeaks': True},
    'lifecycle': lifecycle, 'auditChecks': len(checks), 'sources': sources,
    'boundaries': ['Existing completed files only; original summaries and verdicts are unchanged; no CLI/Cargo/service/DB/network execution.',
        'No root-cause diagnosis of the three overload failures; other agents own that work.',
        'Scheduler acceptance and usage persistence completeness are separate. No aggregate observation proves every billable request persisted.',
        'droppedPersistRecords is distinct from internal sampled_out_rejection_records. Sampling counter is not exposed by this writer DTO.',
        'Observer started after full began; first sample already has64drops. Ten-second periodic samples do not locate every loss or prove full-run totals at shutdown.',
        'Last successful sample has drained writer; final URLError alone cannot distinguish shutdown timing from endpoint failure.',
        'One queuedRequests=null sample is retained as unavailable telemetry, not converted to zero.',
        'Resources retain fdByKind; high DB FD snapshots are not classified as leaks by this audit.',
        'server.log is hash/size only; its content and credentials are excluded from archives.',
        'defaults and quick remain pending and are excluded. B15 remains42PASS/2FAIL; full remainsFAIL.']}
(G7 / 'full-final-review.json').write_text(json.dumps(review, ensure_ascii=False, indent=2) + '\n')
print(json.dumps({'status': review['status'], 'checks': len(checks), 'population': review['population'],
                  'observerSamples': len(observations), 'droppedPersist': 218599, 'cleanup': True}))
