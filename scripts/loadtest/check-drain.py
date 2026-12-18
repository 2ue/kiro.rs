"""Verify durable PostgreSQL persistence and queue drain between load cases.

Observability Redis holds rebuildable summaries and snapshots. Saturation may drop those
materializations while PostgreSQL remains authoritative, so record the degradation without
classifying it as durable Usage loss.
"""
import json
import os
import sys
import time
import urllib.request
from pathlib import Path

def evaluate_drain(pending, dispatch, stats, elapsed):
    failed = any(pending.values()) or not dispatch["progressing"] or any(
        stats[field]
        for field in (
            "abandonedPersistRecords",
            "droppedPersistRecords",
            "rejectedAfterShutdown",
            "rejectedByCleanupWatermark",
        )
    )
    redis_dropped = stats.get("droppedRedisRecords", 0)
    report = dict(
        pending=pending,
        writer={k: v for k, v in stats.items() if isinstance(v, (bool, int))},
        redisMaterialization={
            "status": "degraded" if redis_dropped else "complete",
            "droppedRecords": redis_dropped,
            "backpressuredRecords": stats.get("backpressuredRedisRecords", 0),
            "durableAuthority": "PostgreSQL",
        },
        waitMs=round(elapsed * 1000),
        verdict="FAIL" if failed else "PASS",
    )
    return report, failed


def main():
    port, mock, output = sys.argv[1:]
    with os.fdopen(3) as secret:
        key = secret.read().strip()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def get(target, path, admin=False):
        request = urllib.request.Request(
            f"http://127.0.0.1:{int(target)}/{path}",
            headers={"x-api-key": key} if admin else {},
        )
        with opener.open(request, timeout=3) as response:
            return json.load(response)

    started = time.monotonic()
    while True:
        dispatch = get(port, "readyz")["dispatch"]
        counters = get(mock, "__control")["counters"]
        stats = get(port, "api/admin/usage-writer-stats", True)
        pending = dict(
            queued=dispatch["queuedRequests"],
            active=dispatch["globalInFlight"],
            releases=dispatch["pendingRedisReleases"],
            upstream=counters["inFlight"],
            persist=stats["pendingPersistRecords"],
            postgres=stats["writerAccepted"] - stats["writerFinished"],
            redis=stats["redisWriterAccepted"] - stats["redisWriterFinished"],
        )
        elapsed = time.monotonic() - started
        if not any(pending.values()) or elapsed >= 30:
            break
        time.sleep(0.5)

    report, failed = evaluate_drain(pending, dispatch, stats, elapsed)
    Path(output).write_text(json.dumps(report, indent=2) + "\n")
    if failed:
        sys.exit(f"{Path(output).name} failed drain or lost usage records")


if __name__ == "__main__":
    main()
