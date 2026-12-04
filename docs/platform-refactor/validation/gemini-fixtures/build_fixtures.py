#!/usr/bin/env python3
"""Generate controlled synthetic Gemini contract fixtures; never contact upstream."""
from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parent
FIXTURES = ROOT / "fixtures" / "gemini"
PROVENANCE = {
    "source": "synthetic",
    "real_upstream_recording": False,
    "generator": "build_fixtures.py",
    "contract": ["07-Gemini协议规则.md", "08-平台维度.md"],
    "purpose": "受控协议输入；不代表 Google 实际录制或真实账号验收",
    "contains_real_credentials_or_personal_data": False,
}
CASES: list[dict] = []


def dump(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")


def compact(value: object) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def usage(p=20, c=0, t=0, o=4, h=0, details=False) -> dict:
    value = {"promptTokenCount": p, "candidatesTokenCount": o, "totalTokenCount": p + t + o + h}
    if c:
        value["cachedContentTokenCount"] = c
    if t:
        value["toolUsePromptTokenCount"] = t
    if h:
        value["thoughtsTokenCount"] = h
    if details:
        value.update({
            "promptTokensDetails": [{"modality": "TEXT", "tokenCount": p - 6}, {"modality": "IMAGE", "tokenCount": 6}],
            "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": c}],
            "candidatesTokensDetails": [{"modality": "TEXT", "tokenCount": o}],
            "toolUsePromptTokensDetails": [{"modality": "TEXT", "tokenCount": t}],
            "serviceTier": "standard",
            "syntheticOpaqueMetadata": {"keep": True},
        })
    return value


def response(parts=None, finish=None, u=None, index=0, **extra) -> dict:
    candidate = {"content": {"role": "model", "parts": parts or []}, "index": index}
    if finish is not None:
        candidate["finishReason"] = finish
    value = {"candidates": [candidate], "modelVersion": "gemini-synthetic-v1", "responseId": "synthetic-response"}
    if u is not None:
        value["usageMetadata"] = u
    value.update(extra)
    return value


def read_usage(value: dict | None) -> dict | None:
    if not isinstance(value, dict):
        return None
    p, c, t, o, h = (max(0, value.get(key, 0)) for key in (
        "promptTokenCount", "cachedContentTokenCount", "toolUsePromptTokenCount", "candidatesTokenCount", "thoughtsTokenCount"))
    return {
        "input_tokens": max(p - c, 0) + t,
        "cache_read_input_tokens": c,
        "cache_creation_input_tokens": 0,
        "cache_creation_5m_input_tokens": 0,
        "cache_creation_1h_input_tokens": 0,
        "output_tokens": o + h,
        "total_input_tokens": max(p - c, 0) + t + c,
    }


def semantics(value: object) -> dict:
    if not isinstance(value, dict):
        return {"first_output": False, "terminal": False, "error": False, "commits_pre_output": False, "stop_reason": None}
    candidates = value.get("candidates", [])
    reasons = [c.get("finishReason") for c in candidates if isinstance(c.get("finishReason"), str) and c["finishReason"]]
    block = value.get("promptFeedback", {}).get("blockReason")
    stop = next(iter(reasons), block if isinstance(block, str) and block else None)
    first = stop is not None or any(
        (isinstance(p.get("text"), str) and p["text"] != "") or any(k in p and p[k] is not None for k in (
            "functionCall", "executableCode", "codeExecutionResult", "inlineData", "fileData"))
        for c in candidates for p in c.get("content", {}).get("parts", []))
    return {"first_output": first, "terminal": stop is not None, "error": isinstance(value.get("error"), dict), "commits_pre_output": first, "stop_reason": stop}


