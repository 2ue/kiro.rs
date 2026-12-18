"""Exercise persistence and graceful restart on the designated project instance."""
import concurrent.futures
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def shutdown_report(text):
    text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    expected = {
        "Usage writer 已停止": {
            "drained": "true", "timed_out": "false", "postgres_abandoned": "0",
            "redis_abandoned": "0", "pending_persist_records": "0", "abandoned_persist_records": "0",
        },
        "后台存储任务执行器已停止": {
            "drained": "true", "timed_out": "false", "abandoned": "0", "failed": "0",
            "task_timed_out": "0", "rejected_full": "0", "rejected_closed": "0",
            "critical_failed": "0", "critical_timed_out": "0",
        },
        "账号 Redis release intent 排空阶段已结束": {
            "drained": "true", "pending": "0", "spawn_failures": "0",
        },
        "后台生命周期关闭完成": {"deadline_exhausted": "false"},
    }
    result = {}
    for message, required in expected.items():
        lines = [line for line in text.splitlines() if message in line]
        assert lines, f"missing shutdown event {message}"
        fields = dict(re.findall(r"\b([a-z_]+)=([^\s]+)", lines[-1]))
        for name, value in required.items():
            assert fields.get(name) == value, f"{message} {name}={fields.get(name)}"
        result[message] = {k: fields[k] for k in fields if k in required or k.endswith(("accepted", "finished"))}
    usage = result["Usage writer 已停止"]
    for prefix in ("postgres", "redis"):
        assert usage[f"{prefix}_accepted"] == usage[f"{prefix}_finished"], f"{prefix} did not drain"
    storage = result["后台存储任务执行器已停止"]
    for prefix in ("", "critical_"):
        assert storage[f"{prefix}accepted"] == storage[f"{prefix}finished"], "storage did not drain"
    return result


