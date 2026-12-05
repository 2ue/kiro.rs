#!/usr/bin/env python3
"""Compare only recorded A13 controlled-upstream semantics, never real upstream equivalence."""
import argparse
import hashlib
import json
import os
from pathlib import Path

CASES = ('normal', 'stream', 'tools', 'failover', 'long_stream', 'disconnect')


def load_report(path):
    raw = Path(path).read_bytes()
    report = json.loads(raw)
    if report.get('scope') != 'real_claude_cli_with_controlled_synthetic_upstream':
        raise ValueError('unexpected report scope')
    cases = report.get('cases', [])
    if tuple(item['case'] for item in cases) != CASES:
        raise ValueError('all six ordered cases are required')
    if not report.get('cleanup_all_pass') or not report.get('all_requested_cases_pass'):
        raise ValueError('complete passing cases and cleanup required; preserve original failures separately')
    if any(not (item.get('proxy_usage_association') or {}).get('complete') for item in cases):
        raise ValueError('complete exact case usage association required for all six cases')
    return report, hashlib.sha256(raw).hexdigest()


def semantics(case):
    trace = case['controlled_upstream']['events']
    client = case['client']
    return {
        'verdict': case['verdict'],
        'client_exit': case['exit_code'],
        'timeout': case['timeout'],
        'terminal_errors': client['errors'],
        'terminal_usage': client['terminal_usage'],
        'tools': client['tools'],
        'upstream_statuses': [event.get('status') for event in trace],
        'upstream_models': [event.get('model') for event in trace],
        'tool_pairs': [event.get('pairs') for event in trace],
        'completed_upstream_calls': sum(bool(event.get('completed')) for event in trace),
        'forced_resets': sum(bool(event.get('reset')) for event in trace),
        'same_downstream_request_failover_verified': case.get('same_downstream_request_failover_verified'),
        'proxy_usage': [{key: row.get(key) for key in (
            'endpoint', 'stream', 'model', 'status', 'usageSource', 'totalInputTokens',
            'compatInputTokens', 'billableInputTokens', 'outputTokens',
            'cacheReadInputTokens', 'cacheCreationInputTokens', 'usageProjectionApplied')}
            for row in case.get('proxy_usage_records', [])],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--baseline', required=True)
    parser.add_argument('--current', required=True)
    parser.add_argument('--output', required=True)
    args = parser.parse_args()
    runtime_root = Path(__file__).resolve().parent.parent.parent / 'runtime'
    output = Path(args.output).resolve()
    if not output.is_relative_to(runtime_root) or output == runtime_root:
        parser.error('comparison output must be under worktree G7 runtime')
    baseline, old_sha = load_report(args.baseline)
    current, new_sha = load_report(args.current)
    if baseline.get('management_schema') != 'claude-v1.0.19':
        raise ValueError('baseline must use explicit claude-v1.0.19 schema')
    if baseline.get('binary_version') != 'claude-pool 1.0.19':
        raise ValueError('baseline binary version was not verified')
    for report in (baseline, current):
        provenance = report.get('cli_provenance') or {}
        if (not provenance.get('explicit_frozen_executable') or not provenance.get('integrity_before_cases')
                or not provenance.get('integrity_after') or not provenance.get('known_native_package_binary')
                or provenance.get('launch_file_sha256') != report['cli_binary_sha256']
                or provenance.get('declared_sha256') != report['cli_binary_sha256']
                or provenance.get('package_native_sha256') != report['cli_binary_sha256']
                or provenance.get('sha256_after') != report['cli_binary_sha256']
                or report.get('cli_version') != str(provenance.get('package_version')) + ' (Claude Code)'):
            raise ValueError('known native package CLI with matching version and before/after hashes required')
    if baseline['cli_version'] != current['cli_version']:
        raise ValueError('reports use different CLI versions')
    if baseline['cli_binary_sha256'] != current['cli_binary_sha256']:
        raise ValueError('reports use different actual CLI binaries')
    if baseline['mock_process']['script_sha256'] != current['mock_process']['script_sha256']:
        raise ValueError('reports use different controlled upstream scripts')
    rows = []
    for old_case, new_case in zip(baseline['cases'], current['cases']):
        old, new = semantics(old_case), semantics(new_case)
        rows.append({'case': old_case['case'], 'baseline': old, 'current': new,
                     'differences': [key for key in old if old[key] != new[key]],
                     'baseline_partial_events': old_case['client']['partial_text_events'],
                     'current_partial_events': new_case['client']['partial_text_events'],
                     'baseline_elapsed_seconds': old_case['elapsed_seconds'],
                     'current_elapsed_seconds': new_case['elapsed_seconds']})
    result = {'scope': 'same_cli_and_controlled_upstream_six_case_semantic_comparison',
              'baseline_report_sha256': old_sha, 'current_report_sha256': new_sha,
              'cases': rows, 'all_compared_semantic_fields_equal': all(not row['differences'] for row in rows),
              'not_proven': ['real_upstream_compatibility', 'signed_thinking',
                             'real_subscription_or_Gemini_accounts', 'general_behavior_equivalence',
                             'performance_regression_absence']}
    fd = os.open(args.output, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    with os.fdopen(fd, 'w') as stream:
        json.dump(result, stream, indent=2)
        stream.write('\n')
    print(json.dumps({'output': args.output, 'all_compared_semantic_fields_equal':
                      result['all_compared_semantic_fields_equal']}))


if __name__ == '__main__':
    main()
