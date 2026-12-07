"""Pure A13 capture identity and exact usage association helpers."""
import hashlib
import json
import re
from pathlib import Path

ENDPOINT = '/cc/v1/messages'


def digest(value):
    return hashlib.sha256(value if isinstance(value, bytes) else str(value).encode()).hexdigest()


def contains_exact(value, expected):
    if isinstance(value, str):
        return expected in value
    if isinstance(value, list):
        return any(contains_exact(item, expected) for item in value)
    if isinstance(value, dict):
        return any(contains_exact(item, expected) for item in value.values())
    return False


def capture_identity(raw, session_id, marker):
    events = []
    problems = []
    for line in raw.splitlines():
        if not line.strip():
            continue
        try:
            event = json.loads(line)
        except (ValueError, UnicodeError):
            problems.append('capture contains malformed event')
            continue
        if not isinstance(event, dict) or event.get('session') != session_id:
            problems.append('capture event session mismatch')
            continue
        events.append(event)
    requests = []
    seqs = []
    seen = set()
    unrelated = 0
    for event in events:
        seq = event.get('seq')
        if not isinstance(seq, int) or seq < 1:
            problems.append('capture sequence missing or invalid')
        else:
            seqs.append(seq)
        if event.get('type') != 'client_request':
            continue
        data = event.get('data')
        if not isinstance(data, dict) or data.get('endpoint') != ENDPOINT:
            continue
        raw_body = data.get('rawBody')
        if (not isinstance(raw_body, dict) or raw_body.get('encoding') != 'json'
                or not contains_exact(raw_body.get('json'), marker)):
            unrelated += 1
            continue
        request_id = event.get('requestId')
        if not isinstance(request_id, str) or not re.fullmatch(r'req_[A-Za-z0-9_-]{1,128}', request_id):
            problems.append('marked client request lacks valid proxy request ID')
            continue
        if request_id in seen:
            problems.append('proxy request ID captured more than once')
            continue
        seen.add(request_id)
        requests.append({'id': request_id, 'stream': data.get('stream'), 'seq': seq})
    if not events or len(seqs) != len(set(seqs)):
        problems.append('capture event set empty or sequence duplicated')
    if seqs and set(seqs) != set(range(1, len(events) + 1)):
        problems.append('capture event sequence incomplete')
    if unrelated:
        problems.append('capture saw an inference without this case marker')
    if not requests:
        problems.append('no marked client inference captured')
    counts = {}
    for event in events:
        kind = event.get('type')
        if isinstance(kind, str):
            counts[kind] = counts.get(kind, 0) + 1
    return requests, {'event_count': len(events), 'event_types': counts,
                      'request_count': len(requests), 'unrelated_inference_count': unrelated,
                      'events_sha256': digest(raw), 'events_bytes': len(raw)}, problems


def exact_usage_snapshot(requests, response_by_id):
    records, missing, problems = [], [], []
    for request in requests:
        request_id = request['id']
        response = response_by_id.get(request_id) or {}
        rows = response.get('records')
        if not isinstance(rows, list):
            problems.append('exact usage response missing records array')
            continue
        if any(not isinstance(row, dict) or row.get('id') != request_id for row in rows):
            problems.append('exact usage query returned a foreign record')
            continue
        if len(rows) > 1 or response.get('total', len(rows)) > 1:
            problems.append('exact usage query returned duplicate request records')
            continue
        if not rows:
            missing.append(request_id)
            continue
        row = rows[0]
        if row.get('endpoint') != ENDPOINT or row.get('stream') != request['stream']:
            problems.append('matched usage endpoint or stream differs from captured request')
            continue
        records.append(row)
    return records, missing, problems


def association_evidence(requests, records, cli_ids, trace):
    expected = {item['id'] for item in requests}
    actual = {item['id'] for item in records}
    expected_hashes = {digest(value) for value in expected}
    problems = []
    if actual != expected or len(records) != len(expected):
        problems.append('usage records do not exactly cover captured case requests')
    if not set(cli_ids) <= expected_hashes:
        problems.append('CLI assistant request ID is absent from captured case requests')
    attempts = [attempt for row in records for attempt in row.get('externalAttempts', [])]
    upstream = trace.get('events', [])
    if len(attempts) != len(upstream):
        problems.append('matched usage attempts do not cover all controlled upstream calls')
    statuses = sorted(str(item.get('status')) for item in attempts)
    observed = sorted(str(item.get('status')) for item in upstream)
    if statuses != observed:
        problems.append('matched usage attempt statuses differ from controlled upstream calls')
    if sorted(digest(item.get('poolName', '')) for item in attempts) != sorted(
            item.get('account_hash', '') for item in upstream):
        problems.append('matched usage attempts differ from controlled upstream account identities')
    return {'method': 'per_case_capture_marker_to_proxy_request_id_exact_admin_query',
            'complete': not problems, 'expected_request_count': len(expected),
            'matched_record_count': len(records), 'upstream_call_count': len(upstream),
            'matched_attempt_count': len(attempts),
            'request_id_sha256': [digest(item['id']) for item in requests],
            'cli_assistant_request_id_sha256': sorted(set(cli_ids)),
            'cli_ids_are_capture_subset': set(cli_ids) <= expected_hashes,
            'attempt_status_multiset': statuses}, problems


def capture_file(root, session_id):
    if not isinstance(session_id, str) or not re.fullmatch(r'capture-[A-Za-z0-9-]{1,100}', session_id):
        raise ValueError('invalid owned capture session ID')
    path = Path(root) / session_id / 'events.jsonl'
    if path.resolve().parent.parent != Path(root).resolve():
        raise ValueError('capture file escapes owned root')
    if path.stat().st_size > 16 * 1024 * 1024:
        raise ValueError('capture exceeds bounded evidence read')
    return path
