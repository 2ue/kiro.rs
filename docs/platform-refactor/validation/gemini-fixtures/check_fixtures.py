#!/usr/bin/env python3
"""Check synthetic files and mathematical expectations, not production Rust."""
from __future__ import annotations

import hashlib
import json
import math
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent
CHECKS = []


def load(path):
    return json.loads(path.read_text())


def check(name, condition):
    CHECKS.append({"name": name, "pass": bool(condition)})
    if not condition:
        raise AssertionError(name)


def read(value):
    p, c, t, o, h = [max(0, value.get(k, 0)) for k in ("promptTokenCount", "cachedContentTokenCount", "toolUsePromptTokenCount", "candidatesTokenCount", "thoughtsTokenCount")]
    return max(p - c, 0) + t, c, o + h


def write(original, target):
    value = json.loads(json.dumps(original))
    inp = max(0, target["input_tokens"]) + max(0, target.get("cache_creation_input_tokens", 0))
    rd, out = max(0, target["cache_read_input_tokens"]), max(0, target["output_tokens"])
    old_t, old_o, old_h = [max(0, original.get(k, 0)) for k in ("toolUsePromptTokenCount", "candidatesTokenCount", "thoughtsTokenCount")]
    tool = min(old_t, inp) if "toolUsePromptTokenCount" in original else 0
    ratio = old_h / (old_o + old_h) if old_o + old_h else 0
    thought = min(out, max(0, math.floor(out * ratio + 0.5))) if "thoughtsTokenCount" in original else 0
    value.update({"promptTokenCount": inp - tool + rd, "candidatesTokenCount": out - thought, "totalTokenCount": inp + rd + out})
    if rd or "cachedContentTokenCount" in original:
        value["cachedContentTokenCount"] = rd
    if "toolUsePromptTokenCount" in original:
        value["toolUsePromptTokenCount"] = tool
    if "thoughtsTokenCount" in original:
        value["thoughtsTokenCount"] = thought
    for detail, field in [("promptTokensDetails", "promptTokenCount"), ("cacheTokensDetails", "cachedContentTokenCount"), ("candidatesTokensDetails", "candidatesTokenCount"), ("toolUsePromptTokensDetails", "toolUsePromptTokenCount")]:
        entries = value.get(detail)
        old = original.get(field, 0)
        if not entries or not old:
            continue
        new = value.get(field, 0)
        scaled = [math.floor(max(0, x.get("tokenCount", 0)) * new / old + 0.5) for x in entries]
        scaled[-1] = new - sum(scaled[:-1])
        deficit = -min(0, scaled[-1])
        scaled[-1] = max(0, scaled[-1])
        for i in range(len(scaled) - 2, -1, -1):
            take = min(deficit, scaled[i])
            scaled[i] -= take
            deficit -= take
        for item, n in zip(entries, scaled):
            if n or "tokenCount" in item:
                item["tokenCount"] = n
    return value


def main():
    index = load(ROOT / "fixtures/gemini/index.json")
    check("index source explicitly synthetic", index["provenance"]["source"] == "synthetic" and not index["provenance"]["real_upstream_recording"])
    counts = Counter(c["kind"] for c in index["cases"])
    for case in index["cases"]:
        folder = ROOT / case["path"]
        expected = load(folder / "expectation.json")
        check(case["id"] + " source synthetic", expected["provenance"]["source"] == "synthetic")
        if case["kind"] == "stream":
            events = load(folder / "events.json")
            raw = (folder / "response.sse").read_bytes()
            schedule = load(folder / "chunk-schedule.json")
            offset = 0
            reconstructed = bytearray()
            for c in schedule["chunks"]:
                if c["offset"] != offset:
                    raise AssertionError(case["id"] + f" non-contiguous chunk at {offset}")
                reconstructed.extend(raw[offset:offset + c["length"]])
                offset += c["length"]
            check(case["id"] + " chunks exact", bytes(reconstructed) == raw and offset == len(raw) == schedule["total_bytes"])
            payloads = [frame[6:] for frame in raw.decode().split("\n\n") if frame.startswith("data: ")]
            parsed = ["[DONE]" if p == "[DONE]" else json.loads(p) for p in payloads]
            check(case["id"] + " SSE objects exact", parsed == [e for e in events if e != ":comment"])
            check(case["id"] + " commit at most once", expected["expected_commit_count"] <= 1)
            # Array mode carries response objects, suppressing comments and non-JSON sentinel.
            array = [e for e in events if isinstance(e, dict)]
            encoded = "[" + ",".join(json.dumps(e, ensure_ascii=False) for e in array) + "]"
            check(case["id"] + " object array equals SSE object sequence", json.loads(encoded) == [p for p in parsed if isinstance(p, dict)])
        else:
            body = load(folder / "body.json")
            load(folder / "headers.json")
            if case["kind"] == "error":
                check(case["id"] + " error envelope", isinstance(body.get("error"), dict))
    for kind in ("stream", "non_stream"):
        names = {c["id"] for c in index["cases"] if c["kind"] == kind}
        check(kind + " six required kinds", {"text", "function_call", "thinking", "multi_candidate", "safety_block", "max_tokens"} <= names)
    rows = {int(load(ROOT / c["path"] / "expectation.json")["coverage"][0].split()[-1]) for c in index["cases"] if c["kind"] == "error"}
    check("all error rows 1 through 12 covered", rows == set(range(1, 13)))
    for vector in load(ROOT / "fixtures/gemini/usage/roundtrip-vectors.json")["vectors"]:
        result = write(vector["original"], vector["reported"])
        for field, value in vector.get("expected", {}).items():
            check(vector["id"] + " " + field, result.get(field) == value)
        for field in vector.get("absent", []):
            check(vector["id"] + " absent " + field, field not in result)
        if "expected_prompt_details" in vector:
            check(vector["id"] + " detail expected", [x["tokenCount"] for x in result["promptTokensDetails"]] == vector["expected_prompt_details"])
        target = vector["reported"]
        check(vector["id"] + " read-write-read", read(result) == (target["input_tokens"] + target.get("cache_creation_input_tokens", 0), target["cache_read_input_tokens"], target["output_tokens"]))
        check(vector["id"] + " total exact", result["totalTokenCount"] == sum(result.get(k, 0) for k in ("promptTokenCount", "toolUsePromptTokenCount", "thoughtsTokenCount", "candidatesTokenCount")))
    for vector in load(ROOT / "fixtures/gemini/usage/read-vectors.json")["vectors"]:
        target = vector["expected"]
        check(vector["id"] + " independent read expectation", read(vector["value"]) == (target["input_tokens"], target["cache_read_input_tokens"], target["output_tokens"]))
    matrix = load(ROOT / "fixtures/gemini/usage/strategy-matrix.json")
    check("24 strategy cases explicitly not run", len(matrix["cases"]) == 24 and matrix["status"] == "planned_test_cases_not_executed")
    manifest = load(ROOT / "fixture-manifest.json")
    for name, digest in manifest["files"].items():
        check("hash " + name, hashlib.sha256((ROOT / name).read_bytes()).hexdigest() == digest)
    result = {"scope": "synthetic fixture structure, expected arithmetic and byte integrity only; no Rust implementation tested", "production_tests_run": False, "real_upstream_calls": 0, "counts": dict(counts), "checks": len(CHECKS), "failed": 0, "result": "PASS", "details": CHECKS}
    (ROOT / "static-selfcheck.json").write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps({k: v for k, v in result.items() if k != "details"}, ensure_ascii=False))


if __name__ == "__main__":
    main()
