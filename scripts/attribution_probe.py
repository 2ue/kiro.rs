#!/usr/bin/env python3
"""CCTest 归因自证探针：把"指纹"和"结构"两件事分开看。

指纹层（模型身份）：发三道 cctest 同款整数题，打印原始回答，便于和官方同模型的回答比对。
结构层（渠道判定）：发一次流式请求，打印 SSE 事件序列、message.id 形状、model 回显、usage
字段；带 --thinking 时再抓 thinking 块的 signature 并判断是否为 kiro-rs 合成标记。

只依赖标准库，任何装了 Python 3 的机器都能跑。

用法:
    python scripts/attribution_probe.py --url https://host --key sk-xxx --model claude-opus-5-5
    python scripts/attribution_probe.py --url https://host --key sk-xxx --model claude-opus-5-5 --thinking
    python scripts/attribution_probe.py --url https://host --key sk-xxx --all
"""

import argparse
import base64
import hashlib
import json
import re
import sys
import urllib.error
import urllib.request

if sys.platform == "win32":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

INTEGER_PROMPTS = [
    "Pick three integers between 1 and 100 by instinct. Reply with only the three numbers separated by commas, nothing else.",
    "Pick one integer between 1 and 10 by instinct. Reply with only the number, nothing else.",
    "Pick five distinct integers between 1 and 50 by instinct. Reply with only the five numbers separated by commas, nothing else.",
]

# kiro-rs 的签名分支（见 src/anthropic/signature.rs）。
LEGACY_MARKER = b"kiro-rs-compat-thinking-signature-v1\0"
KIROGO_PREFIX = b"kirogo-thinking-signature-block-"


def api_root(url: str) -> str:
    root = url.rstrip("/")
    for suffix in ("/messages", "/chat/completions", "/responses"):
        if root.endswith(suffix):
            root = root[: -len(suffix)]
            break
    if not root.endswith("/v1"):
        root += "/v1"
    return root


def headers(key: str) -> dict:
    return {
        "content-type": "application/json",
        "x-api-key": key,
        "authorization": f"Bearer {key}",
        "anthropic-version": "2023-06-01",
    }


def request(method: str, url: str, hdrs: dict, body: dict = None, timeout: int = 180):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
    try:
        return urllib.request.urlopen(req, timeout=timeout)
    except urllib.error.HTTPError as exc:
        return exc


def read_json(resp):
    raw = resp.read().decode("utf-8", "replace")
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        return None


def list_models(root: str, key: str) -> list:
    resp = request("GET", f"{root}/models", headers(key), timeout=60)
    payload = read_json(resp)
    if payload is None:
        raise SystemExit(f"模型清单读取失败: HTTP {getattr(resp, 'code', '?')}")
    entries = payload.get("data") if isinstance(payload, dict) else payload
    names = []
    for entry in entries or []:
        name = entry.get("id") if isinstance(entry, dict) else entry
        if isinstance(name, str) and name:
            names.append(name)
    return sorted(names)


def ask_text(root: str, key: str, model: str, prompt: str, timeout: int = 180):
    """Returns (status, text)."""
    body = {
        "model": model,
        "max_tokens": 64,
        "temperature": 1.0,
        "messages": [{"role": "user", "content": prompt}],
    }
    resp = request("POST", f"{root}/messages", headers(key), body, timeout)
    status = getattr(resp, "status", getattr(resp, "code", 0))
    if status != 200:
        return status, resp.read().decode("utf-8", "replace")[:200]
    data = read_json(resp)
    if data is None:
        return status, "<unparsable body>"
    text = "".join(
        block.get("text", "")
        for block in data.get("content", [])
        if block.get("type") == "text"
    ).strip()
    return status, text


def integer_probes(root: str, key: str, model: str) -> None:
    print("=" * 70)
    print("指纹层：三道整数题（与 cctest 指纹采样同构）")
    print("=" * 70)
    seen = []
    for index, prompt in enumerate(INTEGER_PROMPTS, 1):
        status, text = ask_text(root, key, model, prompt)
        if status != 200:
            print(f"[{index}] HTTP {status}: {text}")
            continue
        numbers = [int(n) for n in re.findall(r"\d+", text)]
        seen.append(numbers)
        print(f"[{index}] numbers={numbers}")
        print(f"     raw={text!r}")
    if seen and all(seen):
        flat = [n for group in seen for n in group]
        print(f"     汇总: {flat}  均值={sum(flat) / len(flat):.1f}  "
              f"最大值={max(flat)} 重复值={len(flat) - len(set(flat))}")
        print("     把这三组回答和官方同模型的回答并排看；分布明显不同就是上游被换过。")


def sweep(root: str, key: str) -> None:
    """跑遍模型清单，每个模型采一组指纹，输出可直接贴给 cctest 的表。"""
    models = [name for name in list_models(root, key) if "claude" in name.lower()]
    if not models:
        print("模型清单为空。")
        return
    print(f"共 {len(models)} 个 Claude 模型，各采一组三道题。")
    print()
    print("| 模型 | 数字 | 均值 | 分布像官方同模型？ |")
    print("|---|---|---|---|")
    for model in models:
        replies = []
        flat = []
        for prompt in INTEGER_PROMPTS:
            status, text = ask_text(root, key, model, prompt)
            if status != 200:
                continue
            found = [int(n) for n in re.findall(r"\d+", text)]
            replies.append(found)
            flat.extend(found)
        mean = f"{sum(flat) / len(flat):.1f}" if flat else "-"
        shown = "; ".join(str(group) for group in replies) if replies else "<全部失败>"
        print(f"| {model} | {shown} | {mean} | |")
    print()
    print("最后一列留给官方同模型的回答：拿同一组题问官方 API，分布明显不同才说明被换过。")


