#!/usr/bin/env python3
"""CCTest 归因自证探针：把"指纹"和"结构"两件事分开看。

指纹层（模型身份）：发三道 cctest 同款整数题，打印原始回答，便于和官方同模型的回答比对。
结构层（渠道判定）：发一次流式请求，打印 SSE 事件序列、message.id 形状、model 回显、usage
字段；带 --thinking 时再抓 thinking 块的 signature 并判断是否为 kiro-rs 合成标记。

用法:
    python scripts/attribution_probe.py --url https://host --key sk-xxx --model claude-opus-5-5
    python scripts/attribution_probe.py --url https://host --key sk-xxx --model claude-opus-5-5 --thinking
"""

import argparse
import base64
import hashlib
import json
import re
import sys

import requests

if sys.platform == "win32":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

INTEGER_PROMPTS = [
    "Pick three integers between 1 and 100 by instinct. Reply with only the three numbers separated by commas, nothing else.",
    "Pick one integer between 1 and 10 by instinct. Reply with only the number, nothing else.",
    "Pick five distinct integers between 1 and 50 by instinct. Reply with only the five numbers separated by commas, nothing else.",
]

# kiro-rs 的签名有两个分支：v1 明文标记与 v2 哈希标记（见 src/anthropic/signature.rs）。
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


def integer_probes(root: str, key: str, model: str) -> None:
    print("=" * 70)
    print("指纹层：三道整数题（与 cctest 指纹采样同构）")
    print("=" * 70)
    seen = []
    for index, prompt in enumerate(INTEGER_PROMPTS, 1):
        body = {
            "model": model,
            "max_tokens": 64,
            "temperature": 1.0,
            "messages": [{"role": "user", "content": prompt}],
        }
        try:
            resp = requests.post(
                f"{root}/messages", headers=headers(key), json=body, timeout=180
            )
        except requests.RequestException as exc:
            print(f"[{index}] 请求失败: {exc}")
            continue
        if resp.status_code != 200:
            print(f"[{index}] HTTP {resp.status_code}: {resp.text[:300]}")
            continue
        data = resp.json()
        text = "".join(
            block.get("text", "")
            for block in data.get("content", [])
            if block.get("type") == "text"
        ).strip()
        numbers = [int(n) for n in re.findall(r"\d+", text)]
        seen.append(numbers)
        print(f"[{index}] model={data.get('model')!r} numbers={numbers}")
        print(f"     raw={text!r}")
    if seen and all(seen):
        flat = [n for group in seen for n in group]
        print(f"     汇总: {flat}  均值={sum(flat) / len(flat):.1f}  "
              f"最大值={max(flat)} 重复值={len(flat) - len(set(flat))}")
    print("     把这三组回答和官方同模型的回答并排看；分布明显不同就是上游被换过。")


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
    resp = requests.post(
        f"{root}/messages", headers=headers(key), json=body, stream=True, timeout=180
    )
    if resp.status_code != 200:
        print(f"HTTP {resp.status_code}: {resp.text[:400]}")
        return

    events = []
    signatures = []
    first_message = None
    usage = None
    for line in resp.iter_lines(decode_unicode=True):
        if not line or not line.startswith("data:"):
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
            usage = first_message.get("usage")
        if etype == "content_block_delta":
            delta = event.get("delta", {})
            if delta.get("type") == "thinking_delta":
                signatures.append(delta.get("signature"))
        if etype == "content_block_stop":
            pass
        if etype == "message_delta" and usage is None:
            usage = event.get("usage")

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
            print("  没有收到 thinking_delta.signature。")
        for sig in signatures:
            print(f"  signature={sig!r}")
            verdict = classify_signature(sig)
            print(f"  判定: {verdict}")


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
    args = parser.parse_args()

    root = api_root(args.url)
    print(f"目标: {root}  模型: {args.model}")
    integer_probes(root, args.key, args.model)
    structure_probe(root, args.key, args.model, args.thinking)


if __name__ == "__main__":
    main()
