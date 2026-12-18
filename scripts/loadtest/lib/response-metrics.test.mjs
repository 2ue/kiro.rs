import test from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { metrics, observeResponse, percentiles } from "./response-metrics.mjs";

function response(status, headers = {}) {
  const res = new PassThrough();
  res.statusCode = status;
  res.headers = headers;
  return res;
}

test("SSE metrics tolerate chunk boundaries and report thinking, text, terminal, and hashed IDs", () => {
  const res = response(200, { "request-id": "req_private_0123456789", "x-error-id": "err_private_9876543210" });
  const finish = observeResponse(res, true, performance.now());
  const payload = [
    'event: content_block_delta\ndata: {"type":"content_block_delta","delta":{"thinking":"hmm"}}\n\n',
    'event: content_block_delta\ndata: {"type":"content_block_delta","delta":{"text":"hello"}}\n\n',
    'event: message_stop\ndata: {"type":"message_stop"}\n\n',
  ].join("");
  const bytes = Buffer.from(payload);
  res.write(bytes.subarray(0, 73));
  res.write(bytes.subarray(73, 129));
  res.end(bytes.subarray(129));
  const result = finish();
  assert.equal(result.status, "200");
  assert.ok(result.firstThinking >= 0);
  assert.ok(result.firstText >= result.firstThinking);
  assert.equal(result.requestHash.length, 12);
  assert.equal(result.errorHash.length, 12);
  assert.doesNotMatch(JSON.stringify(result), /req_private|err_private/);
  assert.equal(metrics([{ ...result, ms: 12 }]).totalMs.p99, 12);
});

test("SSE error events in HTTP 200 are classified as application failures", () => {
  const res = response(200);
  const finish = observeResponse(res, true, 0);
  res.end('event: error\ndata: {"type":"error","error":{"type":"api_error"}}\n\n');
  const result = finish();
  assert.equal(result.status, "stream_error");
  assert.equal(result.errorType, "api_error");
});

test("malformed and unterminated SSE frames never count as successful responses", () => {
  const malformed = response(200);
  const finishMalformed = observeResponse(malformed, true, 0);
  malformed.end("event: content_block_delta\ndata: {broken\n\n");
  assert.equal(finishMalformed().status, "malformed_stream");

  const cut = response(200);
  const finishCut = observeResponse(cut, true, 0);
  cut.end('event: content_block_delta\ndata: {"type":"content_block_delta"}\n\n');
  assert.equal(finishCut().status, "stream_cut");
});

test("non-stream response must be a valid message envelope", () => {
  const res = response(200);
  const finish = observeResponse(res, false, 0);
  res.end('{"type":"message","content":[]}');
  assert.equal(finish().status, "200");
  assert.deepEqual(percentiles([]), { n: 0, p50: null, p95: null, p99: null });

  const invalid = response(200);
  const finishInvalid = observeResponse(invalid, false, 0);
  invalid.end('{"error":{"type":"api_error"}}');
  assert.equal(finishInvalid().status, "invalid_message");
});
