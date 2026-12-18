"""通过仓库构建封装执行 Cargo，并在清理之前冻结测试产物。"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]


def scoped_output(scope, command, env=None):
    environment = dict(os.environ if env is None else env)
    environment.pop("CARGO_TARGET_DIR", None)
    environment["CARGO_INCREMENTAL"] = "0"
    common = subprocess.check_output(
        ["git", "rev-parse", "--git-common-dir"], cwd=ROOT,
        env=environment, text=True, encoding="utf8").strip()
    common = (ROOT / common).resolve()
    wrapper = common.parent / "feature/tests/run-cargo-scoped.sh"
    if not wrapper.is_file():
        raise RuntimeError(f"缺少仓库构建封装 {wrapper}")
    return subprocess.check_output(
        ["bash", "-c", 'tr -d "\\r" < "$1" | bash -s -- "$2" -- "${@:3}"',
         "scoped-cargo", str(wrapper), scope, *map(str, command)],
        cwd=ROOT, env=environment, text=True, encoding="utf8")


def build_test(snapshot, destination, env):
    scoped_output("storage-bench-test", [sys.executable, __file__,
                  "--snapshot", snapshot, "--destination", destination], env)


def metadata(snapshot, env=None):
    result = scoped_output("storage-bench-metadata", [sys.executable, __file__,
        "--snapshot", snapshot, "--metadata"], env)
    return json.loads(result)


def freeze_test(snapshot, destination):
    process = subprocess.run(["cargo", "test", "--locked", "--manifest-path",
        str(snapshot / "Cargo.toml"), "--bin", "claude-pool", "-j", "1", "--no-run",
        "--message-format=json-render-diagnostics"], cwd=snapshot,
        stdout=subprocess.PIPE, text=True, encoding="utf8", check=True)
    artifacts = [json.loads(line) for line in process.stdout.splitlines() if line.strip()]
    executables = [Path(item["executable"]) for item in artifacts
                   if item.get("executable") and item.get("profile", {}).get("test")]
    if len(executables) != 1:
        raise RuntimeError(f"预期一个测试产物，实际 {len(executables)}")
    shutil.copy2(executables[0], destination)
    destination.chmod(0o500)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", type=Path, required=True)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--destination", type=Path)
    action.add_argument("--metadata", action="store_true")
    arguments = parser.parse_args()
    if arguments.metadata:
        subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1",
            "--filter-platform", "x86_64-unknown-linux-gnu"],
            cwd=arguments.snapshot.resolve(), check=True)
    else:
        freeze_test(arguments.snapshot.resolve(), arguments.destination.resolve())
