#!/usr/bin/env python3
"""Validate R6 configuration round trips through a running isolated local API."""
import argparse
import copy
import hashlib
import json
import os
from pathlib import Path
import sys
import urllib.error
import urllib.parse
import urllib.request


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-url", required=True, help="Example: http://127.0.0.1:39186")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    url = urllib.parse.urlparse(args.base_url)
    if url.scheme != "http" or url.hostname not in {"127.0.0.1", "localhost", "::1"} or url.path not in {"", "/"}:
        raise SystemExit("base-url must name the isolated loopback test service")
    key = os.environ.get("R6_ADMIN_KEY", "")
    if not key:
        raise SystemExit("R6_ADMIN_KEY is required")
    os.umask(0o077)
    args.output.mkdir(parents=True, exist_ok=True)
    os.chmod(args.output, 0o700)
    api = args.base_url.rstrip("/") + "/api/admin"
    summary = {"base_url": args.base_url, "checks": [], "status": "running"}
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def save(name, value):
        target = args.output / name
        target.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
        os.chmod(target, 0o600)

    def call(method, route, payload=None, expected=200, name=None):
        data = None if payload is None else json.dumps(payload).encode()
        req = urllib.request.Request(api + route, data=data, method=method,
            headers={"x-api-key": key, "Content-Type": "application/json"})
        try:
            with opener.open(req, timeout=120) as response:
                code, raw = response.status, response.read()
        except urllib.error.HTTPError as error:
            code, raw = error.code, error.read()
        try:
            result = json.loads(raw)
        except ValueError:
            raise AssertionError(f"{method} {route}: non-JSON response, HTTP {code}")
        if name:
            save(name, result)
        if code != expected:
            # Keep full evidence on disk; do not print secret-containing package/response.
            raise AssertionError(f"{method} {route}: expected HTTP {expected}, got {code}")
        return result

    def expect_unchanged(report, label, dry_run):
        assert report.get("dryRun") is dry_run, label + ": dryRun mismatch"
        assert report.get("changes") == [], label + ": differences present"
        summary["checks"].append({"check": label, "passed": True, "unchanged": report.get("unchanged")})

    def package_valid(package):
        assert package.get("formatVersion") == 1, "formatVersion must remain 1"
        assert package.get("requestApiKeys"), "request key fixture missing"
        for account in package.get("accounts", []):
            assert account.get("platform") == "claude", "account platform missing or incorrect"
        for field in ["postgres", "redis", "observabilityRedis", "host", "port"]:
            assert field not in package["runtimeConfig"], "machine config leaked: " + field

    def canonical(package):
        package = copy.deepcopy(package)
        package.pop("exportedAt", None)
        # Same-database reimport preserves account IDs. Only collection ordering is nonsemantic.
        for name, natural in [("accounts", "name"), ("routeScenarios", "name"),
                              ("modelPricing", "model"), ("manualModels", "model"),
                              ("requestApiKeys", "name")]:
            package[name].sort(key=lambda row: row[natural])
        return package

    def same_package(before, after, label):
        package_valid(after)
        assert canonical(before) == canonical(after), label + ": export data changed"
        # The API's own natural-key comparison is also required, independent of Python comparison.
        report = call("POST", "/config/import?dry_run=true", before, name=label + "-compare.json")
        expect_unchanged(report, label, True)

    original = None
    fixture = None
    try:
        original = call("GET", "/config/export?include_secrets=true", name="00-original.json")
        package_valid(original)
        for collection in ["accounts", "routeScenarios", "manualModels", "modelPricing", "requestApiKeys"]:
            assert original.get(collection), "seeded collection missing: " + collection
        fixture_name = "r6-config-roundtrip-" + str(os.getpid())
        fixture = call("POST", "/accounts", {
            "name": fixture_name, "baseUrl": "http://127.0.0.1:9", "apiKey": "synthetic-r6-upstream-only",
            "enabled": False, "platform": "gemini", "notes": "R6 isolated roundtrip fixture"
        }, name="01-created-account.json")
        assert fixture["platform"] == "claude", "Create accepted a platform override"
        fixture = call("PUT", "/accounts/" + str(fixture["id"]), {
            "platform": {"unexpected": "ignored"}, "notes": "R6 isolated roundtrip updated fixture"
        }, name="02-updated-account.json")
        assert fixture["platform"] == "claude", "Update mutated platform"
        summary["checks"].append({"check": "management Create/Update ignore platform", "passed": True})

        before = call("GET", "/config/export?include_secrets=true", name="03-before.json")
        package_valid(before)
        report = call("POST", "/config/import?dry_run=true", before, name="04-dry-run.json")
        expect_unchanged(report, "full package dry run", True)
        report = call("POST", "/config/import?dry_run=false", before, name="05-applied.json")
        expect_unchanged(report, "full package apply", False)
        after = call("GET", "/config/export?include_secrets=true", name="06-after.json")
        same_package(before, after, "full-package-roundtrip")

        legacy = copy.deepcopy(before)
        for account in legacy["accounts"]:
            account.pop("platform", None)
        save("07-legacy-no-platform.json", legacy)
        report = call("POST", "/config/import?dry_run=true", legacy, name="08-legacy-dry-run.json")
        expect_unchanged(report, "legacy missing platform dry run", True)
        report = call("POST", "/config/import?dry_run=false", legacy, name="09-legacy-applied.json")
        expect_unchanged(report, "legacy missing platform apply", False)
        after_legacy = call("GET", "/config/export?include_secrets=true", name="10-after-legacy.json")
        same_package(before, after_legacy, "legacy-package-roundtrip")

        for index, value in enumerate(["gemini", None, {"unexpected": "platform"}]):
            invalid = copy.deepcopy(before)
            invalid["accounts"][0]["platform"] = value
            call("POST", "/config/import?dry_run=false", invalid, expected=400,
                 name=f"11-invalid-platform-{index}.json")
        rejected_after = call("GET", "/config/export?include_secrets=true", name="12-after-rejections.json")
        same_package(before, rejected_after, "unknown-package-rejection-is-atomic")

        redacted = call("GET", "/config/export?include_secrets=false", name="13-redacted.json")
        package_valid(redacted)
        assert all(x["apiKey"] == "<redacted>" for x in redacted["accounts"])
        redacted_report = call("POST", "/config/import?dry_run=true", redacted, name="14-redacted-dry-run.json")
        assert redacted_report.get("dryRun") is True
        call("POST", "/config/import?dry_run=false", redacted, expected=400, name="14-redacted-rejected.json")
        summary["checks"].append({"check": "redacted package previews but cannot apply", "passed": True})
        # Do not require redacted dry-run to be unchanged: existing validator keeps the redacted
        # runtime admin key in its comparison value; this is pre-R6 behavior, not a platform assertion.
        call("DELETE", "/accounts/" + str(fixture["id"]), name="15-fixture-deleted.json")
        fixture = None
        restored = call("GET", "/config/export?include_secrets=true", name="16-original-restored.json")
        same_package(original, restored, "original-restored")
        summary["status"] = "passed"
    except Exception as error:
        summary["status"] = "failed"
        summary["error"] = str(error)
        if fixture is not None:
            summary["retained_fixture_id"] = fixture.get("id")
        raise
    finally:
        summary["artifact_hashes"] = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
            for p in args.output.glob("*.json") if p.name != "summary.json"}
        save("summary.json", summary)
        print(json.dumps({"status": summary["status"], "evidence": str(args.output),
                          "checks": len(summary["checks"])}, ensure_ascii=False))


if __name__ == "__main__":
    main()
