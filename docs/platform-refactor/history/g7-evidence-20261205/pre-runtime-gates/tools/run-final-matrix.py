#!/usr/bin/env python3
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import subprocess
import time

ROOT = Path(__file__).resolve().parents[3]
G7 = Path(__file__).resolve().parent
RUNTIME = G7 / 'runtime'

def command(args):
    return subprocess.run(args, cwd=ROOT, capture_output=True, text=True, check=True).stdout.strip()

def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def no_listener(port):
    result = subprocess.run(['lsof', '-nP', '-iTCP:'+str(port), '-sTCP:LISTEN', '-t'], capture_output=True, text=True)
    return result.returncode == 1 and not result.stdout.strip() and not result.stderr.strip()

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--mode', choices=['mixed', 'quick', 'defaults', 'full'], required=True)
    parser.add_argument('--id', required=True)
    args = parser.parse_args()
    assert args.id.replace('_', '').isalnum()
    candidate = G7 / 'candidate/claude-pool'
    assert (G7 / 'candidate/READY').is_file()
    candidate_sha = digest(candidate)
    instance = RUNTIME / f'{args.mode}-{args.id}-instance'
    output = RUNTIME / f'{args.mode}-{args.id}-results'
    db = f'g7_{args.mode}_{args.id}'
    assert not output.exists() and not instance.exists()
    assert no_listener(19381) and no_listener(39181)
    assert command(['docker', 'exec', 'platform-refactor-test-redis', 'redis-cli', '-n', '13', 'DBSIZE']) == '0'
    assert command(['docker', 'exec', 'platform-refactor-test-pg', 'psql', '-U', 'claude_pool', '-d', 'postgres', '-Atqc',
                    "SELECT count(*) FROM pg_database WHERE datname='"+db+"'"]) == '0'
    output.mkdir(parents=True)
    env = {**os.environ, 'BIN':str(candidate), 'PG_CONTAINER':'platform-refactor-test-pg',
           'REDIS_CONTAINER':'platform-refactor-test-redis', 'PG_USER':'claude_pool', 'PG_PORT':'35432',
           'REDIS_PORT':'36379', 'REDIS_DB':'13', 'PORT':'19381', 'MOCK_PORT':'39181', 'DB':db,
           'KEY_PREFIX':f'claude_pool:g7:{args.mode}:{args.id}', 'API_KEY':'synthetic-g7-load-request',
           'ADMIN_KEY':'synthetic-g7-load-admin', 'G7_RUNTIME_ROOT':str(RUNTIME), 'D':str(instance), 'OUT_DIR':str(output)}
    modes = ['scenarios', 'mixed_platform_isolation'] if args.mode == 'mixed' else [args.mode]
    started = datetime.datetime.now(datetime.timezone.utc).isoformat()
    monotonic = time.monotonic()
    with (output/'runner.stdout').open('w') as stdout, (output/'runner.stderr').open('w') as stderr:
        result = subprocess.run(['bash', 'scripts/loadtest/run-acceptance-matrix.sh', *modes],
                                cwd=ROOT, env=env, stdout=stdout, stderr=stderr)
    checks = {}
    for port in (19381, 39181):
        checks['noListener'+str(port)] = no_listener(port)
    checks['databaseAbsent'] = command(['docker', 'exec', 'platform-refactor-test-pg', 'psql', '-U', 'claude_pool', '-d', 'postgres', '-Atqc',
                    "SELECT count(*) FROM pg_database WHERE datname='"+db+"'"]) == '0'
    checks['redis13Empty'] = command(['docker', 'exec', 'platform-refactor-test-redis', 'redis-cli', '-n', '13', 'DBSIZE']) == '0'
    checks['instanceAbsent'] = not instance.exists()
    checks['candidateUnchanged'] = digest(candidate) == candidate_sha
    report = {'mode':args.mode, 'startedAt':started, 'seconds':time.monotonic()-monotonic,
              'exitCode':result.returncode, 'candidate':str(candidate), 'sha256':candidate_sha,
              'cleanup':checks, 'cleanupAllPass':all(checks.values()), 'output':str(output)}
    (output/'lifecycle.json').write_text(json.dumps(report, indent=2)+'\n')
    print(json.dumps(report), flush=True)
    return 0 if result.returncode == 0 and report['cleanupAllPass'] else 1

if __name__ == '__main__':
    raise SystemExit(main())
