#!/usr/bin/env python3
"""Read completed local gate files; never execute tests, clients or services."""
from pathlib import Path
import collections
import hashlib
import json
import re

G7 = Path(__file__).resolve().parent.parent
REPO = G7.parents[2]
checks = []
files = []


def check(label, value):
    if not value:
        raise AssertionError(label)
    checks.append(label)


def read(name):
    path = G7 / name
    raw = path.read_bytes()
    files.append({'path': name, 'bytes': len(raw), 'sha256': hashlib.sha256(raw).hexdigest()})
    return raw.decode()


def test_log(name, expected):
    text = read(name)
    summary = re.findall(r'^test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; '
                         r'(\d+) measured; (\d+) filtered out; finished in ([\d.]+)s$', text, re.M)
    check(name + ' one complete summary', len(summary) == 1)
    state, passed, failed, ignored, measured, filtered, seconds = summary[0]
    check(name + ' exact final verdict population', state == 'ok'
          and tuple(map(int, (passed, failed, ignored))) == expected)
    starts = list(re.finditer(r'^test (\S+)(?: - should panic)? \.\.\. ', text, re.M))
    rows = []
    for index, start in enumerate(starts):
        end = starts[index + 1].start() if index + 1 < len(starts) else text.index('test result:', start.end())
        segment = text[start.end():end].strip()
        verdict = segment.splitlines()[0].split()[0].rstrip(',') if segment else ''
        if verdict not in ('ok', 'ignored', 'FAILED'):
            verdict = segment.splitlines()[-1].strip()
        check(name + ' verdict ' + start.group(1), verdict in ('ok', 'ignored', 'FAILED'))
        rows.append((start.group(1), verdict))
    counts = collections.Counter(value for _, value in rows)
    check(name + ' independently counted unique tests', len(rows) == len(set(key for key, _ in rows))
          == sum(expected) and (counts['ok'], counts['FAILED'], counts['ignored']) == expected)
    return {'path': name, 'passed': int(passed), 'failed': int(failed), 'ignored': int(ignored),
            'filtered': int(filtered), 'seconds': float(seconds), 'tests': dict(rows)}


results = {
    'default': test_log('full-default-final.log', (1683, 0, 13)),
    'noDefault': test_log('full-no-default-final.log', (1683, 0, 13)),
    'timing': test_log('timing-final.log', (8, 0, 0)),
    'gemini': test_log('gemini-final-targeted.log', (178, 0, 0)),
    'deadlinePure': test_log('capacity-deadline-final.log', (2, 0, 0)),
}
check('full suites have identical test populations and outcomes', results['default']['tests'] == results['noDefault']['tests'])
original_failures = {
    'deadline-final-recheck.log': 'dispatch::tests::failover::account_dispatch_uses_shared_request_deadline_before_pool_timeout',
    'model-retry-final-recheck.log': 'dispatch::tests::failover::account_not_found_invalid_model_uses_default_cross_pool_retry_status_codes',
    'platform-migration-final-recheck.log': 'storage::postgres::schema::platform_migration_tests::platform_column_migration_preserves_legacy_rows_json_and_rejects_unknown_accounts',
    'dashboard-migration-final-recheck.log': 'storage::postgres::tests::postgres_startup_migration_repairs_usage_dashboard_upgrade_columns',
}
for path, test in original_failures.items():
    result = test_log(path, (1, 0, 0))
    check(path + ' exact original test and full suites', result['tests'] == {test: 'ok'}
          and all(results[name]['tests'].get(test) == 'ok' for name in ('default', 'noDefault')))
    results[path] = result

clippy = read('clippy-final.log')
check('Clippy final baseline accepted549of573', 'Clippy emitted 549 warnings; the checked-in baseline allows 573.' in clippy
      and 'baseline exceeded' not in clippy and 'Finished `dev` profile' in clippy)
for path in ('check-no-default-final.log', 'build-final.log'):
    text = read(path)
    check(path + ' finished without compiler error', 'Finished `dev` profile' in text
          and not re.search(r'^error(?:\[|:)', text, re.M))
for path in ('fmt-final.log', 'diff-final.log'):
    check(path + ' no diagnostics', read(path) == '')
