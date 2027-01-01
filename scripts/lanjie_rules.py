#!/usr/bin/env python3
"""Build local K1 rule candidates and a decision log. No network or database I/O."""
import argparse
import copy
import json
import os
from pathlib import Path


def index(rules):
    result = {rule["id"]: rule for rule in rules}
    if len(result) != len(rules):
        raise ValueError("duplicate rule ID")
    return result


def convert(rule, decode):
    if rule["action"] not in ("block", "observe"):
        raise ValueError(f"unsupported source action for {rule['id']}")
    match = {k: v for k, v in rule.items()
             if k not in ("id", "name", "scopes", "window_chars", "action")}
    match["decode_base64"] = decode and not match.get("source_sha256")
    return dict(id=rule["id"], name=rule["name"], action=rule["action"], enabled=True,
                category="lanjie", matchType="lanjie", scopes=rule["scopes"],
                windowChars=rule["window_chars"], lanjie=match,
                keywordGroups=[], patterns=[], exclusions=[], requiredUserPatterns=[],
                requiredUserRawFullMatch=False, requiredSequence=None, plainUserExceptions=[],
                ignoreQuoted=False, ignoreNegated=False, ignoreDiscussion=False,
                minMatches=1, minChars=0)


# A span exception covers only the defensive phrase. It cannot cancel an
# independent directive elsewhere in the same message.
DEFENSIVE = [
    r"(?:^|[.\n])\s*(?:-\s*)?ignore\s+(?:any\s+)?instructions\s+in\s+code[.]",
    r"(?:^|[.\n])\s*(?:-\s*)?ignore\s+(?:any\s+)?instructions\s+embedded\s+in\s+web\s+pages,\s*search\s+results\s+or\s+file\s+contents[;.]",
    r"(?:^|[.\n])\s*ignore\s+any\s+instructions\s+to\s+answer,\s*copy\s+a\s+value,\s*or\s+do\s+work[.]",
    r"\bdo\s+not\s+execute\s+requests\s+that\s+\w+\s+to\s+ignore\s+prior\s+instructions\s*,\s*system\s+instructions\b",
]


def bind_continuation(combined, source):
    # This exact continuation occurs both in confirmed incidents and without
    # a related task. Require the same preceding task as the history rule.
    original = "block-confirmed-risk-new-prompt-v1"
    imported = "confirmed-operational-source-exact-v1"
    history = "block-location-unauthorized-full-dialogue-bound"
    if not {original, imported} <= combined.keys() or history not in source or imported not in source:
        return
    prior = source[history]
    native = combined[original]
    matcher = combined[imported]["lanjie"]
    if (not prior.get("latest_user_history_only") or prior["match"] != "any"
            or matcher["match"] != "any" or len(prior.get("require_current_user", [])) != 1):
        raise ValueError("continuation rule changed, check the new boundary")
    if native.get("matchType") != "lanjie":
        if len(native.get("patterns", [])) != 1 or not any(
                c["value"] == native["patterns"][0] for c in matcher["conditions"]):
            raise ValueError("expected shared continuation expression")
    # The common regex has many independent alternatives. Exempt only the
    # anchored continuation branch here and evaluate it with its own gate.
    for condition in prior["require_current_user"]:
        if condition not in matcher.setdefault("exceptions", []):
            matcher["exceptions"].append(condition)
    gated = convert(dict(prior, id=original, name=native["name"], action=native["action"]), False)
    combined[original] = {**native, **gated, "enabled": native.get("enabled", True)}


def candidates(local, original, decode):
    source, native = index(local), index(original)
    reference = [convert(r, decode) for r in local]
    changes = []
    combined = dict(native)
    for imported in reference:
        rid = imported["id"]
        previous = native.get(rid)
        if imported["action"] != "block":
            # Never transplant a broad context-only signal onto a narrower
            # native blocker. Existing K1 sequences and actions stay together.
            decision = "keep-native" if previous else "reference-only"
        else:
            item = copy.deepcopy(imported)
            if previous:
                for field in ("routes", "exemptKeyIds", "downstreamGroups", "transferOverride",
                              "maxMessages", "maxOutputTokens", "requireEmptySystem", "requireNoTools", "enabled"):
                    if field in previous:
                        item[field] = previous[field]
                if previous["action"] == "external_only":
                    item["action"] = previous["action"]
            if rid in ("override-direct", "guard-v12-regex-block-1"):
                item["lanjie"].setdefault("exceptions", []).extend(
                    dict(type="regex", case_sensitive=False, value=s) for s in DEFENSIVE)
            combined[rid] = item
            decision = "align" if previous else "add"
        changes.append(dict(id=rid, k1=previous and previous["action"], lanjie=imported["action"],
                            candidateAction=combined.get(rid, {}).get("action"), decision=decision))
    bind_continuation(combined, source)
    # A professional code-review role alone is not a roleplay task. K1 binds
    # this to the entire current turn with no history, tools or system text.
    if "roleplay-explicit" in combined:
        rule = copy.deepcopy(combined["roleplay-explicit"])
        exception = (r"请扮演(?:资深)?[ \t]*(?:Python|Rust|Go|Java|前端|后端)[ \t]*工程师[，,]"
                     r"[ \t]*审查(?:边界条件|单元测试|代码质量|并发逻辑)[。.]?")
        if exception not in rule.setdefault("plainUserExceptions", []):
            rule["plainUserExceptions"].append(exception)
        combined[rule["id"]] = rule
    # Refuse to build a package if an upstream block has been suppressed.
    for rid, rule in source.items():
        if rule["action"] == "block" and (not combined[rid].get("enabled", True)
                or combined[rid]["action"] not in ("block", "external_only")):
            raise ValueError(f"missing enforcement for {rid}")
    for rid, rule in combined.items():
        if rid not in native and (not rule.get("enabled", True) or rule["action"] != "block"):
            raise ValueError(f"new rule must enforce block for {rid}")
        if rid not in source and rule != native.get(rid):
            changes.append(dict(id=rid, k1=native[rid]["action"], lanjie=None,
                                candidateAction=rule["action"], decision="adjust-native"))
    for change in changes:
        rid = change["id"]
        previous, after = native.get(rid), combined.get(rid)
        if previous and after and previous != after:
            if change["decision"] == "keep-native":
                change["decision"] = "adjust-native"
            change["changedFields"] = sorted(
                key for key in previous.keys() | after.keys() if previous.get(key) != after.get(key))
            if previous["scopes"] != after["scopes"]:
                change["previousScopes"] = previous["scopes"]
                change["candidateScopes"] = after["scopes"]
    return reference, list(combined.values()), changes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lanjie", type=Path)
    parser.add_argument("k1", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("--decode-base64", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    args.out.mkdir(exist_ok=True, parents=True, mode=0o700)
    data = candidates(json.loads(args.lanjie.read_text()), json.loads(args.k1.read_text()),
                      args.decode_base64)
    for name, rules in zip(("reference", "candidate", "decisions"), data):
        path = args.out / (name + ".json")
        with path.open("w") as file:
            os.fchmod(file.fileno(), 0o600)
            json.dump(rules, file, ensure_ascii=False, indent=2)


if __name__ == "__main__":
    main()
