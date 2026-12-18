import importlib.util
import json
import signal
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch


spec = importlib.util.spec_from_file_location("storage_restart", Path(__file__).with_name("storage-restart.py"))
restart = importlib.util.module_from_spec(spec)
spec.loader.exec_module(restart)


def shutdown_log():
    return "\n".join([
        "Usage writer 已停止 drained=true timed_out=false postgres_abandoned=0 redis_abandoned=0 "
        "pending_persist_records=0 abandoned_persist_records=0 postgres_accepted=8 postgres_finished=8 "
        "redis_accepted=8 redis_finished=8",
        "后台存储任务执行器已停止 drained=true timed_out=false abandoned=0 failed=0 task_timed_out=0 "
        "rejected_full=0 rejected_closed=0 critical_failed=0 critical_timed_out=0 "
        "accepted=10 finished=10 critical_accepted=2 critical_finished=2",
        "账号 Redis release intent 排空阶段已结束 drained=true pending=0 spawn_failures=0",
        "后台生命周期关闭完成 elapsed_ms=125 total_budget_ms=4000 deadline_exhausted=false",
    ])


class ShutdownReportTests(unittest.TestCase):
    def test_complete_shutdown_with_ansi(self):
        result = restart.shutdown_report("\x1b[32m" + shutdown_log() + "\x1b[0m")
        self.assertEqual(result["Usage writer 已停止"]["postgres_finished"], "8")

    def test_missing_event_is_failure(self):
        with self.assertRaisesRegex(AssertionError, "missing shutdown event"):
            restart.shutdown_report("\n".join(shutdown_log().splitlines()[:-1]))

    def test_each_failure_counter_and_deadline_is_rejected(self):
        fields = ["postgres_abandoned", "redis_abandoned", "pending_persist_records", "abandoned_persist_records",
                  "abandoned", "failed", "task_timed_out", "rejected_full", "rejected_closed", "critical_failed",
                  "critical_timed_out", "pending", "spawn_failures"]
        for field in fields:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                restart.shutdown_report(shutdown_log().replace(f" {field}=0", f" {field}=1"))
        for field, old, new in [("drained", "true", "false"), ("timed_out", "false", "true"),
                                ("deadline_exhausted", "false", "true")]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                restart.shutdown_report(shutdown_log().replace(f"{field}={old}", f"{field}={new}"))

    def test_every_writer_must_finish_all_accepted_work(self):
        for field, count in [("postgres_finished", 8), ("redis_finished", 8), ("finished", 10), ("critical_finished", 2)]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                restart.shutdown_report(shutdown_log().replace(f" {field}={count}", f" {field}=0"))

    def test_latest_shutdown_event_is_authoritative(self):
        with self.assertRaises(AssertionError):
            restart.shutdown_report(shutdown_log() + "\n后台生命周期关闭完成 deadline_exhausted=true")


