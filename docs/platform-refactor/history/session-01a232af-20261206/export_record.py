# -*- coding: utf-8 -*-
"""从本地历史只提取可见任务消息；原始会话和凭据不进入版本库。"""

import collections
import hashlib
import json
import pathlib
import re
import subprocess


HERE = pathlib.Path(__file__).resolve().parent
HOME = pathlib.Path.home()
ROOT = HERE.parents[3]
THREAD = "01a232af-141b-7783-a69a-4fb2cb637687"
PREVIOUS = "03ed2464-c18a-44c5-b623-b5648ce0492e"


def main():
    paths = sorted((HOME / ".codex/sessions").rglob(f"*{THREAD}*.jsonl"))
    if len(paths) != 2:
        raise SystemExit("预期两个会话源文件，实际来源发生变化；先人工核对")
    sources = []
    records = []
    events = []
    excluded = collections.Counter()
    redactions = collections.Counter()
    secrets = set()
    parsed_sources = []
    for ordinal, path in enumerate(paths, 1):
        raw = path.read_bytes()
        parsed = [json.loads(line) for line in raw.decode("utf-8").splitlines()]
        source_id = f"S{ordinal}"
        sources.append({"id": source_id, "fileName": path.name,
                        "bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
        parsed_sources.append((source_id, parsed))
        for item in parsed:
            payload = item.get("payload", {})
            if item.get("type") == "response_item" and payload.get("type") == "message" and payload.get("role") == "user":
                text = message_text(payload)
                secrets.update(re.findall(r"sk-[A-Za-z0-9_-]{20,}", text))

    def clean(text):
        for secret in secrets:
            if secret in text:
                redactions["真实密钥"] += text.count(secret)
                text = text.replace(secret, "[已脱敏：真实协议密钥]")
        text, count = re.subn(re.escape(str(ROOT.parent)) + r"/(?=2ue_kiro\.rs)", "../", text)
        redactions["本机项目路径"] += count
        text, count = re.subn(re.escape(str(HOME)), "<HOME>", text)
        redactions["本机用户路径"] += count
        text, count = re.subn(r"(?i)(postgres(?:ql)?://[^\s:/]+:)[^\s@]+(@)", r"\1[已脱敏口令]\2", text)
        redactions["PG连接口令"] += count
        text, count = re.subn(r"(?i)(Bearer\s+)([A-Za-z0-9_.-]{24,})", r"\1[已脱敏令牌]", text)
        redactions["Bearer令牌"] += count
        return text

    for source_id, parsed in parsed_sources:
        for number, item in enumerate(parsed, 1):
            payload = item.get("payload", {})
            if item.get("type") == "event_msg" and payload.get("type") in ("task_started", "task_complete", "turn_aborted"):
                events.append({"source": source_id, "line": number, "timestamp": item.get("timestamp"),
                               "event": payload.get("type"), "reason": payload.get("reason")})
            if item.get("type") != "response_item" or payload.get("type") != "message":
                continue
            role, phase = payload.get("role"), payload.get("phase")
            text = message_text(payload)
            if role == "user" and text.startswith(("# AGENTS.md", "<codex_internal_context", "<environment_context>")):
                excluded[text.splitlines()[0][:80]] += 1
                continue
            if role == "assistant" and phase not in ("commentary", "final_answer"):
                continue
            if role not in ("user", "assistant") or not text:
                continue
            records.append({"source": source_id, "line": number, "timestamp": item.get("timestamp"),
                            "role": role, "phase": phase, "id": payload.get("id"), "text": clean(text)})
    records.sort(key=lambda row: (row["timestamp"], row["source"], row["line"]))
    parts = []
    for offset in range(0, len(records), 80):
        part = offset // 80 + 1
        name = f"对话记录-{part:02}.md"
        chunk = records[offset:offset + 80]
        lines = [f"# 目标会话可见记录，第 {part} 卷", "",
                 f"范围：消息 {offset + 1}–{offset + len(chunk)}；时间使用原始 UTC。返回[总入口](README.md)。", "",
                 "本卷保留任务指令、进度说明和最终交接的内容顺序，不改写历史完成状态。密钥、连接口令和本机用户名路径按 manifest 规则替换；不含内部推理、工具完整输出或自动注入上下文。旧句柄和‘运行中’均为历史，不能据此恢复进程。", ""]
        for number, row in enumerate(chunk, offset + 1):
            row["number"], row["archive"] = number, name
            label = "任务指令" if row["role"] == "user" else ("进度说明" if row["phase"] == "commentary" else "最终回复或交接")
            lines += [f"## 消息 {number:04} · {row['timestamp']} · {label}", "",
                      f"来源：`{row['source']}:{row['line']}`；消息 ID：`{row['id'] or '源记录未给出'}`。", "", row["text"], ""]
        write(name, "\n".join(lines))
        parts.append({"path": name, "messages": len(chunk), "first": offset + 1, "last": offset + len(chunk)})
    instructions = ["# 任务指令与范围变更原文", "", "目标会话全部非注入任务消息，按 UTC 时间顺序；密钥脱敏。逐条对应[可见记录](README.md)。", ""]
    for row in records:
        if row["role"] == "user":
            instructions += [f"## {row['timestamp']} · 消息 {row['number']:04}", "",
                             f"来源 `{row['source']}:{row['line']}`；[上下文]({row['archive']})。", "", row["text"], ""]
    write("任务指令原文.md", "\n".join(instructions))
    write("可见消息.jsonl", "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in records))
    write_json("回合事件.json", events)
    log = subprocess.check_output(["git", "log", "--reverse", "--format=%H%x09%aI%x09%s", "4865c657..d09f10c7"], cwd=ROOT, text=True)
    write("提交清单.tsv", "commit\tcommitted_at\tsubject\n" + log)

    candidates = list((HOME / ".claude/projects").rglob(f"{PREVIOUS}.jsonl"))
    if len(candidates) != 1:
        raise SystemExit("前序会话来源不唯一，先人工核对")
    previous_path = candidates[0]
    previous_raw = previous_path.read_bytes()
    previous = []
    for number, line in enumerate(previous_raw.decode("utf-8").splitlines(), 1):
        item = json.loads(line)
        if item.get("type") != "user":
            continue
        content = item.get("message", {}).get("content", "")
        if isinstance(content, list):
            content = "\n".join(value.get("text", "") for value in content if value.get("type") == "text")
        if not content or content.startswith(("<", "[Request interrupted", "# /loop")):
            continue
        previous.append({"line": number, "timestamp": item.get("timestamp"), "text": clean(content)})
    lines = ["# 前序 Claude 会话任务指令", "",
             f"前序会话 `{PREVIOUS}` 中可读取的普通任务消息，解释起因、方案讨论、实施启动和 R0/R1 的历史。已固化且更完整的需求原话仍见[00](../../00-需求与约束.md)。排除工具结果、环境/命令包装、循环调度技能全文与自动附件；此处不是前序整段会话全文。", ""]
    for row in previous:
        lines += [f"## {row['timestamp']} · 来源行 {row['line']}", "", row["text"], ""]
    write("前序任务指令.md", "\n".join(lines))
    manifest = {
        "schemaVersion": 1, "recordedAt": "2026-12-06", "threadId": THREAD, "predecessorThreadId": PREVIOUS,
        "implementationHead": "d09f10c7f3c7fa5284cc3c0f872d23c2a82fe659",
        "recordBranch": "docs/platform-refactor-session-record-20261206", "sources": sources,
        "predecessorSource": {"fileName": previous_path.name, "bytes": len(previous_raw),
                              "sha256": hashlib.sha256(previous_raw).hexdigest(), "taskMessages": len(previous)},
        "counts": dict(collections.Counter("user" if row["role"] == "user" else row["phase"] for row in records)),
        "messageTotal": len(records), "parts": parts, "excludedInjectedMessages": dict(excluded), "redactions": dict(redactions),
        "rules": ["只提取 response_item/message，排除 event_msg 内的重复消息",
                  "assistant 只保留 commentary/final_answer，不提取 reasoning、analysis 或 compacted",
                  "排除用户槽中的 AGENTS、environment_context 与 codex_internal_context 自动注入",
                  "JSONL正文保留完整内容，仅替换密钥、连接口令、Bearer及本机用户名绝对路径；Markdown展示去除行尾空白和文末空行",
                  "工具结果以既有阶段验收和提交内证据为权威；本包不复制完整运行时日志",
                  "源文件仅记录文件名、字节数、SHA256与行号；原JSONL不进入Git"],
    }
    write_json("manifest.json", manifest)
    print(json.dumps({"messageTotal": len(records), "counts": manifest["counts"], "parts": len(parts),
                      "redactions": dict(redactions), "predecessorTasks": len(previous)}, ensure_ascii=False))


def message_text(payload):
    return "\n".join(value.get("text", "") for value in payload.get("content", [])
                     if value.get("type") in ("input_text", "output_text", "text"))


def write(name, content):
    if name.endswith(".md"):
        content = "\n".join(line.rstrip() for line in content.splitlines()).rstrip() + "\n"
    (HERE / name).write_text(content, encoding="utf-8")


def write_json(name, content):
    write(name, json.dumps(content, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