def add_stream(name: str, events: list[object], coverage: list[str], final_transport="clean_eof", extra=None) -> None:
    folder = FIXTURES / "stream" / name
    folder.mkdir(parents=True, exist_ok=True)
    raw = b"".join((": synthetic keepalive\n\n" if e == ":comment" else "data: [DONE]\n\n" if e == "[DONE]" else "data: " + compact(e) + "\n\n").encode() for e in events)
    (folder / "response.sse").write_bytes(raw)
    dump(folder / "headers.json", {"status": 200, "headers": {"content-type": "text/event-stream", "x-request-id": "synthetic-upstream"}})
    dump(folder / "events.json", events)
    seen_terminal = False
    committed = False
    expected = []
    for i, event in enumerate(events):
        info = semantics(event)
        seen_terminal |= info["terminal"]
        u = event.get("usageMetadata") if isinstance(event, dict) else None
        mode = None
        if isinstance(u, dict):
            mode = "after_commit_reuse" if committed else "commit" if seen_terminal else "preview"
            committed |= mode == "commit"
        expected.append({"index": i, **info, "usage_action": mode, "generic_usage": read_usage(u)})
    meta = {"provenance": PROVENANCE, "id": name, "coverage": coverage, "expected": expected, "transport_end": final_transport, "expected_commit_count": sum(e["usage_action"] == "commit" for e in expected), "estimate_output_tokens": "G4 Rust common::tokens::count_tokens；此包不伪造其计数结果"}
    if extra:
        meta.update(extra)
    dump(folder / "expectation.json", meta)
    # Boundary schedule reconstructs bytes exactly, splitting UTF-8 and SSE delimiters.
    widths = [1, 2, 7, 3, 11, 5]
    chunks, pos, i = [], 0, 0
    while pos < len(raw):
        n = min(widths[i % len(widths)], len(raw) - pos)
        chunks.append({"offset": pos, "length": n})
        pos += n
        i += 1
    dump(folder / "chunk-schedule.json", {"source": "synthetic", "chunks": chunks, "total_bytes": len(raw)})
    CASES.append({"id": name, "kind": "stream", "path": str(folder.relative_to(ROOT)), "coverage": coverage})


def add_non_stream(name, body, coverage, status=200, content_type="application/json", valid=True) -> None:
    folder = FIXTURES / "non_stream" / name
    dump(folder / "body.json", body)
    dump(folder / "headers.json", {"status": status, "headers": {"content-type": content_type}})
    dump(folder / "expectation.json", {"provenance": PROVENANCE, "id": name, "coverage": coverage, "valid_non_stream_success": valid, "semantics": semantics(body), "generic_usage": read_usage(body.get("usageMetadata")) if isinstance(body, dict) else None, "usage_action": "commit" if valid and isinstance(body, dict) and isinstance(body.get("usageMetadata"), dict) else None})
    CASES.append({"id": name, "kind": "non_stream", "path": str(folder.relative_to(ROOT)), "coverage": coverage})


def add_error(name, status, message, google_status, expected, retryable, row, details=None, headers=None, side_effect=None, retry_seconds=None, config=None):
    folder = FIXTURES / "errors" / name
    body = {"error": {"code": status, "message": message, "status": google_status}}
    if details:
        body["error"]["details"] = details
    dump(folder / "body.json", body)
    dump(folder / "headers.json", {"status": status, "headers": {"content-type": "application/json", **(headers or {})}})
    dump(folder / "expectation.json", {"provenance": PROVENANCE, "id": name, "coverage": [f"07§8.1 row {row}"], "classifier_config": config or {}, "expected_class": expected, "retryable": retryable, "side_effect": side_effect or "none", "retry_delay_seconds": retry_seconds})
    CASES.append({"id": name, "kind": "error", "path": str(folder.relative_to(ROOT)), "coverage": [f"07§8.1 row {row}"]})


