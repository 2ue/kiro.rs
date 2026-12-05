#!/usr/bin/env python3
"""Incremental read-only final evidence audit; reuse the frozen completed audit."""
from pathlib import Path
import hashlib
import importlib.util
import json
import re
import sys

sys.dont_write_bytecode = True
G7 = Path(__file__).resolve().parent.parent
REPO = G7.parents[2]
CANDIDATE = '5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87'
QUICK_SCHEDULER = 'normal sudden_burst sustained_overload burst_with_errors_recovering burst_with_short_outage burst_with_long_outage single_account_failing connection_resets long_stream_burst mid_stream_resets client_timeouts burst_errors_then_recover burst_errors_never_recover sudden_burst_sustained heterogeneous_accounts accounts_suspended_then_restored'.split()
QUICK_OVERLOAD = 'steady_ok spike_sub2api storm_5xx storm_429 queue_overflow'.split()
checks = []
sources = []


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check(label, value):
    if not value:
        raise AssertionError(label)
    checks.append(label)


def read(relative):
    path = G7 / relative
    raw = path.read_bytes()
    sources.append({'path': relative, 'bytes': len(raw), 'sha256': hashlib.sha256(raw).hexdigest()})
    return json.loads(raw) if path.suffix == '.json' else raw.decode()


prior = read('runtime-candidate-final-review.json')
check('reuse prior3629 completed audit exact freeze', prior['auditChecks'] == 3629
      and prior['candidateSha256'] == CANDIDATE
      and sha(G7 / 'runtime-candidate-final-review.json') == 'f7dd918041885d865e23ee1db7664373dd90f6d638d68eea305e13ae1cbd367c')
final_sources = read('runtime-fix-gates/final-source-hashes.json')
check('same335 final source snapshot zero drift', len(final_sources['files']) == 335
      and all(sha(REPO / path) == expected for path, expected in final_sources['files'].items()))
quick_dir = 'runtime/quick-runtime_fix_20261205_m-results'
check('quick exact21 report population plus lifecycle', {path.stem for path in (G7 / quick_dir).glob('*.json')}
      == set(QUICK_SCHEDULER + QUICK_OVERLOAD + ['lifecycle']))
summary = read(quick_dir + '/SUMMARY.md')
check('quick original totalPASS', summary.rstrip().endswith('总结果：**PASS**'))
quick_cases = []
for name in QUICK_SCHEDULER + QUICK_OVERLOAD:
    report = read(quick_dir + '/' + name + '.json')
    check('quick ' + name + 'report and summaryPASS', report['verdict'] == 'PASS' and not report['problems']
          and re.search(r'^\| ' + re.escape(name) + r' \|.*\| PASS \|$', summary, re.M))
    if name in QUICK_SCHEDULER:
        check('quick ' + name + 'all phasesPASS', bool(report['phases'])
              and all(phase['verdict'] == 'PASS' and not phase['problems'] for phase in report['phases']))
    else:
        check('quick ' + name + 'drained originaldeadline five samples', report['unfinishedArrivals'] == 0
              and report['accountsSummary']['inFlightTotal'] == report['accountsSummary']['queuedRequests'] == 0
              and report['drainEvidence']['completedWithinDeadline'] and report['drainEvidence']['consecutiveEmpty'] >= 5
              and all(sample['queued'] == sample['globalInFlight'] == sample['pendingReleases'] == 0 for sample in report['timeline'][-5:]))
    quick_cases.append({'case': name, 'verdict': report['verdict']})
quick_lifecycle = read(quick_dir + '/lifecycle.json')
check('quick candidate exit0 cleanup6', quick_lifecycle['sha256'] == CANDIDATE and quick_lifecycle['exitCode'] == 0
      and quick_lifecycle['cleanupAllPass'] and len(quick_lifecycle['cleanup']) == 6 and all(quick_lifecycle['cleanup'].values()))
current_path = 'runtime/claude-runtime-fix-20261205-kkkk/g7-claude-evidence-6q7_87xo/report.json'
baseline_path = 'runtime/claude-baseline-final-20261205-b/g7-claude-evidence-frchmmyb/report.json'
comparison_path = 'runtime/claude-runtime-length-matched-comparison-20261205-kkkk.json'
current, baseline, comparison = read(current_path), read(baseline_path), read(comparison_path)
check('kkkk actual5804 sixPASS cleanup6', current['expected_binary_sha256'] == CANDIDATE
      and current['all_requested_cases_pass'] and current['cleanup_all_pass']
      and len(current['cases']) == len(current['cleanup']) == 6
      and all(case['verdict'] == 'PASS' and case['exit_code'] == 0 and not case['timeout'] for case in current['cases'])
      and all(item['passed'] for item in current['cleanup']))
