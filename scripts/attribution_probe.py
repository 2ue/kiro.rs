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
import http.client
import http.cookiejar
import io
import ipaddress
import json
import re
import socket
import sys
import threading
import unicodedata
import urllib.error
import urllib.parse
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


class ProbeError(RuntimeError):
    pass


def check_url_text(url):
    if any(ord(ch) < 32 or ord(ch) == 127 for ch in url) or url.startswith(" "):
        raise ProbeError("请求 URL 包含控制字符或前导空白")


def normalized_url(url):
    check_url_text(url)
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise ProbeError("请求 URL 必须包含 HTTP(S) 来源")
    # urllib unquotes the authority after parsing. Reject ambiguous separators
    # and use the same canonical ASCII authority for checks and actual sending.
    if "%" in parsed.netloc or parsed.username is not None or parsed.password is not None:
        raise ProbeError("请求 URL 来源不允许转义分隔符或用户信息")
    port = parsed.port
    if port is not None and not 1 <= port <= 65535:
        raise ProbeError("请求 URL 端口必须在 1..65535")
    hostname = parsed.hostname
    if "[" in parsed.netloc or "]" in parsed.netloc:
        if not re.fullmatch(r"\[[^\[\]]+\](?::[0-9]+)?", parsed.netloc):
            raise ProbeError("请求 URL 的 IP 字面量来源格式无效")
        # Preserve the literal category; IPvFuture must not become a DNS name.
        authority = f"[{ipaddress.IPv6Address(hostname)}]"
    else:
        if not hostname.isascii():
            labels = []
            for label in hostname.split("."):
                if not label.isascii():
                    ascii_label = label.encode("idna").decode("ascii")
                    restored = ascii_label.encode("ascii").decode("idna")
                    if unicodedata.normalize("NFC", restored).lower() != unicodedata.normalize("NFC", label).lower():
                        raise ProbeError("Unicode 主机名存在身份改变的 IDNA 映射，请使用明确的 ASCII A-label")
                    label = ascii_label
                labels.append(label)
            hostname = ".".join(labels)
        if not re.fullmatch(r"[A-Za-z0-9._-]+", hostname):
            raise ProbeError("请求 URL 主机名无效")
        authority = hostname
    if port is not None:
        authority += f":{port}"
    return urllib.parse.urlunsplit((
        parsed.scheme, authority,
        urllib.parse.quote(parsed.path, safe="/%:@!$&'()*+,;=-._~"),
        urllib.parse.quote(parsed.query, safe="%/?@!$&'()*+,;=:-._~"), "",
    ))


def url_origin(url):
    parsed = urllib.parse.urlsplit(normalized_url(url))
    port = parsed.port
    return parsed.scheme, parsed.hostname, port if port is not None else (443 if parsed.scheme == "https" else 80)


class ProbeRedirectHandler(urllib.request.HTTPRedirectHandler):
    def http_error_302(self, req, fp, code, msg, headers):
        check_url_text(headers.get("location", headers.get("uri", "")))
        return super().http_error_302(req, fp, code, msg, headers)

    http_error_301 = http_error_303 = http_error_307 = http_error_308 = http_error_302

    def redirect_request(self, req, fp, code, msg, hdrs, newurl):
        newurl = normalized_url(newurl)
        if url_origin(req.full_url) != url_origin(newurl):
            raise ProbeError("拒绝向不同来源重定向认证请求")
        # Preserve 307/308 across older urllib dispatch/method implementations.
        if req.get_method() in ("GET", "HEAD", "POST") and code in (307, 308):
            new_headers = {k: v for k, v in req.header_items() if k.lower() != "cookie"}
            return urllib.request.Request(newurl, data=req.data, headers=new_headers, method=req.get_method())
        return super().redirect_request(req, fp, code, msg, hdrs, newurl)


def api_root(url: str) -> str:
    try:
        parsed = urllib.parse.urlsplit(normalized_url(url))
    except ValueError as exc:
        raise ProbeError(f"请求 URL 无效: {exc}") from exc
    root = parsed.path.rstrip("/")
    for suffix in ("/messages", "/chat/completions", "/responses"):
        if root.endswith(suffix):
            root = root[: -len(suffix)]
            break
    if not root.endswith("/v1"):
        root += "/v1"
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, root, parsed.query, ""))