def main():
    add_stream("text", [response([], u=usage(o=0)), response([{"text": "合成你好"}]), response([{"text": "，世界"}], "STOP", usage(p=24, o=7))], ["07§13 text", "07§6.4 preview then commit", "UTF-8 chunk boundaries"])
    add_stream("function_call", [response([{"functionCall": {"name": "synthetic_weather", "args": {"city": "fixture-city"}}, "thoughtSignature": "c3ludGhldGlj"}]), response([], "STOP", usage(p=28, t=3, o=2))], ["07§13 function call", "functionCall first output", "thoughtSignature preservation"])
    add_stream("thinking", [response([{"text": "", "thoughtSignature": "c3ludGhldGlj"}]), response([{"text": "合成推理", "thought": True}]), response([{"text": "合成结论"}]), response([], "STOP", usage(p=30, o=4, h=9))], ["07§13 thinking", "signature-only not first output", "thought text first output", "H included output"])
    multi = response([{"text": "候选零"}], index=0)
    multi["candidates"].append({"index": 1, "content": {"role": "model", "parts": [{"text": "候选一"}]}})
    multi_end = response([], "STOP", usage(p=20, o=8))
    multi_end["candidates"].append({"index": 1, "finishReason": "MAX_TOKENS", "content": {"role": "model", "parts": []}})
    add_stream("multi_candidate", [multi, multi_end], ["07§13 multi candidate", "all candidate parts", "first finish reason"])
    blocked = {"promptFeedback": {"blockReason": "SAFETY", "safetyRatings": [{"category": "HARM_CATEGORY_DANGEROUS_CONTENT", "probability": "HIGH"}]}, "usageMetadata": usage(p=12, o=0), "responseId": "synthetic-block"}
    add_stream("safety_block", [blocked], ["07§13 safety", "blockReason terminal and first output"])
    add_stream("max_tokens", [response([{"text": "预算耗尽"}], "MAX_TOKENS", usage(p=15, o=8))], ["07§13 MAX_TOKENS"])
    add_stream("usage_details", [response([{"text": "详情"}], "STOP", usage(p=100, c=40, t=6, o=12, h=8, details=True))], ["08§3.2 read", "08§3.3 four detail arrays", "T/H/serviceTier"])
    add_stream("usage_after_terminal", [response([{"text": "完成"}], "STOP"), {"usageMetadata": usage(p=22, o=5)}, {"usageMetadata": usage(p=999, o=777)}], ["07§6.4 terminal without usage then commit", "after commit reuse"], extra={"reported_target_for_commit_test": {"input_tokens": 11, "cache_read_input_tokens": 7, "output_tokens": 9}, "expected_reported_reuse_indices": [1, 2]})
    add_stream("preview_commit_repeated", [{"usageMetadata": usage(p=10, o=0)}, response([{"text": "开始"}], u=usage(p=12, o=1)), response([], "STOP", usage(p=14, o=3)), {"usageMetadata": usage(p=333, o=444)}], ["07§6.4 multiple previews commit once", "after commit no state update"])
    error = {"error": {"code": 503, "message": "synthetic upstream overload detail", "status": "UNAVAILABLE"}}
    add_stream("pre_output_error", [{"usageMetadata": usage(p=10, o=0)}, error], ["07§6.2 error before output failover"], extra={"expected_failover": True, "downstream_attempt_events_visible": False})
    add_stream("post_output_error", [response([{"text": "已输出"}]), error], ["07§6.2 error after output no failover", "07§8.3 masked final object"], extra={"expected_failover": False, "expected_masked_final_status": "UNAVAILABLE", "expected_masked_final_code": 503, "must_not_expose": ["synthetic upstream overload detail"]})
    add_stream("pre_output_disconnect", [{"usageMetadata": usage(p=10, o=0)}], ["07§6.2 disconnect before first output"], final_transport="disconnect", extra={"expected_failover": True})
    add_stream("pre_output_timeout", [{"usageMetadata": usage(p=10, o=0)}], ["07§6.2 first output timeout"], final_transport="first_output_timeout", extra={"expected_failover": True, "mock_schedule_ms": [0, 2500], "configured_first_output_timeout_ms": 1000})
    add_stream("non_text_outputs", [response([{key: value}]) for key, value in [
        ("executableCode", {"language": "PYTHON", "code": "1+1"}),
        ("codeExecutionResult", {"outcome": "OUTCOME_OK", "output": "2"}),
        ("inlineData", {"mimeType": "image/png", "data": "AA=="}),
        ("fileData", {"mimeType": "text/plain", "fileUri": "gs://synthetic-fixture/file"}),
    ]] + [response([], "STOP", usage())], ["07§6.1 all non-text first output keys"])
    add_stream("keepalive_done", [":comment", response([{"text": "保持"}]), "[DONE]", response([], "STOP", usage())], ["07§6.1 DONE neutral", "07§6.2 SSE comment keepalive"])
    add_stream("model_version_capture_and_fill", [{"candidates": [{"content": {"parts": [{"text": "先无模型"}]}}]}, response([{"text": "首次模型"}]), {"modelVersion": "gemini-synthetic-other", "candidates": [{"finishReason": "STOP"}], "usageMetadata": usage()}], ["07§6.5 fill missing modelVersion", "capture first declared upstream model"], extra={"return_request_model": "synthetic-requested-alias", "expected_upstream_response_model": "gemini-synthetic-v1", "expected_each_object_model_version": "synthetic-requested-alias"})
    for name, body in [
        ("text", response([{"text": "合成完整响应"}], "STOP", usage())),
        ("function_call", response([{"functionCall": {"name": "synthetic_weather", "args": {"city": "fixture-city"}}}], "STOP", usage(t=3, o=2))),
        ("thinking", response([{"text": "合成推理", "thought": True}, {"text": "答案", "thoughtSignature": "c3ludGhldGlj"}], "STOP", usage(o=5, h=11))),
        ("multi_candidate", multi_end),
        ("safety_block", blocked),
        ("max_tokens", response([{"text": "合成预算终点"}], "MAX_TOKENS", usage(o=8))),
        ("usage_details", response([{"text": "详情"}], "STOP", usage(p=100, c=40, t=6, o=12, h=8, details=True))),
        ("missing_usage", response([{"text": "需要估算"}], "STOP")),
        ("zero_usage", response([{"text": "零用量需修复"}], "STOP", usage(p=0, o=0))),
    ]:
        add_non_stream(name, body, [f"07§13 {name}", "07§7 non-stream"])
    for name, body, mime in [("invalid_array", [], "application/json"), ("invalid_envelope", {"unexpected": True}, "application/json"), ("invalid_mime", response([], "STOP", usage()), "text/plain")]:
        add_non_stream(name, body, ["07§7 strict success validation"], content_type=mime, valid=False)
    add_non_stream("success_error_envelope", error, ["07§8.1 success_body_is_error"], valid=False)
    error_info = lambda reason: [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": reason, "domain": "synthetic.example"}]
    add_error("resource_cached_content", 403, "cachedContents/synthetic missing; API key not valid", "PERMISSION_DENIED", "bad_request", False, 1)
    add_error("resource_file", 404, "files/synthetic not found", "NOT_FOUND", "bad_request", False, 1)
    add_error("parameter", 400, "contents is required", "INVALID_ARGUMENT", "bad_request", False, 10)
    add_error("key_invalid", 400, "synthetic invalid credential", "INVALID_ARGUMENT", "auth_error", True, 2, error_info("API_KEY_INVALID"), side_effect="auto_disable_auth_error")
    add_error("key_invalid_text", 400, "API key not valid", "INVALID_ARGUMENT", "auth_error", True, 2, side_effect="auto_disable_auth_error")
    add_error("security_lock", 403, "synthetic key leaked and suspended", "PERMISSION_DENIED", "security_lock", True, 3, side_effect="auto_disable_security_lock")
    add_error("forbidden", 403, "synthetic permission denied", "PERMISSION_DENIED", "auth_error", True, 4, side_effect="auto_disable_auth_error")
    add_error("payment", 402, "synthetic payment required", "UNKNOWN", "quota_exhausted", True, 5, side_effect="auto_disable_quota_exhausted")
    add_error("billing_quota", 429, "synthetic billing credit exhausted", "RESOURCE_EXHAUSTED", "quota_exhausted", True, 5, side_effect="auto_disable_quota_exhausted")
    retry_info = [{"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "2.500s"}]
    add_error("rate_limit_details", 429, "synthetic temporary limit", "RESOURCE_EXHAUSTED", "rate_limit", True, 6, retry_info, {"retry-after": "9"}, "cooldown_and_transient_failure", 2.5)
    add_error("rate_limit_header", 429, "synthetic temporary limit", "RESOURCE_EXHAUSTED", "rate_limit", True, 6, headers={"retry-after": "7"}, side_effect="cooldown_and_transient_failure", retry_seconds=7)
    add_error("rate_limit_fallback", 429, "synthetic temporary limit", "RESOURCE_EXHAUSTED", "rate_limit", True, 6, side_effect="cooldown_and_transient_failure", retry_seconds=11, config={"rateLimitCooldownSecs": 11})
    add_error("channel_disabled", 400, "synthetic channel disabled", "FAILED_PRECONDITION", "channel_disabled", True, 7, side_effect="auto_disable_channel_disabled")
    add_error("model_missing", 404, "models/synthetic-model is not found", "NOT_FOUND", "model_unavailable", True, 8, side_effect="model_unavailable_cooldown")
    add_error("context_full", 400, "input token count exceeds the maximum number of tokens", "INVALID_ARGUMENT", "bad_request", False, 9)
    for code in (500, 503, 504, 499, 408):
        add_error(f"server_{code}", code, "synthetic transient failure", "UNAVAILABLE", "server_error", True, 11, side_effect="transient_failure")
    add_error("bare_404_no_retry", 404, "synthetic missing endpoint", "NOT_FOUND", "upstream_error", False, 12, config={"retryStatusCodes": []})
    add_error("bare_404_retry", 404, "synthetic missing endpoint", "NOT_FOUND", "upstream_error", True, 12, config={"retryStatusCodes": [404]})
    add_error("other_401", 401, "synthetic unexpected unauthorized", "UNAUTHENTICATED", "upstream_error", False, 12)
    vectors = [
        {"id": "details_and_thinking", "original": usage(p=100, c=40, t=6, o=12, h=8, details=True), "reported": {"input_tokens": 30, "cache_read_input_tokens": 70, "output_tokens": 25}, "expected": {"promptTokenCount": 94, "cachedContentTokenCount": 70, "toolUsePromptTokenCount": 6, "thoughtsTokenCount": 10, "candidatesTokenCount": 15, "totalTokenCount": 125}},
        {"id": "tool_clamp", "original": usage(p=20, t=9, o=2), "reported": {"input_tokens": 3, "cache_read_input_tokens": 4, "output_tokens": 7}, "expected": {"promptTokenCount": 4, "cachedContentTokenCount": 4, "toolUsePromptTokenCount": 3, "candidatesTokenCount": 7, "totalTokenCount": 14}, "absent": ["thoughtsTokenCount"]},
        {"id": "absent_optional", "original": usage(p=10, o=5), "reported": {"input_tokens": 20, "cache_read_input_tokens": 0, "output_tokens": 7}, "expected": {"promptTokenCount": 20, "candidatesTokenCount": 7, "totalTokenCount": 27}, "absent": ["cachedContentTokenCount", "toolUsePromptTokenCount", "thoughtsTokenCount"]},
        {"id": "read_added", "original": usage(p=10, o=5), "reported": {"input_tokens": 20, "cache_read_input_tokens": 8, "output_tokens": 7}, "expected": {"promptTokenCount": 28, "cachedContentTokenCount": 8, "candidatesTokenCount": 7, "totalTokenCount": 35}},
        {"id": "creation_defensive_merge", "original": usage(p=10, o=5), "reported": {"input_tokens": 20, "cache_read_input_tokens": 8, "output_tokens": 7, "cache_creation_input_tokens": 4}, "expected": {"promptTokenCount": 32, "cachedContentTokenCount": 8, "candidatesTokenCount": 7, "totalTokenCount": 39}},
        {"id": "details_rounding", "original": {"promptTokenCount": 3, "candidatesTokenCount": 0, "promptTokensDetails": [{"modality": m, "tokenCount": 1} for m in ("TEXT", "IMAGE", "AUDIO")]}, "reported": {"input_tokens": 10, "cache_read_input_tokens": 0, "output_tokens": 4}, "expected_prompt_details": [3, 3, 4]},
        {"id": "details_rounding_deficit", "original": {"promptTokenCount": 2, "candidatesTokenCount": 0, "promptTokensDetails": [{"modality": m, "tokenCount": n} for m, n in (("TEXT", 1), ("IMAGE", 1), ("AUDIO", 0))]}, "reported": {"input_tokens": 1, "cache_read_input_tokens": 0, "output_tokens": 1}, "expected_prompt_details": [1, 0, 0]},
        {"id": "zero_original_detail_denominator", "original": {"promptTokenCount": 0, "candidatesTokenCount": 0, "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 0}]}, "reported": {"input_tokens": 7, "cache_read_input_tokens": 0, "output_tokens": 2}, "expected_prompt_details": [0]},
        {"id": "existing_cached_zero", "original": {"promptTokenCount": 10, "cachedContentTokenCount": 4, "candidatesTokenCount": 2}, "reported": {"input_tokens": 10, "cache_read_input_tokens": 0, "output_tokens": 2}, "expected": {"cachedContentTokenCount": 0, "promptTokenCount": 10, "candidatesTokenCount": 2, "totalTokenCount": 12}},
    ]
    dump(FIXTURES / "usage" / "roundtrip-vectors.json", {"provenance": PROVENANCE, "vectors": vectors})
    dump(FIXTURES / "usage" / "read-vectors.json", {"provenance": PROVENANCE, "vectors": [
        {"id": "P_less_than_C", "value": {"promptTokenCount": 3, "cachedContentTokenCount": 10}, "expected": {"input_tokens": 0, "cache_read_input_tokens": 10, "output_tokens": 0}},
        {"id": "tool_and_thinking", "value": usage(p=100, c=40, t=6, o=12, h=8), "expected": {"input_tokens": 66, "cache_read_input_tokens": 40, "output_tokens": 20}},
        {"id": "missing_fields", "value": {}, "expected": {"input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 0}},
    ]})
    matrix = [{"strategy": s, "wire": wire, "projection": projection, "assertions": ["cacheCreation=0", "cacheCreation5m=0", "cacheCreation1h=0", "read/write roundtrip", "final input/output/read bounds", "cost floor only input/read", "creation frequency unchanged"]} for s in ("current_high_cache", "bounded_high_cache", "prefix_tool", "prefix_tool_plus", "stable_segment_cache", "no_cache") for wire in ("stream", "non_stream") for projection in ("shaped", "passthrough")]
    dump(FIXTURES / "usage" / "strategy-matrix.json", {"provenance": PROVENANCE, "status": "planned_test_cases_not_executed", "cases": matrix})
    dump(FIXTURES / "index.json", {"provenance": PROVENANCE, "cases": CASES, "real_recording_gate": "pending_at_least_two_user_provided_accounts", "sdk_and_cli_gate": "not_run"})
    files = {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(FIXTURES.rglob("*")) if p.is_file()}
    dump(ROOT / "fixture-manifest.json", {"provenance": PROVENANCE, "cases": len(CASES), "files": files})
    print(json.dumps({"synthetic_cases": len(CASES), "files": len(files), "strategy_matrix_cases": len(matrix), "real_upstream_calls": 0}, ensure_ascii=False))


if __name__ == "__main__":
    main()
