# -*- coding: utf-8 -*-
"""核对历史提取覆盖、正文、祖先提交和新写导航；不运行产品测试。"""

import collections
import hashlib
import json
import pathlib
import re
import subprocess

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[3]
HOME = pathlib.Path.home()


def main():
    manifest = json.loads((HERE / "manifest.json").read_text())
    rows = [json.loads(line) for line in (HERE / "可见消息.jsonl").read_text().splitlines()]
    source_paths = {path.name: path for path in (HOME / ".codex/sessions").rglob(f"*{manifest['threadId']}*.jsonl")}
    sources, expected, secrets = {}, [], set()
    for source in manifest["sources"]:
        raw = source_paths[source["fileName"]].read_bytes()
        assert len(raw) == source["bytes"] and hashlib.sha256(raw).hexdigest() == source["sha256"]
        sources[source["id"]] = [json.loads(line) for line in raw.decode("utf-8").splitlines()]
        for line, item in enumerate(sources[source["id"]], 1):
            payload = item.get("payload", {})
            text = message_text(payload)
            if item.get("type") != "response_item" or payload.get("type") != "message":
                continue
            role = payload.get("role")
            if role == "user":
                secrets.update(re.findall(r"sk-[A-Za-z0-9_-]{20,}", text))
                if text.startswith(("# AGENTS.md", "<codex_internal_context", "<environment_context>")):
                    continue
            if role == "assistant" and payload.get("phase") not in ("commentary", "final_answer"):
                continue
            if role in ("user", "assistant") and text:
                expected.append((item.get("timestamp"), source["id"], line))
    assert sorted(expected) == [(row["timestamp"], row["source"], row["line"]) for row in rows]

    def clean(text):
        for secret in secrets:
            text = text.replace(secret, "[已脱敏：真实协议密钥]")
        text = re.sub(re.escape(str(ROOT.parent)) + r"/(?=2ue_kiro\.rs)", "../", text)
        text = text.replace(str(HOME), "<HOME>")
        text = re.sub(r"(?i)(postgres(?:ql)?://[^\s:/]+:)[^\s@]+(@)",
                      lambda match: match[1] + "[已脱敏口令]" + match[2], text)
        return re.sub(r"(?i)(Bearer\s+)([A-Za-z0-9_.-]{24,})",
                      lambda match: match[1] + "[已脱敏令牌]", text)

    for number, row in enumerate(rows, 1):
        payload = sources[row["source"]][row["line"] - 1]["payload"]
        assert clean(message_text(payload)) == row["text"] and row["number"] == number
        displayed = "\n".join(line.rstrip() for line in row["text"].splitlines()).rstrip()
        assert displayed in (HERE / row["archive"]).read_text()
    counts = dict(collections.Counter("user" if row["role"] == "user" else row["phase"] for row in rows))
    assert counts == manifest["counts"] and len(rows) == manifest["messageTotal"] == 835

    previous_source = manifest["predecessorSource"]
    previous_paths = list((HOME / ".claude/projects").rglob(previous_source["fileName"]))
    assert len(previous_paths) == 1
    previous_raw = previous_paths[0].read_bytes()
    assert len(previous_raw) == previous_source["bytes"] and hashlib.sha256(previous_raw).hexdigest() == previous_source["sha256"]
    previous_count = 0
    for line in previous_raw.decode("utf-8").splitlines():
        item = json.loads(line)
        if item.get("type") != "user":
            continue
        content = item.get("message", {}).get("content", "")
        if isinstance(content, list):
            content = "\n".join(value.get("text", "") for value in content if value.get("type") == "text")
        if not content or content.startswith(("<", "[Request interrupted", "# /loop")):
            continue
        previous_count += 1
        displayed = "\n".join(line.rstrip() for line in clean(content).splitlines()).rstrip()
        assert displayed in (HERE / "前序任务指令.md").read_text()
    assert previous_count == previous_source["taskMessages"] == 16

    commits = [line.split("\t")[0] for line in (HERE / "提交清单.tsv").read_text().splitlines()[1:]]
    for commit in commits:
        subprocess.run(["git", "merge-base", "--is-ancestor", commit, "HEAD"], cwd=ROOT, check=True)
    assert len(commits) == 20
    new_docs = [HERE / name for name in (
        "README.md", "背景决策与实施全过程.md", "当前进度与继续步骤.md", "阶段证据索引.md",
        "原始需求与整理后需求.md", "方案与模块职责.md", "决策记录与取舍.md",
        "策略规则与执行边界.md", "现象问题与处置记录.md", "资料来源与使用边界.md",
    )]
    missing, link_count = [], 0
    for file in new_docs:
        for target in re.findall(r"(?<!!)\[[^\]]+\]\(([^)]+)\)", file.read_text()):
            target = target.split("#", 1)[0]
            if not target or re.match(r"\w+://", target):
                continue
            link_count += 1
            if target != "记录核验.json" and not (file.parent / target).exists():
                missing.append({"file": file.name, "target": target})
    assert not missing, missing
    original_requirements = (ROOT / "docs/platform-refactor/00-需求与约束.md").read_text()
    curated = (HERE / "原始需求与整理后需求.md").read_text()
    for requirement in re.findall(r"^\| O[1-8] \| (.+) \|$", original_requirements, re.MULTILINE):
        assert requirement in curated
    assert len(re.findall(r"^\| R\d+ \|", curated, re.MULTILINE)) == 14
    assert len(re.findall(r"^\| C\d+ \|", curated, re.MULTILINE)) == 15
    decisions = re.findall(r"^\| (D\d+) \|", (HERE / "决策记录与取舍.md").read_text(), re.MULTILINE)
    phenomena = re.findall(r"^\| (P\d+)\b", (HERE / "现象问题与处置记录.md").read_text(), re.MULTILINE)
    assert decisions == [f"D{number:02}" for number in range(1, 35)]
    assert phenomena == [f"P{number:02}" for number in range(1, 40)]
    materials = json.loads((HERE / "资料快照清单.json").read_text())
    for material in materials["materials"]:
        raw = (ROOT / material["path"]).read_bytes()
        assert len(raw) == material["bytes"] and hashlib.sha256(raw).hexdigest() == material["sha256"]
    for file in HERE.iterdir():
        if not file.is_file():
            continue
        text = file.read_text()
        assert not any(secret in text for secret in secrets), file.name
        assert not re.search(r"sk-[A-Za-z0-9_-]{20,}", text), file.name
        assert str(HOME) not in text, file.name

    changed = subprocess.check_output(["git", "diff", "--name-only", "d09f10c7", "--", "docs/platform-refactor/history"], cwd=ROOT, text=True).splitlines()
    previous_history = [name for name in changed if "/session-01a232af-20261206/" not in name]
    assert not previous_history, previous_history
    tracked_changes = subprocess.check_output(["git", "diff", "--name-only", "d09f10c7"], cwd=ROOT, text=True).splitlines()
    assert all(name.startswith("docs/platform-refactor/") for name in tracked_changes)
    report = {
        "status": "PASS", "recordedAt": "2026-12-06", "implementationHead": manifest["implementationHead"],
        "branch": manifest["recordBranch"], "sourceFilesVerified": 2,
        "visibleMessagesExactAfterDeclaredRedactions": len(rows), "counts": counts,
        "allMessagesPresentInMarkdownVolumes": True, "markdownDisplayTransformation": "仅去行尾空白和文末空行，JSONL保留脱敏后原正文",
        "predecessorTaskMessages": previous_count, "predecessorSourceHashAndTaskBodiesVerified": True,
        "implementationCommitsVerifiedAsAncestors": len(commits), "authoredDocumentRelativeLinksChecked": link_count,
        "authoredDocumentRelativeLinksMissing": missing,
        "originalRequirementQuotesVerified": 8, "curatedRequirements": 14, "inheritedConstraints": 15,
        "decisionRecords": len(decisions), "phenomenonRecords": len(phenomena),
        "materialSnapshotsVerified": len(materials["materials"]),
        "historicalQuotedLinks": "历史消息原链接保留当时措辞；不作为新增导航或当前权威",
        "secretScan": "通过：无源消息真实key、长sk令牌或本机用户绝对路径",
        "priorVersionedHistoryModified": previous_history, "productCodeChanged": False,
        "productTestsRerun": False, "liveUpstreamRequestsSent": False,
        "checks": ["源文件字节数与SHA256", "筛选口径下源消息集合一一对应", "各正文仅作声明的脱敏替换",
                   "835正文全部出现在11卷中", "20历史提交均是HEAD祖先", "新写导航链接存在",
                   "旧证据内容未修改", "真实密钥与本机用户路径扫描", "跟踪文件差异仅限本任务文档",
                   "8条原话/14需求/15约束/34决策/39现象完整", "资料快照大小与SHA256"],
    }
    (HERE / "记录核验.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(report, ensure_ascii=False, indent=2))


def message_text(payload):
    return "\n".join(value.get("text", "") for value in payload.get("content", [])
                     if value.get("type") in ("input_text", "output_text", "text"))


if __name__ == "__main__":
    main()
