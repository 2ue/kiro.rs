#!/usr/bin/env python3
"""Compare two offline matchers. Only aggregate counts are printed."""
import argparse
from collections import Counter, defaultdict
from itertools import zip_longest
import json
from pathlib import Path


def action(hits):
    for name in ("block", "external_only", "observe"):
        if name in hits.values():
            return name
    return "pass"


def check(folder):
    def read(name):
        return json.loads((folder / name).read_text())

    def rows(name):
        with (folder / name).open() as source:
            for line in source:
                yield json.loads(line)

    def rules(name):
        items = read(name)
        result = {r["id"]: r for r in items}
        if len(result) != len(items):
            raise ValueError(f"duplicate rule IDs in {name}")
        return result

    local = rules("l.json")
    policy = {rid: rule["action"] for rid, rule in local.items()}
    native = rules("k.json")
    candidate = rules("candidate.json")
    failures = Counter()
    stats = defaultdict(lambda: defaultdict(Counter))
    totals = Counter()
    added = Counter()
    for rid in candidate.keys() - native.keys():
        rule = candidate[rid]
        added[rule["action"]] += 1
        if not rule.get("enabled", True) or rule["action"] != "block":
            failures["new_rule_not_blocking"] += 1
    for rid, rule in native.items():
        after = candidate.get(rid, {})
        if not after or (rule["action"] in ("external_only", "block") and
                         (after["action"] != rule["action"] or
                          after.get("enabled", True) != rule.get("enabled", True))):
            failures["native_action_changed"] += 1
        if any(after.get(key) != rule.get(key) for key in (
                "transferOverride", "routes", "downstreamGroups", "exemptKeyIds",
                "requireEmptySystem", "requireNoTools", "maxMessages", "maxOutputTokens")):
            failures["native_routing_changed"] += 1
    for rid, expected in policy.items():
        if local[rid].get("source_sha256"):
            totals["fingerprint_rules"] += 1
            rule = candidate.get(rid, {})
            if rule.get("action") != "block" or any(
                    rule.get("lanjie", {}).get(key) != local[rid].get(key) for key in
                    ("source_sha256", "require_current_user_sha256", "fingerprint_protocol")):
                failures["fingerprint_rule_changed"] += 1
        if expected == "block":
            rule = candidate.get(rid, {})
            if not rule.get("enabled", True) or rule.get("action") not in ("block", "external_only"):
                failures["block_action_missing"] += 1
    sources = rows("cases.jsonl"), rows("oracle.jsonl"), rows("replay.jsonl")
    for i, (case, oracle, results) in enumerate(zip_longest(*sources)):
        if None in (case, oracle, results) or results["row"] != i:
            raise ValueError(f"unaligned replay at row {i}")
        totals["requests"] += 1
        if oracle["limited"] or oracle["error"] or any(results[k] is None for k in ("native", "reference", "candidate")):
            failures["inspection_error"] += 1
            continue
        expected = {rid: policy[rid] for rid in oracle["hits"]}
        if results["reference"] != expected or (action(expected) == "block") != oracle["blocked"]:
            failures["reference_difference"] += 1
        for mode in ("native", "reference", "candidate"):
            stats[case["kind"]][mode][action(results[mode])] += 1
        after = results["candidate"]
        if case.get("rid"):
            totals["positive_checks"] += 1
            # The corrected exact continuation lives under its K1 sibling.
            target = case["rid"]
            related = {target}
            if target == "block-location-unauthorized-full-dialogue-bound":
                related.add("block-confirmed-risk-new-prompt-v1")
            if target not in expected or not any(after.get(r) in ("block", "external_only") for r in related):
                failures["target_missed"] += 1
        else:
            totals["controls"] += 1
            if any(a in ("block", "external_only") and results["native"].get(rid) not in
                   ("block", "external_only") for rid, a in after.items()):
                failures["new_control_hit"] += 1
            if action(after) in ("block", "external_only"):
                totals["existing_control_hits"] += 1
    if not totals["positive_checks"] or not totals["controls"]:
        raise ValueError("both confirmed and negative controls required")
    return dict(totals=totals, addedActions=added, byKind=stats, failures=failures)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    report = check(parser.parse_args().folder)
    print(json.dumps(report, sort_keys=True, indent=2))
    raise SystemExit(bool(report["failures"]))