check('module dependency gate zero violations', read('module-deps-final.log').strip() == 'Module dependency check: 0 violations.')
check('protocol literal gate zero violations', read('protocol-literals-final.log').strip() == 'Protocol literal check: 0 violations.')
load = read('loadtest-final-tests.log')
check('loadtest pure suite15of15', all(re.search(r'^. ' + key + ' ' + str(value) + '$', load, re.M)
      for key, value in (('tests', 15), ('pass', 15), ('fail', 0), ('cancelled', 0), ('skipped', 0))))
runner = read('run-final-local-gates.sh')
check('gate runner fails on any command error', 'set -euo pipefail' in runner
      and runner.rfind('final-local-gates.PASS') > runner.rfind("'Final source drift'"))
marker = read('final-local-gates.PASS').strip()
check('completed marker is final timestamp', bool(re.fullmatch(r'2026-12-05T\d\d:\d\d:\d\dZ', marker)))
check('gate final freeze succeeded', read('final-local-gates.stdout').strip() == 'final source freeze matches')
read('final-local-gates.stderr')
frozen = json.loads(read('source-hashes-final.json'))
for path, expected in frozen.items():
    check('final source hash ' + path, hashlib.sha256((REPO / path).read_bytes()).hexdigest() == expected)
check('final source population335', len(frozen) == 335)
corrections = json.loads(read('final-corrections-source-freeze.json'))
check('final correction hashes agree with full source freeze', all(frozen[path] == value for path, value in corrections['files'].items()))
early = json.loads(read('failover-first-review-manifest.json'))
read('failover-first-review.md')
read('migration-fixture-fix.md')
read('migration-fixture-source-freeze.json')
read('clippy-items-after-test-module-failure.log')
diff = read('capacity-deadline-fix.diff')
old_additions = '\n'.join(line[1:] for line in diff.splitlines() if line.startswith('+') and not line.startswith('+++')) + '\n'
old_module = old_additions[old_additions.index('#[cfg(test)]\nmod deadline_tests {'):]
start = old_module.index('{')
depth = 0
for index in range(start, len(old_module)):
    depth += (old_module[index] == '{') - (old_module[index] == '}')
    if depth == 0:
        old_module = old_module[:index + 1]
        break
capacity = (REPO / 'src/dispatch/capacity.rs').read_text()
new_module = capacity[capacity.index('#[cfg(test)]\nmod deadline_tests {'):].strip()
check('deadline test module identical and now at file end', new_module == old_module.strip() and capacity.rstrip().endswith(new_module))
check('early deadline historical hash retained distinct', early['productFiles'][0]['sha256'] == 'e9ff256bc5d6e355907858d35e5b13ce7317b46cac4c685c3098949bc8b6ea64'
      and early['productFiles'][0]['sha256'] != frozen['src/dispatch/capacity.rs'])
review = {
    'status': 'COMPLETED_LOCAL_GATES_PASS_G7_OVERALL_NOT_INFERRED', 'finalMarker': marker,
    'tests': {key: {k: v for k, v in value.items() if k != 'tests'} for key, value in results.items()},
    'fullSuitePopulationsEqual': True, 'originalFourFailuresNowPassInExactAndBothFull': True,
    'clippy': {'warnings': 549, 'baselineAllowed': 573, 'passed': True}, 'loadtestPure': {'passed': 15, 'failed': 0},
    'sourceFreeze': {'files': len(frozen), 'drift': 0, 'finalCapacitySha256': frozen['src/dispatch/capacity.rs'],
                     'earlyCapacitySha256': early['productFiles'][0]['sha256'], 'unchangedDeadlineTestModuleMovedToEnd': True},
    'checks': len(checks), 'sources': files,
    'boundaries': ['Existing explicit files only; no test/client/service/DB/network execution by this audit.',
                   'Original failures remain original failures. The original 3s 404 case now passes; these logs do not establish its original root cause.',
                   'The exact case elapsed time includes fixture setup and is not the 3s timeout body duration.',
                   'Earlier markers retain their historical pending fields and hashes; final completion is proven by new logs and final-local-gates.PASS.',
                   'full/defaults/quick runtime matrix results are not archived while running or queued. B15 remains42PASS/2FAIL.']}
(G7 / 'rust-final-review.json').write_text(json.dumps(review, ensure_ascii=False, indent=2) + '\n')
print(json.dumps({'status': review['status'], 'checks': len(checks), 'frozenSources': len(frozen), 'sourceDrift': 0}))
