#!/usr/bin/env python3
"""Read completed defaults/quick files and preserve the original full failure."""
from pathlib import Path
import hashlib
import json
import re

G7 = Path(__file__).resolve().parent.parent
REPO = G7.parents[2]
CANDIDATE = '96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7'
DEFAULTS = 'normal sudden_burst sustained_overload burst_with_errors_recovering heterogeneous_accounts long_streams_hold_slots mid_stream_resets sudden_burst_sustained'.split()
QUICK_SCHEDULER = 'normal sudden_burst sustained_overload burst_with_errors_recovering burst_with_short_outage burst_with_long_outage single_account_failing connection_resets long_stream_burst mid_stream_resets client_timeouts burst_errors_then_recover burst_errors_never_recover sudden_burst_sustained heterogeneous_accounts accounts_suspended_then_restored'.split()
QUICK_OVERLOAD = 'steady_ok spike_sub2api storm_5xx storm_429 queue_overflow'.split()
checks = []
sources = []


def check(label, value):
    if not value:
        raise AssertionError(label)
    checks.append(label)


def read(path):
    path = Path(path)
    raw = path.read_bytes()
    sources.append({'path': str(path.relative_to(G7)) if path.is_relative_to(G7) else str(path.relative_to(REPO)),
                    'bytes': len(raw), 'sha256': hashlib.sha256(raw).hexdigest()})
    return raw.decode()


candidate_path = G7 / 'candidate/claude-pool'
hasher = hashlib.sha256()
with candidate_path.open('rb') as stream:
    for chunk in iter(lambda: stream.read(1024 * 1024), b''):
        hasher.update(chunk)
check('current frozen candidate actual SHA', hasher.hexdigest() == CANDIDATE)
check('recorded candidate SHA matches actual', read(G7 / 'candidate/sha256.txt').split()[0] == CANDIDATE)
frozen = json.loads(read(G7 / 'source-hashes-final.json'))
check('final product source hashes remain zero drift', all(hashlib.sha256((REPO / path).read_bytes()).hexdigest() == value for path, value in frozen.items()))
runner = read(REPO / 'scripts/loadtest/run-acceptance-matrix.sh')
check('defaults runner uses code default mode', 'export USE_CODE_DEFAULTS=1' in runner)
modes = {}
for mode, folder, expected in (
    ('defaults', 'defaults-final_20261205_e-results', DEFAULTS),
    ('quick', 'quick-final_20261205_f-results', QUICK_SCHEDULER + QUICK_OVERLOAD),
):
    root = G7 / 'runtime' / folder
    check(mode + ' exact unique report population', len(set(expected)) == len(expected)
          and {path.stem for path in root.glob('*.json')} == set(expected + ['lifecycle']))
    summary = read(root / 'SUMMARY.md')
    check(mode + ' original SUMMARY totalPASS', summary.rstrip().endswith('总结果：**PASS**'))
    lifecycle = json.loads(read(root / 'lifecycle.json'))
    check(mode + ' candidate mode exit and cleanup6of6', lifecycle['mode'] == mode and lifecycle['exitCode'] == 0
          and lifecycle['sha256'] == CANDIDATE and Path(lifecycle['candidate']) == candidate_path
          and lifecycle['cleanupAllPass'] is True and len(lifecycle['cleanup']) == 6
          and all(value is True for value in lifecycle['cleanup'].values())
          and Path(lifecycle['output']) == root)
    cases = []
    for name in expected:
        report = json.loads(read(root / (name + '.json')))
        check(mode + '/' + name + ' original report and summaryPASS', report['verdict'] == 'PASS' and not report['problems']
              and bool(re.search(r'^\| ' + re.escape(name) + r' \|.*\| PASS \|$', summary, re.M)))
        overload = mode == 'quick' and name in QUICK_OVERLOAD
        phases = report['phases']
        check(mode + '/' + name + ' complete phases', bool(phases))
        for phase in phases:
            if overload:
                check(mode + '/' + name + ' attempt status population', phase['attempts'] == sum(phase['byStatus'].values()))
            else:
                check(mode + '/' + name + ' original phasePASS and population', phase['verdict'] == 'PASS'
                      and not phase['problems'] and phase['total'] == sum(phase['byStatus'].values()))
        resource = report['resources']
        check(mode + '/' + name + ' live measured resource snapshots', all(resource[stage]['alive'] is True
              and resource[stage]['sampled'] is True for stage in ('start', 'end')))
        if overload:
            check(mode + '/' + name + ' final drains and limits', report['accountsSummary']['inFlightTotal'] == 0
                  and report['accountsSummary']['queuedRequests'] == 0 and report['unfinishedArrivals'] == 0
                  and report['accountsOverConcurrency'] == report['accountsOverRpm'] == 0
                  and len(report['timeline']) >= 5 and all(sample['queued'] == 0 for sample in report['timeline'][-5:]))
        cases.append({'case': name, 'group': 'overload' if overload else 'scheduler', 'verdict': report['verdict'],
                      'phaseCount': len(phases), 'resources': resource,
                      'accountsSummary': report.get('accountsSummary'), 'unfinishedArrivals': report.get('unfinishedArrivals'),
                      'tailFiveQueued': [sample.get('queued') for sample in report['timeline'][-5:]] if overload else None})
    modes[mode] = {'run': str(root.relative_to(G7)), 'caseCount': len(cases), 'counts': {'PASS': len(cases), 'FAIL': 0},
                   'lifecycle': lifecycle, 'cases': cases}
