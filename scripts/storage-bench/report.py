"""核对样本和结果，按阶段导出跨轮次中位数。原始日志接受 .log 或归档的 .txt。"""
import argparse
import json
from pathlib import Path
from statistics import median

CASES = ("before", "after")
QUERIES = {"latency", "billing", "audit", "page", "exact", "fuzzy"}
BATCH = 32
REQUESTS = 256


def require(value, message):
    if not value:
        raise ValueError(message)


def numbers(items):
    return {k: float(v) for k, v in (item.split("=", 1) for item in items)}


def read_run(directory, case, index):
    path = directory / f"{case}-{index}.txt"
    if not path.exists():
        path = path.with_suffix(".log")
    data = path.read_text(encoding="utf8")
    require("test result: ok. 1 passed;" in data, f"探针未通过 {path}")
    legacy = str(case == "before").lower()
    require(f"INPUT legacy={legacy} " in data, f"错误的基准版本 {path}")
    metrics, results, aux = {}, {}, {}
    for line in data.splitlines():
        items = line.split()
        if not items:
            continue
        tag = items[0]
        if tag == "RESULT":
            results[items[1]] = json.loads(line.split(" ", 2)[2])
        elif tag == "METRIC":
            stats = numbers(items[2:])
            require(stats["errors"] == 0, f"阶段失败 {line}")
            metrics[items[1]] = stats
        elif tag in ("QUEUE", "CLEAN", "MEMORY", "CONCURRENT_DISPATCH"):
            metrics.setdefault(tag.lower(), {}).update(numbers(items[1:]))
        elif tag in ("WIRE", "TCP", "LOCK", "COMPILES", "CYCLES"):
            names = {
                "WIRE": ["rx", "tx", "calls", "statement_wal", "reads", "temp_writes", "cpu_us"],
                "TCP": ["in_segs", "out_segs"], "LOCK": ["waits"], "COMPILES": ["compiles"],
            }
            extra = numbers(items[2:]) if tag == "CYCLES" else dict(
                zip(names[tag], map(int, items[2:]), strict=True))
            aux.setdefault(items[1], {}).update(extra)
    for name, values in aux.items():
        metrics[name].update(values)
    if results:
        require(set(results) == QUERIES and "RETAINED 256 late_rejected=32" in data, str(path))
        require("rows=256 batch=32 attempts=3 diagnostic_bytes=16384 concurrency=1" in data, str(path))
        for name in ("write", "replay", "correct"):
            stage = metrics[name]
            require(stage["n"] * BATCH == REQUESTS, str(path))
            stage["records_per_second"] = round(stage["ops"] * BATCH, 3)
            for key in ("wal", "statement_wal", "rx", "tx", "bytes_delta"):
                stage[key + "_per_request"] = stage[key] / REQUESTS
        if directory.name == "cycles" or "CYCLES " in data:
            for name, stage in metrics.items():
                if "ops" not in stage:
                    continue
                failures = stage["failed"]
                retries = metrics["clean"]["retries"] if name == "queue_with_cleanup" else 0
                require(failures <= retries, f"异常事务状态超出重试次数 {name} {path}")
                ready = stage["idle"] + stage["transaction"] + failures
                stage["ready"] = ready
                stage["ready_per_operation"] = ready / stage["n"]
        queue = metrics["queue"]
        require(queue["accepted"] == queue["finished"] == metrics["clean"]["removed"] == 256
                and queue["dropped"] == 0, f"并发清理未通过 {path}")
        if case == "after":
            require(metrics["replay"]["rows"] == 0, f"重放改写了业务行 {path}")
            for size in (8, 64, 512):
                rename = metrics[f"route_name_{size}"]
                require(rename["compiles"] == rename["n"] == 12 and rename["rows"] == 72, str(path))
                retry = metrics[f"route_retry_{size}"]
                require(retry["compiles"] == retry["n"] == 12 and retry["rows"] == 84, str(path))
    else:
        require("records=256 attempts=3 diag_bytes=16384 page=5 reads=100" in data, str(path))
        require(metrics["concurrent_dispatch"]["deleted"] == REQUESTS, str(path))
        for query in ("sparse", "text"):
            require(metrics[query]["page_decodes"] == (251 if case == "before" else 5), str(path))
    return metrics, results


def summarize(directory):
    meta = json.loads((directory / "metadata.json").read_text(encoding="utf8"))
    require(meta["rounds"] > 0, f"没有采样轮次 {directory}")
    runs = {case: [] for case in CASES}
    for i in range(1, meta["rounds"] + 1):
        queries = []
        for case in CASES:
            stats, results = read_run(directory, case, i)
            runs[case].append(stats)
            queries.append(results)
        require(queries[0] == queries[1], f"第 {i} 轮结果不一致")
    summary = {}
    for case, rows in runs.items():
        summary[case] = {}
        for name, record in rows[0].items():
            summary[case][name] = {key: median(row[name][key] for row in rows) for key in record}
    return summary


def cache_plans(root):
    _, reference = read_run(root / "postgres", "before", 1)
    summary = {}
    for case in CASES:
        plans = json.loads((root / "cache" / f"{case}.json").read_text(encoding="utf8"))
        require(set(plans) == QUERIES, f"查询计划缺失 {case}")
        summary[case] = {}
        for name, sample in plans.items():
            require(sample["cached_test_blocks_before"] == 0, f"冷态无效 {case} {name}")
            require(sample["result"] == reference[name], f"查询结果不一致 {case} {name}")
            summary[case][name] = {
                state: {
                    "execution_ms": sample[state]["Execution Time"],
                    "reads": sample[state]["Plan"]["Shared Read Blocks"],
                    "hits": sample[state]["Plan"]["Shared Hit Blocks"],
                    "temp_writes": sample[state]["Plan"]["Temp Written Blocks"],
                }
                for state in ("cold", "warm")
            }
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    args = parser.parse_args()
    summary = {name: summarize(args.root / name) for name in ("postgres", "redis", "cycles")}
    summary["cache"] = cache_plans(args.root)
    print(json.dumps(summary, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