def api_endpoint(root: str, name: str) -> str:
    check_url_text(root)
    try:
        parsed = urllib.parse.urlsplit(root)
    except ValueError as exc:
        raise ProbeError(f"请求 URL 无效: {exc}") from exc
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, parsed.path + "/" + name, parsed.query, ""))


def headers(key: str) -> dict:
    return {
        "content-type": "application/json",
        "x-api-key": key,
        "authorization": f"Bearer {key}",
        "anthropic-version": "2023-06-01",
    }


def request(method: str, url: str, hdrs: dict, body: dict = None, timeout: int = 180):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    try:
        url = normalized_url(url)
        req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
        cookies = urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar())
        return urllib.request.build_opener(ProbeRedirectHandler(), cookies).open(req, timeout=timeout)
    except urllib.error.HTTPError as exc:
        return exc
    except (OSError, http.client.HTTPException, ValueError) as exc:
        raise ProbeError(f"请求失败: {exc}") from exc


def read_text(resp):
    try:
        with resp:
            return resp.read().decode("utf-8", "replace")
    except (OSError, http.client.HTTPException) as exc:
        raise ProbeError(f"读取响应失败: {exc}") from exc


def read_json(resp):
    raw = read_text(resp)
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        return None


def list_models(root: str, key: str) -> list:
    resp = request("GET", api_endpoint(root, "models"), headers(key), timeout=60)
    status = getattr(resp, "status", getattr(resp, "code", 0))
    if status != 200:
        detail = read_text(resp)[:200]
        raise ProbeError(f"模型清单读取失败: HTTP {status}: {detail}")
    payload = read_json(resp)
    if payload is None:
        raise ProbeError("模型清单读取失败: HTTP 200 响应不是 JSON")
    entries = payload.get("data") if isinstance(payload, dict) else payload
    if not isinstance(entries, list):
        raise ProbeError("模型清单读取失败: HTTP 200 响应缺少模型数组")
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
    resp = request("POST", api_endpoint(root, "messages"), headers(key), body, timeout)
    status = getattr(resp, "status", getattr(resp, "code", 0))
    if status != 200:
        return status, read_text(resp)[:200]
    data = read_json(resp)
    if not isinstance(data, dict) or not isinstance(data.get("content"), list):
        raise ProbeError("HTTP 200 响应缺少 content 数组")
    if any(not isinstance(block, dict) for block in data["content"]):
        raise ProbeError("HTTP 200 响应包含无效 content 块")
    if any(block.get("type") == "text" and not isinstance(block.get("text"), str)
           for block in data["content"]):
        raise ProbeError("HTTP 200 响应包含无效 text 字段")
    echoed_model = data.get("model")
    print(f"[{model}] 回显 model={echoed_model!r} 与请求一致={echoed_model == model}")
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
        try:
            status, text = ask_text(root, key, model, prompt)
        except ProbeError as exc:
            print(f"[{index}] {exc}")
            continue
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
            try:
                status, text = ask_text(root, key, model, prompt)
            except ProbeError as exc:
                print(f"[{model}] {exc}")
                continue
            if status != 200:
                print(f"[{model}] HTTP {status}: {text}")
                continue
            found = [int(n) for n in re.findall(r"\d+", text)]
            replies.append(found)
            flat.extend(found)
        mean = f"{sum(flat) / len(flat):.1f}" if flat else "-"
        shown = "; ".join(str(group) for group in replies) if replies else "<全部失败>"
        print(f"| {model} | {shown} | {mean} | |")
    print()
    print("最后一列留给官方同模型的回答：拿同一组题问官方 API，分布明显不同才说明被换过。")