class RestartValidation:
    def __init__(self, directory, root, binary):
        self.directory, self.root, self.binary = Path(directory), Path(root).resolve(), Path(binary).resolve()
        self.config = json.loads((self.root / "config.json").read_text())
        self.port = self.config["port"]
        assert self.port == 19023 and self.root.name == "thinking-budget-local"
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.pid = int((self.root / "server.pid").read_text())
        self.scenario_id = None
        self.shutdown_requested = False
        self.transient_failures = []
        self.report = {"verdict": "FAIL", "checks": {}}

    def api(self, path, body=None, admin=True, method=None, port=None):
        headers = {"content-type": "application/json", "x-api-key": self.config["adminApiKey" if admin else "apiKey"]}
        req = urllib.request.Request(f"http://127.0.0.1:{port or self.port}/{path}",
                                     data=None if body is None else json.dumps(body).encode(), headers=headers, method=method)
        with self.opener.open(req, timeout=30) as response:
            return json.load(response), response.headers

    def admin(self, path, body=None, method=None):
        return self.api("api/admin/" + path, body, method=method)[0]

    def ownership(self):
        proc = Path(f"/proc/{self.pid}")
        assert (proc / "cwd").resolve() == self.root, "service cwd differs"
        assert (proc / "exe").resolve() == self.root / "claude-pool", "service executable differs"
        assert hashlib.sha256((proc / "exe").read_bytes()).digest() == hashlib.sha256(self.binary.read_bytes()).digest()
        args = (proc / "cmdline").read_bytes().split(b"\0")
        assert b"-c" in args and b"config.json" in args, "service config differs"

    def alive(self):
        try:
            status = Path(f"/proc/{self.pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
            return status != "Z"
        except FileNotFoundError:
            return False

    def restart(self):
        assert not self.alive(), "old service still running"
        log = self.root / f"server-storage-restart-{time.time_ns()}.log"
        with log.open("wb") as output:
            process = subprocess.Popen([str(self.root / "claude-pool"), "-c", "config.json"],
                                       cwd=self.root, stdout=output, stderr=subprocess.STDOUT,
                                       env={**os.environ, "RUST_LOG": "info"}, start_new_session=True)
        self.pid = process.pid
        (self.root / "server.pid").write_text(f"{self.pid}\n")
        (self.root / "server-log.path").write_text(str(log) + "\n")
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline and self.alive():
            try:
                self.api("readyz")
                self.ownership()
                return
            except (OSError, ValueError):
                time.sleep(0.5)
        raise AssertionError("restarted service failed readiness")

    def restore_service(self):
        if self.shutdown_requested and self.alive():
            self.ownership()
            deadline = time.monotonic() + 10
            while self.alive() and time.monotonic() < deadline:
                time.sleep(0.05)
            if self.alive():
                self.ownership()
                os.kill(self.pid, signal.SIGKILL)
                deadline = time.monotonic() + 5
                while self.alive() and time.monotonic() < deadline:
                    time.sleep(0.05)
                assert not self.alive(), "timed-out service could not be stopped"
        if not self.alive():
            self.restart()

    def finish(self):
        errors = []
        try:
            self.restore_service()
        except Exception as error:
            errors.append(f"service recovery failed ({type(error).__name__})")
        if self.scenario_id is not None:
            try:
                self.admin(f"route-scenarios/{self.scenario_id}", method="DELETE")
                (self.directory / "restart-scenario-id").unlink(missing_ok=True)
            except Exception as error:
                errors.append(f"scenario cleanup failed ({type(error).__name__})")
        if errors:
            self.report.update(verdict="FAIL", cleanupErrors=errors)
        (self.directory / "restart-report.json").write_text(json.dumps(self.report, indent=2) + "\n")
        assert not errors, ", ".join(errors)

    def drain(self, name):
        path = self.directory / "admin-input"
        try:
            with open(path, "w+", opener=lambda name, flags: os.open(name, flags, 0o600)) as secret:
                os.chmod(secret.name, 0o600)
                secret.write(self.config["adminApiKey"])
                secret.flush()
                # A shell establishes fd 3 without passing the key in argv or environment.
                subprocess.run(["bash", "-c", 'python3 "$1" 19023 39181 "$2" 3<"$3"', "drain",
                                str(Path(__file__).with_name("check-drain.py")),
                                str(self.directory / f"{name}.drain"), secret.name], check=True)
        finally:
            path.unlink(missing_ok=True)

    def message(self):
        path = os.environ["REQUEST_PATH"].lstrip("/")
        body = {"model": "sonnet", "max_tokens": 64, "stream": False,
                "messages": [{"role": "user", "content": "storage restart validation"}]}
        for attempt in range(5):
            try:
                result, headers = self.api(path, body, admin=False)
            except urllib.error.HTTPError as error:
                request_id = error.headers.get("request-id")
                if error.code not in (429, 500, 502, 503, 529) or not request_id or attempt == 4:
                    raise
                self.transient_failures.append(request_id)
                time.sleep(0.5)
                continue
            assert result.get("type") == "message", "message response is invalid"
            request_id = headers.get("request-id")
            assert request_id, "missing request id"
            return request_id
        raise AssertionError("request did not recover after transient startup errors")

    def records(self, request_ids):
        result = {}
        for request_id in request_ids:
            records = self.admin("usage-records?" + urllib.parse.urlencode({"requestId": request_id}))["records"]
            assert len(records) == 1 and records[0]["id"] == request_id, "usage record missing or duplicated"
            result[request_id] = digest(records[0])
        return result

    def storage_check(self, request_ids):
        for request_id in request_ids:
            assert re.fullmatch(r"[a-zA-Z0-9_-]+", request_id), "unexpected request id format"
        ids = ",".join("'" + value + "'" for value in request_ids)
        query = f"SELECT count(*) FROM usage_records WHERE id IN ({ids}) AND deleted_at IS NULL"
        count = subprocess.check_output(["docker", "exec", os.environ["PG_CONTAINER"], "psql", "-U",
                                         os.environ["PG_USER"], "-d", "kiro_thinking_budget_20260901", "-Atqc", query], text=True).strip()
        assert int(count) == len(request_ids), "PostgreSQL usage rows missing"
        redis_url = os.getenv("CLAUDE_POOL_OBSERVABILITY_REDIS_URL", "")
        if not redis_url:
            assert os.getenv("STORAGE_REQUIRE_OBSERVABILITY_REDIS") != "1", "observability Redis is required for this validation"
            return {"postgresRows": len(request_ids), "redisSnapshots": "disabled"}
        parsed = urllib.parse.urlsplit(redis_url)
        assert parsed.scheme in ("redis", "rediss") and parsed.hostname and parsed.port
        database = int(parsed.path.strip("/") or "0")
        container = os.environ["OBS_REDIS_CONTAINER"]
        prefix = os.environ["CLAUDE_POOL_OBSERVABILITY_REDIS_KEY_PREFIX"]
        keys = [prefix + ":usage:records:item:" + hashlib.sha256(value.encode()).hexdigest()
                for value in request_ids]
        count = subprocess.check_output(["docker", "exec", container, "redis-cli", "-n", str(database), "EXISTS", *keys], text=True).strip()
        assert int(count) == len(keys), "Redis usage snapshots missing"
        return {"postgresRows": len(request_ids), "redisSnapshots": len(keys)}

    def assert_observability_redis_enabled(self):
        if os.getenv("STORAGE_REQUIRE_OBSERVABILITY_REDIS") != "1":
            return
        log = Path((self.root / "server-log.path").read_text().strip())
        text = re.sub(r"\x1b\[[0-9;]*m", "", log.read_text(errors="replace"))
        enabled = re.findall(r"\bobservability_redis_enabled\s*=\s*(true|false)\b", text)
        assert enabled and enabled[-1] == "true", "independent observability Redis did not start"

    def run(self):
        self.ownership()
        self.assert_observability_redis_enabled()
        runtime = self.admin("config/runtime")
        original_idle = runtime["accounts"]["streamIdleTimeoutSecs"]
        self.admin("config/runtime", {"accounts": {**runtime["accounts"], "streamIdleTimeoutSecs": original_idle + 1}}, "PUT")
        account_id = json.loads((self.directory / "account-response-1.json").read_text())["id"]
        marker = os.environ["RUN_ID"] + "-persisted"
        self.admin(f"accounts/{account_id}", {"name": marker, "priority": 7}, "PUT")
        scenario = self.admin("route-scenarios", {"name": marker, "content": self.admin("route-scenarios/current")}, "POST")
        self.scenario_id = scenario["id"]
        (self.directory / "restart-scenario-id").write_text(str(self.scenario_id))
        expected = {"runtime": digest(self.admin("config/runtime")), "routes": digest(self.admin("routes")), "scenario": digest(scenario)}
        audit_query = "audit-logs?" + urllib.parse.urlencode({"objectType": "account", "objectId": account_id, "success": "true", "limit": 100})
        audits = self.admin(audit_query)["records"]
        assert audits, "account audit missing"
        audit_hashes = {str(row["id"]): digest(row) for row in audits}
        first = self.message()
        self.drain("before-restart")
        initial_request_ids = list(dict.fromkeys([*self.transient_failures, first]))
        before_records = self.records(initial_request_ids)
        self.storage_check(initial_request_ids)
        self.api("__control", {"errorRate": 0, "failTokens": [], "headerDelayMs": 1000,
                               "streamChunks": 0, "hangRate": 0, "midStreamResetRate": 0, "resetCounters": True}, port=39181)
        log = Path((self.root / "server-log.path").read_text().strip())
        log_offset = log.stat().st_size
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            futures = [pool.submit(self.message) for _ in range(8)]
            deadline = time.monotonic() + 10
            while self.api("__control", port=39181)[0]["counters"]["inFlight"] < 8:
                assert time.monotonic() < deadline, "requests did not enter upstream"
                time.sleep(0.02)
            self.ownership()
            started = time.monotonic()
            self.shutdown_requested = True
            os.kill(self.pid, signal.SIGTERM)
            while self.alive() and time.monotonic() - started < 10:
                time.sleep(0.05)
            assert not self.alive(), "service exceeded 10 second shutdown budget"
            elapsed = time.monotonic() - started
            requests = [future.result() for future in futures]
        shutdown = shutdown_report(log.read_bytes()[log_offset:].decode(errors="replace"))
        self.restart()
        self.shutdown_requested = False
        assert digest(self.admin("config/runtime")) == expected["runtime"], "runtime changed after restart"
        assert digest(self.admin("routes")) == expected["routes"], "routes changed after restart"
        scenarios = self.admin("route-scenarios")["scenarios"]
        assert digest(next(item for item in scenarios if item["id"] == self.scenario_id)) == expected["scenario"]
        accounts = self.admin("accounts/status")["accounts"]
        account = next(row["account"] for row in accounts if row["account"]["id"] == account_id)
        assert account["name"] == marker and account["priority"] == 7, "account changed after restart"
        after_audits = {str(row["id"]): digest(row) for row in self.admin(audit_query)["records"]}
        assert all(after_audits.get(key) == value for key, value in audit_hashes.items()), "audit changed after restart"
        assert self.records(initial_request_ids) == before_records, "usage changed after restart"
        self.api("__control", {"headerDelayMs": 0}, port=39181)
        requests = [*initial_request_ids, *requests, self.message()]
        requests = list(dict.fromkeys(requests))
        self.drain("after-restart")
        records = self.records(requests)
        storage = self.storage_check(requests)
        self.report.update(verdict="PASS", shutdownMs=round(elapsed * 1000), shutdown=shutdown,
                           startupTransientErrors=len(self.transient_failures),
                           checks={"runtime": expected["runtime"], "routes": expected["routes"], "scenario": expected["scenario"],
                                   "accountPersisted": True, "auditRows": len(audit_hashes), "usageHashes": records, **storage})


def main():
    validation = RestartValidation(*sys.argv[1:])
    try:
        validation.run()
    except BaseException as error:
        validation.report["failureType"] = type(error).__name__
        if isinstance(error, AssertionError):
            validation.report["failure"] = str(error)
        raise
    finally:
        validation.finish()


if __name__ == "__main__":
    main()