full_root = G7 / 'runtime/full-final_20261205_d-results'
full_queue = json.loads(read(full_root / 'queue_overflow.json'))
quick_queue = json.loads((G7 / modes['quick']['run'] / 'queue_overflow.json').read_text())
check('original full queueFAIL retained separately from quickPASS', full_queue['verdict'] == 'FAIL'
      and full_queue['accountsSummary']['inFlightTotal'] == 39 and full_queue['accountsSummary']['queuedRequests'] == 8
      and full_queue['unfinishedArrivals'] == 266 and quick_queue['verdict'] == 'PASS'
      and quick_queue['accountsSummary']['inFlightTotal'] == quick_queue['accountsSummary']['queuedRequests'] == quick_queue['unfinishedArrivals'] == 0)
full_lifecycle = json.loads(read(full_root / 'lifecycle.json'))
check('original full lifecycle remains exit1', full_lifecycle['exitCode'] == 1 and full_lifecycle['sha256'] == CANDIDATE)
review = {'status': 'DEFAULTS8_QUICK21_PASS_ORIGINAL_FULL_FAIL_RETAINED', 'candidateSha256': CANDIDATE,
          'actualCandidateHashChecked': True, 'sourceFreezeFiles': len(frozen), 'sourceDrift': 0, 'modes': modes,
          'quickQueueReview': {'verdict': 'PASS', 'sameCandidateAsOriginalFull': True, 'tailFiveQueued': [0] * 5,
                               'inFlight': 0, 'queue': 0, 'unfinished': 0,
                               'doesNotReclassifyOriginalFullFail': True},
          'auditChecks': len(checks), 'sources': sources,
          'boundaries': ['Existing completed files only; no Cargo/client/service/DB/network execution and no original result changes.',
                         'Candidate hash is checked by reading the existing binary; it is not launched or packaged.',
                         'Original full run remains34PASS4FAIL and usage-drops observed. quick queuePASS is a separate run and does not erase the full failure.',
                         'Defaults runner declares USE_CODE_DEFAULTS=1; this audit checks the retained mode/results, not a fresh management API read.',
                         'No independent complete usage-persistence evidence is supplied by these mode reports.',
                         'Upcoming full rerun after tool observation corrections must use a distinct directory and evidence identity.']}
(G7 / 'modes-final-review.json').write_text(json.dumps(review, ensure_ascii=False, indent=2) + '\n')
print(json.dumps({'status': review['status'], 'checks': len(checks), 'defaults': 8, 'quick': 21, 'sourceDrift': 0}))