def sse_data(resp):
    parts = []
    # SSE permits CR, LF and CRLF, including across response read boundaries.
    for raw in io.TextIOWrapper(resp, encoding="utf-8", errors="replace", newline=None):
        line = raw.rstrip("\r\n")
        if not line:
            if parts:
                yield "\n".join(parts)
                parts = []
            continue
        field, _, value = line.partition(":")
        if field == "data":
            parts.append(value[1:] if value.startswith(" ") else value)
    if resp.length not in (None, 0):
        raise http.client.IncompleteRead(b"", resp.length)
    if parts:
        yield "\n".join(parts)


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
        body["max_tokens"] = 1056
    try:
        resp = request("POST", api_endpoint(root, "messages"), headers(key), body)
    except ProbeError as exc:
        print(exc)
        return
    status = getattr(resp, "status", getattr(resp, "code", 0))
    if status != 200:
        print(f"HTTP {status}: {read_text(resp)[:400]}")
        return
    if resp.headers.get("Content-Type", "").split(";", 1)[0].strip().lower() != "text/event-stream":
        resp.close()
        print("HTTP 200 响应不是 SSE（text/event-stream）")
        return

    events = []
    signature_parts = {}
    first_message = None
    usage = None
    warnings = []
    stream_errors = []
    terminal = False
    trailing_event_warned = False
    drain_timer = None
    drain_expired = threading.Event()
    try:
        with resp:
            for payload in sse_data(resp):
                if terminal:
                    if not trailing_event_warned:
                        warnings.append("[DONE] 后存在额外 data，已忽略其业务内容")
                        trailing_event_warned = True
                    continue
                if payload.strip() == "[DONE]":
                    events.append("[DONE]")
                    terminal = True
                    # A peer can keep a close-delimited response alive forever.
                    # Bound only post-terminal draining, while leaving all body
                    # and token budgets unchanged.
                    if resp.fp is not None:
                        drain_socket = resp.fp.raw._sock
                        def expire_drain():
                            drain_expired.set()
                            try:
                                drain_socket.shutdown(socket.SHUT_RDWR)
                            except OSError:
                                pass
                        drain_timer = threading.Timer(2.0, expire_drain)
                        drain_timer.daemon = True
                        drain_timer.start()
                    continue
                try:
                    event = json.loads(payload)
                except json.JSONDecodeError:
                    warnings.append("SSE data 不是 JSON")
                    continue
                if not isinstance(event, dict):
                    warnings.append("SSE 事件不是对象")
                    continue
                etype = event.get("type", "?")
                events.append(str(etype))
                if etype == "error":
                    stream_errors.append(event.get("error"))
                if etype == "message_start":
                    message = event.get("message")
                    if not isinstance(message, dict):
                        warnings.append("message_start.message 不是对象")
                        continue
                    first_message = message
                    initial_usage = first_message.get("usage")
                    if isinstance(initial_usage, dict):
                        usage = dict(initial_usage)
                if etype == "content_block_delta":
                    delta = event.get("delta")
                    if not isinstance(delta, dict):
                        warnings.append("content_block_delta.delta 不是对象")
                        continue
                    if delta.get("type") == "signature_delta":
                        signature = delta.get("signature")
                        index = event.get("index")
                        if type(index) is not int or index < 0 or not isinstance(signature, str):
                            warnings.append("signature_delta 缺少有效 index/signature")
                            continue
                        # A signature can span deltas; keep each block independent.
                        signature_parts.setdefault(index, []).append(signature)
                if etype == "message_delta":
                    final_usage = event.get("usage")
                    if isinstance(final_usage, dict):
                        # Final deltas often contain only output tokens.
                        usage = dict(usage or {})
                        usage.update(final_usage)
    except (OSError, http.client.HTTPException) as exc:
        warnings.append(f"流读取失败: {exc}")
    finally:
        if drain_timer is not None:
            drain_timer.cancel()
    if drain_expired.is_set():
        warnings.append("终止后 HTTP 排空超过 2 秒，未确认传输完整性")

    signatures = ["".join(parts) for parts in signature_parts.values()]

    print("事件序列:")
    print("  " + " -> ".join(events[:40]) + (" ..." if len(events) > 40 else ""))
    if first_message:
        message_id = first_message.get("id") or ""
        prefix_correct = isinstance(message_id, str) and message_id.startswith("msg_01")
        print(f"message.id={message_id!r} 前缀正确={prefix_correct}")
        print(f"回显 model={first_message.get('model')!r}"
              + ("   （与请求一致）" if first_message.get("model") == model else "   （与请求不一致）"))
    print(f"usage={json.dumps(usage, ensure_ascii=False) if usage is not None else None}")
    missing = [k for k in ("input_tokens", "output_tokens") if not usage or k not in usage]
    if missing:
        print(f"usage 缺字段: {missing}")
    if "message_stop" not in events and "[DONE]" not in events:
        warnings.append("流未包含 message_stop/[DONE]，不能视为完整响应")
    for error in stream_errors:
        print(f"流式错误: {json.dumps(error, ensure_ascii=False)}")
    for warning in warnings:
        print(f"格式/读取警告: {warning}")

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
        raw = base64.b64decode(sig, validate=True)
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
    try:
        main()
    except ProbeError as exc:
        print(exc, file=sys.stderr)
        raise SystemExit(1)