class RecoveryTests(unittest.TestCase):
    def validation(self, directory):
        validation = restart.RestartValidation.__new__(restart.RestartValidation)
        validation.directory = Path(directory)
        validation.pid = 12345
        validation.shutdown_requested = True
        validation.scenario_id = 7
        validation.report = {"verdict": "PASS"}
        validation.config = {"adminApiKey": "test-secret"}
        return validation

    def test_finish_records_recovery_and_cleanup_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            validation = self.validation(directory)
            validation.restore_service = Mock(side_effect=RuntimeError("private detail"))
            validation.admin = Mock(side_effect=RuntimeError("private detail"))
            with self.assertRaises(AssertionError):
                validation.finish()
            report = json.loads((Path(directory) / "restart-report.json").read_text())
            self.assertEqual(report["verdict"], "FAIL")
            self.assertEqual(len(report["cleanupErrors"]), 2)
            self.assertNotIn("private detail", json.dumps(report))

    def test_finish_removes_cleanup_marker(self):
        with tempfile.TemporaryDirectory() as directory:
            validation = self.validation(directory)
            validation.restore_service = Mock()
            validation.admin = Mock()
            marker = Path(directory) / "restart-scenario-id"
            marker.write_text("7")
            validation.finish()
            validation.admin.assert_called_once_with("route-scenarios/7", method="DELETE")
            self.assertFalse(marker.exists())

    def test_dead_service_is_restarted(self):
        with tempfile.TemporaryDirectory() as directory:
            validation = self.validation(directory)
            validation.alive = Mock(return_value=False)
            validation.restart = Mock()
            validation.restore_service()
            validation.restart.assert_called_once()

    def test_stuck_shutdown_is_stopped_and_restarted(self):
        with tempfile.TemporaryDirectory() as directory:
            validation = self.validation(directory)
            validation.alive = Mock(side_effect=[True, True, True, False, False, False])
            validation.ownership = Mock()
            validation.restart = Mock()
            with patch.object(restart.time, "monotonic", side_effect=[0, 11, 11]), \
                 patch.object(restart.os, "kill") as kill:
                validation.restore_service()
            self.assertEqual(validation.ownership.call_count, 2)
            kill.assert_called_once_with(validation.pid, signal.SIGKILL)
            validation.restart.assert_called_once()

    def test_drain_failure_always_removes_secret_file(self):
        with tempfile.TemporaryDirectory() as directory:
            validation = self.validation(directory)
            with patch.object(restart.subprocess, "run", side_effect=RuntimeError("drain failed")), \
                 self.assertRaises(RuntimeError):
                validation.drain("failure")
            self.assertFalse((Path(directory) / "admin-input").exists())


class MessageIdentityTests(unittest.TestCase):
    def test_message_uses_gateway_request_id_header(self):
        validation = restart.RestartValidation.__new__(restart.RestartValidation)
        validation.api = Mock(return_value=({"type": "message"}, {"request-id": "req_01storage"}))
        with patch.dict("os.environ", {"REQUEST_PATH": "/claude/storage/v1/messages"}):
            self.assertEqual(validation.message(), "req_01storage")

    def test_message_rejects_missing_gateway_request_id(self):
        validation = restart.RestartValidation.__new__(restart.RestartValidation)
        validation.api = Mock(return_value=({"type": "message"}, {"x-request-id": "upstream-only"}))
        with patch.dict("os.environ", {"REQUEST_PATH": "/claude/storage/v1/messages"}):
            with self.assertRaisesRegex(AssertionError, "missing request id"):
                validation.message()


class RedisStorageCheckTests(unittest.TestCase):
    def test_snapshot_query_uses_separate_observability_server_and_database(self):
        validation = restart.RestartValidation.__new__(restart.RestartValidation)
        env = {
            "PG_CONTAINER": "postgres-test",
            "PG_USER": "test-user",
            "OBS_REDIS_CONTAINER": "observability-test",
            "CLAUDE_POOL_OBSERVABILITY_REDIS_URL": "redis://127.0.0.1:26380/7",
            "CLAUDE_POOL_OBSERVABILITY_REDIS_KEY_PREFIX": "validation:obs",
            "STORAGE_REQUIRE_OBSERVABILITY_REDIS": "1",
        }
        with patch.dict("os.environ", env), \
             patch.object(restart.subprocess, "check_output", side_effect=["1", "1"]) as execute:
            result = validation.storage_check(["req_01storage"])
        self.assertEqual(result, {"postgresRows": 1, "redisSnapshots": 1})
        redis_command = execute.call_args_list[1].args[0]
        self.assertEqual(redis_command[2:6], ["observability-test", "redis-cli", "-n", "7"])
        self.assertTrue(redis_command[-1].startswith("validation:obs:usage:records:item:"))

    def test_required_observability_snapshot_cannot_fall_back_to_business_redis(self):
        validation = restart.RestartValidation.__new__(restart.RestartValidation)
        with patch.dict("os.environ", {"PG_CONTAINER": "postgres-test", "PG_USER": "test-user",
                                       "STORAGE_REQUIRE_OBSERVABILITY_REDIS": "1",
                                       "REDIS_CONTAINER": "business-redis"}), \
             patch.object(restart.subprocess, "check_output", return_value="1") as execute:
            with self.assertRaisesRegex(AssertionError, "observability Redis is required"):
                validation.storage_check(["req_01storage"])
        execute.assert_called_once()


if __name__ == "__main__":
    unittest.main()