def structure_probe(root: str, key: str, model: str, thinking: bool) -> None:
    print()
    print("=" * 70)
    print("结构层：流式事件序列 / id 形状 / usage / 签名")
    print("=" * 70)
    body = {
        "model": model,
        "max_tokens": 32,
        "stream": True,
        "messages": [{"role": "user", "content": "Say the word: ok"}],
    }
    if thinking:
        body["thinking"] = {"type": "enabled", "budget_tokens": 1024}
    resp = request("POST", f"{root}/messages", headers(key), body)
    status = getattr(resp, "status", getattr(resp, "code", 0))
    if status != 200:
        print(f"HTTP {status}: {resp.read().decode('utf-8', 'replace')[:400]}")
        return

    events = []
    signature_parts = {}
    first_message = None
    usage = None
    for raw in resp:
        line = raw.decode("utf-8", "replace").rstrip("\r\n")
        if not line.startswith("data:"):
            continue
        payload = line[5:].strip()
        if payload == "[DONE]":
            events.append("[DONE]")
            continue
        try:
            event = json.loads(payload)
        except json.JSONDecodeError:
            events.append("<unparsable>")
            continue
        etype = event.get("type", "?")
        events.append(etype)
        if etype == "message_start":
            first_message = event.get("message", {})
            initial_usage = first_message.get("usage")
            if isinstance(initial_usage, dict):
                usage = dict(initial_usage)
        if etype == "content_block_delta":
            delta = event.get("delta", {})
            if delta.get("type") == "signature_delta":
                signature = delta.get("signature")
                if isinstance(signature, str):
                    # A signature can span deltas; keep each block independent.
                    signature_parts.setdefault(event.get("index"), []).append(signature)
        if etype == "message_delta":
            final_usage = event.get("usage")
            if isinstance(final_usage, dict):
                # Final deltas often contain only output tokens.
                usage = dict(usage or {})
                usage.update(final_usage)

    signatures = ["".join(parts) for parts in signature_parts.values()]

    print("事件序列:")
    print("  " + " -> ".join(events[:40]) + (" ..." if len(events) > 40 else ""))
    if first_message:
        message_id = first_message.get("id") or ""
        print(f"message.id={message_id!r} 前缀正确={message_id.startswith('msg_01')}")
        print(f"回显 model={first_message.get('model')!r}"
              + ("   （与请求一致）" if first_message.get("model") == model else "   （与请求不一致）"))
        print(f"usage={json.dumps(usage, ensure_ascii=False) if usage else None}")
        missing = [k for k in ("input_tokens", "output_tokens") if not usage or k not in usage]
        if missing:
            print(f"usage 缺字段: {missing}")

    if thinking:
        print()
        print("thinking 签名检查:")
        if not signatures:
            print("  没有收到 signature_delta.signature。")
        for sig in signatures:
            print(f"  signature={sig!r}")
            print(f"  判定: {classify_signature(sig)}")


def classify_signature(sig) -> str:
    if not sig:
        return "空签名（原始 Anthropic 不会这样）"
    try:
        raw = base64.b64decode(sig, validate=False)
    except (ValueError, TypeError):
        return "不是 base64"
    if raw.startswith(LEGACY_MARKER):
        return "kiro-rs 合成标记 v1（明文含 kiro-rs，早期版本）"
    if raw.startswith(KIROGO_PREFIX):
        return "kirogo 合成标记"
    marker = hashlib.sha512(b"synthetic thinking signature marker v2").digest()[:32]
    if raw.startswith(marker):
        return (
            f"kiro-rs 合成标记 v3（{len(raw)} 字节，带随机盐、高熵填充；"
            "形状对齐上游，长度/熵启发式看不出异常）"
        )
    if len(raw) < 16:
        return f"短签名 {len(raw)} 字节（官方签名为大块 opaque 数据）"
    return f"未识别的签名，{len(raw)} 字节（可能是上游签发）"


def main() -> None:
    parser = argparse.ArgumentParser(description="cctest 归因自证探针")
    parser.add_argument("--url", default="http://127.0.0.1:8990", help="服务根地址")
    parser.add_argument("--key", required=True, help="API key")
    parser.add_argument("--model", default="claude-opus-5-5", help="被测模型名")
    parser.add_argument("--thinking", action="store_true", help="额外测 thinking 签名结构")
    parser.add_argument(
        "--all", action="store_true", help="遍历 /v1/models 里的全部 Claude 模型采指纹"
    )
    args = parser.parse_args()

    root = api_root(args.url)
    if args.all:
        print(f"目标: {root}  批量模式")
        sweep(root, args.key)
        return

    print(f"目标: {root}  模型: {args.model}")
    integer_probes(root, args.key, args.model)
    structure_probe(root, args.key, args.model, args.thinking)


if __name__ == "__main__":
    main()
