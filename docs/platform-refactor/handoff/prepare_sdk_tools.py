# -*- coding: utf-8 -*-
"""从已归档本地产物恢复B15工具，只改路径选择，不安装依赖或运行服务。"""

import argparse
import ast
import hashlib
import json
import pathlib
import re
import shutil

ROOT = pathlib.Path(__file__).resolve().parents[3]
SOURCE = ROOT / "docs/platform-refactor/history/handoff-artifacts-20261207/sdk"
TARGET_ROOT = ROOT / "target/platform-refactor-validation"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--destination", type=pathlib.Path,
                        default=TARGET_ROOT / "handoff-sdk-kit")
    args = parser.parse_args()
    destination = args.destination.resolve()
    if not destination.is_relative_to(TARGET_ROOT.resolve()) or destination == TARGET_ROOT.resolve():
        parser.error("输出必须位于本仓库target/platform-refactor-validation下")
    if destination.exists():
        parser.error("输出必须是新目录，不能覆盖旧运行或工具")
    archive = json.loads((SOURCE.parent / "manifest.json").read_text(encoding="utf-8"))
    for item in archive["items"]:
        if item["destination"].startswith("sdk/"):
            path = SOURCE.parent / item["destination"]
            if sha(path) != item["archiveSha256"]:
                parser.error("归档工具哈希不匹配：" + item["destination"])
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(SOURCE, destination)
    (destination / "runtime").mkdir(mode=0o700)
    lifecycle = destination / "run-owned-sdk.py"
    original = lifecycle.read_text(encoding="utf-8")
    updated = original.replace("ROOT = HERE.parents[2]", "ROOT = next(parent for parent in HERE.parents if (parent / 'Cargo.toml').is_file())")
    updated = updated.replace("(ROOT / 'Cargo.toml').is_file() and ROOT.name == '2ue_kiro.rs-platform-refactor'",
                              "(ROOT / 'Cargo.toml').is_file()")
    before = ast.parse(original)
    after = ast.parse(updated)
    original_lifecycle = next(node for node in before.body if isinstance(node, ast.ClassDef) and node.name == "Lifecycle")
    updated_lifecycle = next(node for node in after.body if isinstance(node, ast.ClassDef) and node.name == "Lifecycle")
    if ast.dump(original_lifecycle, include_attributes=False) != ast.dump(updated_lifecycle, include_attributes=False):
        raise ValueError("生命周期业务AST不能改变")
    lifecycle.write_text(updated, encoding="utf-8")
    common = destination / "sdk/common.mjs"
    text = common.read_text(encoding="utf-8")
    text, js_count = re.subn(r"export const DEFAULT_JS_SDK=.*?;", "export const DEFAULT_JS_SDK=process.env.G7_JS_SDK_PATH||'';", text, count=1)
    text, cli_count = re.subn(r"export const GEMINI_CLI=.*?;", "export const GEMINI_CLI=process.env.G7_GEMINI_CLI_PATH||'';", text, count=1)
    if (js_count, cli_count) != (1, 1):
        raise ValueError("工具路径声明与归档版本不符")
    common.write_text(text, encoding="utf-8")
    guard_check = destination / "sdk/cli-offline-selfcheck.mjs"
    text = guard_check.read_text(encoding="utf-8")
    old_here = "const here=resolve('target/platform-refactor-validation/g7/sdk')"
    if text.count(old_here) != 1:
        raise ValueError("网络守卫自检路径与归档版本不符")
    text = "import { fileURLToPath } from 'node:url';\n" + text.replace(
        old_here, "const here=resolve(fileURLToPath(new URL('.',import.meta.url)))")
    guard_check.write_text(text, encoding="utf-8")
    report = {
        "status": "PREPARED_NOT_EXECUTED",
        "repository": str(ROOT),
        "destination": str(destination),
        "changes": ["自动发现本仓库Cargo.toml", "去除仓库目录名字断言", "JS与GeminiCLI路径由G7环境变量显式提供",
                    "网络守卫离线自检读取自身目录中的工具，保留原断言"],
        "lifecycleBusinessAstUnchanged": True,
        "oracleFiles": {path.name: sha(path) for path in (destination / "sdk").iterdir()
                        if path.is_file() and path.name != "common.mjs"},
        "productTestsRun": False,
        "dependenciesInstalled": False,
    }
    (destination / "prepared.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
