# -*- coding: utf-8 -*-
"""仅核对仓库内交接资料和历史产物；不联网、不编译、不读取原机器会话。"""

import collections
import gzip
import hashlib
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[3]
PLAN = ROOT / "docs/platform-refactor"
HISTORY = PLAN / "history/session-01a232af-20261206"
IMPLEMENTATION = "d09f10c7f3c7fa5284cc3c0f872d23c2a82fe659"
RECORDED = "5035c3284afd5f0ce858aa5b70d833bddb8e05cf"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def verify():
    errors = []
    for commit in (IMPLEMENTATION, RECORDED):
        result = subprocess.run(["git", "merge-base", "--is-ancestor", commit, "HEAD"], cwd=ROOT,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode:
            errors.append("当前HEAD缺少基准历史；需要非浅克隆及feat/platform-refactor正确提交：" + commit)

    manifest = read_json(HISTORY / "manifest.json")
    rows = [json.loads(line) for line in (HISTORY / "可见消息.jsonl").read_text(encoding="utf-8").splitlines()]
    counts = dict(collections.Counter("user" if row["role"] == "user" else row["phase"] for row in rows))
    if counts != manifest["counts"] or len(rows) != manifest["messageTotal"]:
        errors.append("835条可见消息计数与manifest不符")
    for number, row in enumerate(rows, 1):
        displayed = "\n".join(line.rstrip() for line in row["text"].splitlines()).rstrip()
        volume = (HISTORY / row["archive"]).read_text(encoding="utf-8")
        if row["number"] != number or displayed not in volume:
            errors.append("分卷缺少对应消息：" + str(number))

    materials = read_json(HISTORY / "资料快照清单.json")["materials"]
    material_changes = []
    for material in materials:
        path = ROOT / material["path"]
        historical = subprocess.check_output(
            ["git", "show", RECORDED + ":" + material["path"]], cwd=ROOT)
        if sha(historical) != material["sha256"] or len(historical) != material["bytes"]:
            errors.append("历史提交内资料快照不符：" + material["path"])
        if not path.is_file() or sha(path.read_bytes()) != material["sha256"]:
            material_changes.append(material["path"])

    archive = PLAN / "history/g7-evidence-20261205/final"
    archive_manifest = read_json(archive / "manifest.json")
    exact_gzip_count = 0
    for item in archive_manifest["items"]:
        path = archive / item["destination"]
        if not path.is_file():
            errors.append("历史最终证据缺失：" + item["destination"])
            continue
        raw = path.read_bytes()
        if sha(raw) != item["archiveSha256"] or len(raw) != item["archiveBytes"]:
            errors.append("历史归档字节不符：" + item["destination"])
        if item["transform"].startswith("byte-exact gzip"):
            decoded = gzip.decompress(raw)
            exact_gzip_count += 1
            if sha(decoded) != item["sourceSha256"] or len(decoded) != item["sourceBytes"]:
                errors.append("历史gzip无法还原源字节：" + item["destination"])

    frozen = read_json(archive / "identity/final-source-hashes.json")["files"]
    source_changes = []
    for name, expected in frozen.items():
        path = ROOT / name
        if not path.is_file() or sha(path.read_bytes()) != expected:
            source_changes.append(name)

    docs = [PLAN / "继续工作指南.md", PLAN / "README.md", PLAN / "PROGRESS.md",
            *sorted((PLAN / "handoff").glob("*.md"))]
    local_archive = PLAN / "history/handoff-artifacts-20261207"
    local_items = read_json(local_archive / "manifest.json")["items"]
    for item in local_items:
        path = local_archive / item["destination"]
        if not path.is_file() or sha(path.read_bytes()) != item["archiveSha256"]:
            errors.append("本地产物归档不符：" + item["destination"])
    docs.append(local_archive / "README.md")
    link_count = 0
    for document in docs:
        for target in re.findall(r"(?<!!)\[[^\]]+\]\(([^)]+)\)", document.read_text(encoding="utf-8")):
            target = target.split("#", 1)[0]
            if not target or re.match(r"\w+://", target):
                continue
            link_count += 1
            if not (document.parent / target).exists():
                errors.append("交接链接失效：" + str(document.relative_to(ROOT)) + " -> " + target)

    return {
        "status": "FAIL" if errors else "PASS",
        "head": git("rev-parse", "HEAD"),
        "branch": git("branch", "--show-current"),
        "repositoryOnly": True,
        "sourceSessionsNeeded": False,
        "visibleMessages": len(rows),
        "historicalMaterialSnapshots": len(materials),
        "historicalMaterialSnapshotCommit": RECORDED,
        "materialChangesSinceHistoricalSnapshot": material_changes,
        "finalEvidenceItems": len(archive_manifest["items"]),
        "byteExactGzipVerified": exact_gzip_count,
        "historicalSourceFiles": len(frozen),
        "additionalLocalArtifactsVerified": len(local_items),
        "sourceChangesSinceHistoricalCandidate": source_changes,
        "sourceChangeMeaning": "差异是后续变更清单，不自动判错；有差异时历史产品测试不能证明当前源码已通过",
        "navigationLinksChecked": link_count,
        "errors": errors,
        "scope": "仓库资料完整性和历史候选差异；不是新机器产品验证、原始会话认证或生产完成证明",
    }


if __name__ == "__main__":
    try:
        report = verify()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        report = {"status": "FAIL", "errorClass": type(error).__name__, "detail": str(error)}
    print(json.dumps(report, ensure_ascii=False, indent=2))
    sys.exit(0 if report["status"] == "PASS" else 1)
