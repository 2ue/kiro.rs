#!/usr/bin/env python3
"""Remove only this feature's two config locations before loading an older binary.

Use a freshly read export/file. This does not call admin APIs or write a database.
The PostgreSQL runtime_config row needs the companion transactional SQL cleanup
while the newer service is stopped, since a newer writer normalizes the item back in.
"""
import argparse
import copy
import hashlib
import json
import os
from pathlib import Path

ITEM = 'integerOutputConstraint'


def remove_item(config):
    result = copy.deepcopy(config)
    removed = []
    injection = result.get('promptInjection')
    if not isinstance(injection, dict):
        return result, removed
    defaults = injection.get('defaults')
    if isinstance(defaults, dict) and ITEM in defaults:
        del defaults[ITEM]
        removed.append(['promptInjection', 'defaults', ITEM])
    overrides = injection.get('pathOverrides')
    if isinstance(overrides, dict):
        for prefix, items in overrides.items():
            if isinstance(items, dict) and ITEM in items:
                del items[ITEM]
                removed.append(['promptInjection', 'pathOverrides', prefix, ITEM])
    return result, removed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('input', type=Path)
    parser.add_argument('output', type=Path, help='new private output; existing files are never overwritten')
    args = parser.parse_args()
    original = json.loads(args.input.read_text())
    if not isinstance(original, dict):
        raise SystemExit('Configuration must be a JSON object')
    cleaned, removed = remove_item(original)
    payload = (json.dumps(cleaned, ensure_ascii=False, indent=2) + '\n').encode()
    fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'wb') as file:
        file.write(payload)
        file.flush()
        os.fsync(file.fileno())
    print(json.dumps({'removed_paths': removed, 'output_sha256': hashlib.sha256(payload).hexdigest(), 'output_mode': '0600'}))


if __name__ == '__main__':
    main()
