import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import scoped_cargo


class ScopedCargoTests(unittest.TestCase):
    def test_wrapper_discovers_common_checkout_and_owns_target(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            (root / ".git").mkdir()
            wrapper = root / "feature/tests/run-cargo-scoped.sh"
            wrapper.parent.mkdir(parents=True)
            wrapper.write_text("#!/bin/bash\n")
            with patch.object(scoped_cargo, "ROOT", root), patch.object(
                scoped_cargo.subprocess, "check_output",
                side_effect=[str(root / ".git") + "\n", "{}"]
            ) as execute:
                scoped_cargo.scoped_output("bench", ["python3", "helper.py"],
                    {"CARGO_TARGET_DIR": "/forbidden", "CARGO_INCREMENTAL": "1",
                     "KIRO_VALIDATION_TARGET_ROOT": "/owned"})
            command, options = execute.call_args
            self.assertEqual(command[0][0], "bash")
            self.assertIn(str(wrapper), command[0])
            self.assertNotIn("CARGO_TARGET_DIR", options["env"])
            self.assertEqual(options["env"]["CARGO_INCREMENTAL"], "0")
            self.assertEqual(options["env"]["KIRO_VALIDATION_TARGET_ROOT"], "/owned")

    def test_test_binary_is_frozen_inside_scoped_process(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            binary = root / "target-test"
            binary.write_bytes(b"completed-test-binary")
            destination = root / "frozen-test"
            artifact = {"executable": str(binary), "profile": {"test": True}}
            with patch.object(scoped_cargo.subprocess, "run") as execute:
                execute.return_value.stdout = json.dumps(artifact) + "\n"
                scoped_cargo.freeze_test(root, destination)
            self.assertEqual(destination.read_bytes(), binary.read_bytes())
            self.assertEqual(destination.stat().st_mode & 0o777, 0o500)
            self.assertEqual(execute.call_args.kwargs["cwd"], root)

    def test_missing_or_ambiguous_artifacts_fail(self):
        with tempfile.TemporaryDirectory() as name, patch.object(
            scoped_cargo.subprocess, "run"
        ) as execute:
            root = Path(name)
            execute.return_value.stdout = '{"reason":"build-finished"}\n'
            with self.assertRaisesRegex(RuntimeError, "实际 0"):
                scoped_cargo.freeze_test(root, root / "missing")


if __name__ == "__main__":
    unittest.main()
