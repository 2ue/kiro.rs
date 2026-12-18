import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("check-drain.py")
SPEC = importlib.util.spec_from_file_location("check_drain", SCRIPT)
CHECK_DRAIN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK_DRAIN)


def fixture():
    pending = dict(
        queued=0,
        active=0,
        releases=0,
        upstream=0,
        persist=0,
        postgres=0,
        redis=0,
    )
    dispatch = {"progressing": True}
    stats = {
        "pendingPersistRecords": 0,
        "writerAccepted": 10,
        "writerFinished": 10,
        "redisWriterAccepted": 8,
        "redisWriterFinished": 8,
        "abandonedPersistRecords": 0,
        "droppedPersistRecords": 0,
        "rejectedAfterShutdown": 0,
        "rejectedByCleanupWatermark": 0,
        "droppedRedisRecords": 0,
        "backpressuredRedisRecords": 0,
    }
    return pending, dispatch, stats


class DrainVerdictTests(unittest.TestCase):
    def test_redis_materialization_drop_is_degraded_without_durable_loss(self):
        pending, dispatch, stats = fixture()
        stats["droppedRedisRecords"] = 3
        report, failed = CHECK_DRAIN.evaluate_drain(pending, dispatch, stats, 1.25)
        self.assertFalse(failed)
        self.assertEqual(report["verdict"], "PASS")
        self.assertEqual(report["redisMaterialization"]["status"], "degraded")
        self.assertEqual(report["redisMaterialization"]["droppedRecords"], 3)

    def test_postgres_drop_is_a_failure(self):
        pending, dispatch, stats = fixture()
        stats["droppedPersistRecords"] = 1
        report, failed = CHECK_DRAIN.evaluate_drain(pending, dispatch, stats, 1.25)
        self.assertTrue(failed)
        self.assertEqual(report["verdict"], "FAIL")

    def test_pending_postgres_record_is_a_failure(self):
        pending, dispatch, stats = fixture()
        pending["persist"] = 1
        report, failed = CHECK_DRAIN.evaluate_drain(pending, dispatch, stats, 30.0)
        self.assertTrue(failed)
        self.assertEqual(report["verdict"], "FAIL")

    def test_shutdown_rejection_is_a_failure(self):
        pending, dispatch, stats = fixture()
        stats["rejectedAfterShutdown"] = 1
        report, failed = CHECK_DRAIN.evaluate_drain(pending, dispatch, stats, 1.25)
        self.assertTrue(failed)
        self.assertEqual(report["verdict"], "FAIL")


if __name__ == "__main__":
    unittest.main()
