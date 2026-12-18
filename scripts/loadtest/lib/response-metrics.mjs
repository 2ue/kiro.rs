import { createHash } from "node:crypto";

export function fingerprint(value) {
  return value ? createHash("sha256").update(String(value)).digest("hex").slice(0, 12) : null;
}

// Observe complete SSE events even when UTF-8, event boundaries or JSON span TCP reads.
export function observeResponse(res, stream, started) {
  const sse = stream && res.statusCode === 200;
  let buffer = "", errorType = null, stop = false, malformed = false;
  let firstByte, firstText, firstThinking, lastDelta, tool = false;
  const gaps = [];
  function observe(frame, ms) {
    const data = frame.split(/\r?\n/).filter((s) => s.startsWith("data:")).map((s) => s.slice(5).trimStart()).join("\n");
    if (!data) return;
    let item;
    try { item = JSON.parse(data); } catch { malformed = true; return; }
    if (item?.type === "error" || item?.error) errorType = item?.error?.type || "unknown";
    if (item?.type === "message_stop") stop = true;
    if (item?.content_block?.type === "tool_use") tool = true;
    if (item?.type !== "content_block_delta") return;
    if (item.delta?.text) firstText ??= ms;
    if (item.delta?.thinking) firstThinking ??= ms;
    if (lastDelta != null) gaps.push(ms - lastDelta);
    lastDelta = ms;
  }
  res.setEncoding("utf8");
  res.on("data", (chunk) => {
    const ms = performance.now() - started;
    firstByte ??= ms;
    if (malformed) return;
    buffer += chunk;
    if (sse) {
      const frames = buffer.split(/\r?\n\r?\n/);
      buffer = frames.pop();
      for (const frame of frames) observe(frame, ms);
    }
    if (buffer.length > 1024 * 1024) { malformed = true; buffer = ""; }
  });
  return () => {
    let status = String(res.statusCode);
    if (sse) {
      if (malformed || buffer.trim()) status = "malformed_stream";
      else if (errorType) status = "stream_error";
      else if (!stop) status = "stream_cut";
    } else {
      let item;
      try { item = JSON.parse(buffer); } catch { malformed = true; }
      errorType = item?.error?.type || null;
      if (res.statusCode === 200 && (malformed || item?.type !== "message" || errorType)) status = "invalid_message";
      tool = item?.content?.some?.((block) => block?.type === "tool_use") ?? false;
    }
    return { status, errorType, firstByte, firstText, firstThinking, gaps, tool,
      requestHash: fingerprint(res.headers["request-id"] || res.headers["anthropic-request-id"]),
      errorHash: fingerprint(res.headers["x-error-id"]) };
  };
}

export function percentiles(values) {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b);
  const q = (p) => sorted.length ? Math.round(sorted[Math.ceil(p * sorted.length) - 1]) : null;
  return { n: sorted.length, p50: q(0.5), p95: q(0.95), p99: q(0.99) };
}

export function metrics(results) {
  return {
    totalMs: percentiles(results.map((r) => r.ms)),
    bodyTtfbMs: percentiles(results.map((r) => r.firstByte)),
    textMs: percentiles(results.map((r) => r.firstText)),
    thinkingMs: percentiles(results.map((r) => r.firstThinking)),
    deltaGapMs: percentiles(results.flatMap((r) => r.gaps || [])),
    toolCalls: results.filter((r) => r.tool).length,
    requestHash: results.find((r) => r.requestHash)?.requestHash ?? null,
    errorHash: results.find((r) => r.errorHash)?.errorHash ?? null,
  };
}