check('same actual CLI and mock before comparison', baseline['cli_binary_sha256'] == current['cli_binary_sha256']
      and baseline['cli_version'] == current['cli_version']
      and baseline['mock_process']['script_sha256'] == current['mock_process']['script_sha256'])
check('comparison binds exact oldbaseline and current hashes', comparison['baseline_report_sha256'] == sha(G7 / baseline_path)
      and comparison['current_report_sha256'] == sha(G7 / current_path)
      and comparison['all_compared_semantic_fields_equal'] is True)
spec = importlib.util.spec_from_file_location('original_compare_only', G7 / 'claude/tools/compare_reports.py')
compare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compare)
associations = []
for old_case, new_case, recorded in zip(baseline['cases'], current['cases'], comparison['cases']):
    old, new = compare.semantics(old_case), compare.semantics(new_case)
    check('original comparator exact equality ' + new_case['case'], old == new == recorded['baseline'] == recorded['current']
          and recorded['differences'] == [])
    association = new_case['proxy_usage_association']
    rows = new_case['proxy_usage_records']
    ids = {row['request_id_sha256'] for row in rows}
    check('kkkk exact usage association ' + new_case['case'], association['complete'] and association['cli_ids_are_capture_subset']
          and not association['missing_request_id_sha256'] and association['capture_dropped_events'] == 0
          and association['capture_stop_reason'] == 'admin_stop'
          and len(rows) == association['expected_request_count'] == association['matched_record_count']
          and ids == set(association['request_id_sha256'])
          and set(association['cli_assistant_request_id_sha256']) <= ids
          and sum(len(row['attempts']) for row in rows) == association['matched_attempt_count'])
    associations.append({'case': new_case['case'], 'requests': len(rows), 'attempts': association['matched_attempt_count'],
                         'upstreamCalls': association['upstream_call_count'], 'complete': True})
tools = next(case for case in current['cases'] if case['case'] == 'tools')
old_tools = next(case for case in baseline['cases'] if case['case'] == 'tools')
check('real equal path lengths predicted estimate now confirmed', len(tools['controlled_upstream']['control']['fixtureDir'])
      == len(old_tools['controlled_upstream']['control']['fixtureDir']) == 178
      and [row['totalInputTokens'] for row in tools['proxy_usage_records']] == [392, 487, 582])
old_false_path = 'runtime/claude-runtime-fix-comparison-20261205-k.json'
old_false = read(old_false_path)
check('old k false unchanged retained', old_false['all_compared_semantic_fields_equal'] is False
      and sha(G7 / old_false_path) == next(item['sha256'] for item in read('runtime-claude-comparison-review.json')['sources']
                                        if item['path'] == old_false_path))
review = {'status': 'LOCAL_ACTIONABLE_WORK_COMPLETE_ACCEPTANCE_LIMITS_RETAINED', 'candidateSha256': CANDIDATE,
          'priorAuditSha256': sha(G7 / 'runtime-candidate-final-review.json'), 'priorAuditChecks': 3629,
          'incrementalAuditChecks': len(checks), 'finalSourceFiles': 335, 'sourceDrift': 0,
          'quickM': {'counts': {'PASS': 21, 'FAIL': 0}, 'cases': quick_cases, 'lifecycle': quick_lifecycle},
          'claudeMatched': {'report': current_path, 'comparison': comparison_path, 'baselineRole': 'Explicit old1.0.19 reference only, not5804 runtime validation',
                             'sixCasesPASS': True, 'cleanup6PASS': True, 'sameCLIAndMock': True,
                             'allOriginalSemanticFieldsEqual': True, 'associations': associations,
                             'actualFixtureDirChars': 178, 'actualToolsTotalInputTokens': [392, 487, 582]},
          'oldKFalseRetained': True, 'pendingLocalRuns': [],
          'unmet': ['B15 Gemini CLI two silent posterror FAIL', 'G3 real Gemini accounts/recordings not supplied',
                    'G4 official seed/real fixture directory acceptance not supplied', 'Publish/release gates not fulfilled',
                    'Full i aggregate persisted usage drops273338; no zero-loss claim'],
          'sources': sources,
          'boundaries': ['Only incremental quick/Claude checks; prior completed audit reused by frozen hash rather than rerunning broad tests.',
                         'Old baseline is required comparison reference, explicitly labeled; no96d8PASS substitutes for5804 acceptance.',
                         'Prior snapshot retains then-pending fields; this increment supersedes only their completion state, not history.',
                         'No CLI/Cargo/service/DB/network or product/docs changes. Raw server/config/credential bodies excluded.']}
(G7 / 'runtime-candidate-final-increment-review.json').write_text(json.dumps(review, ensure_ascii=False, indent=2) + '\n')
print(json.dumps({'status': review['status'], 'checks': len(checks), 'quick': 21, 'Claude': 6, 'equal': True, 'drift': 0}))
