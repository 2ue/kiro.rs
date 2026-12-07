#!/usr/bin/env node
import http from 'node:http';
import { resolve,sep } from 'node:path';
import { fileURLToPath } from 'node:url';
const runtimeRoot=resolve(fileURLToPath(new URL('../../runtime/',import.meta.url)));
export const ownedFixture=value=>typeof value==='string'&&resolve(value).startsWith(runtimeRoot+sep);
import { createHash } from 'node:crypto';
import { pathToFileURL } from 'node:url';

export const CASES = ['normal', 'stream', 'tools', 'failover', 'long_stream', 'disconnect'];
const TOKENS = new Set(['synthetic-a13-account-a', 'synthetic-a13-account-b']);
const digest = value => createHash('sha256').update(value).digest('hex');
const frame = (type, data) => `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`;
const json = (res, status, value) => {
  res.writeHead(status, { 'content-type': 'application/json' });
  res.end(JSON.stringify(value));
};

export function toolRound(body, fixtureDir) {
  const uses = [], results = [];
  for (const message of body.messages || []) {
    for (const block of Array.isArray(message.content) ? message.content : []) {
      if (message.role === 'assistant' && block.type === 'tool_use') uses.push(block);
      if (message.role === 'user' && block.type === 'tool_result') results.push(block);
    }
  }
  const ownUses = uses.filter(block => block.id.startsWith('toolu_a13_'));
  const ownResults = results.filter(block => block.tool_use_id?.startsWith('toolu_a13_'));
  for (const result of ownResults) {
    if (!ownUses.some(use => use.id === result.tool_use_id) || result.is_error) throw Error('tool_pairing');
    const text = JSON.stringify(result.content);
    const suffix = result.tool_use_id.endsWith('_1') ? 'ONE' : 'TWO';
    if (!text.includes(`A13_TOOL_${suffix}`)) throw Error('tool_result_content');
  }
  if (ownUses.length > 2 || new Set(ownUses.map(use => use.id)).size !== ownUses.length ||
      ownUses.some((use, index) => use.id !== `toolu_a13_read_${index + 1}` || use.name !== 'Read' ||
        use.input?.file_path !== `${fixtureDir}/tool-${index + 1}.txt`) ||
      ownUses.length !== ownResults.length || new Set(ownResults.map(r => r.tool_use_id)).size !== ownResults.length) {
    throw Error('tool_pairing');
  }
  if (ownResults.length >= 2) return { text: 'A13_TOOLS_DONE', pairs: 2 };
  const round = ownResults.length + 1;
  return { pairs: ownResults.length, tool: { type: 'tool_use', id: `toolu_a13_read_${round}`,
    name: 'Read', input: { file_path: `${fixtureDir}/tool-${round}.txt` } } };
}

export function createControlledServer() {
  let control = null, events = [];
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    if (url.pathname === '/__a13' && req.method === 'GET') return json(res, 200, { control, events });
    const chunks = [];
    let bodyBytes = 0;
    for await (const chunk of req) {
      chunks.push(chunk);
      bodyBytes += chunk.length;
      if (bodyBytes > 16 * 1024 * 1024) return json(res, 413, {});
    }
    let body;
    try { body = JSON.parse(Buffer.concat(chunks).toString() || '{}'); } catch { return json(res, 400, {}); }
    if (url.pathname === '/__a13' && req.method === 'POST') {
      if (!CASES.includes(body.case) || !/^a13-[a-f0-9]+$/.test(body.marker) ||
          !ownedFixture(body.fixtureDir)) return json(res, 400, {});
      control = { case: body.case, marker: body.marker, fixtureDir: body.fixtureDir };
      events = [];
      return json(res, 200, { armed: true });
    }
    if (url.pathname.endsWith('/messages/count_tokens')) return json(res, 200, { input_tokens: 1234 });
    if (url.pathname !== '/v1/messages' || !control) return json(res, 404, {});
    const rawToken = String(req.headers.authorization || req.headers['x-api-key'] || '').replace(/^Bearer /i, '');
    if (!TOKENS.has(rawToken)) return json(res, 401, { type: 'error', error: { type: 'authentication_error', message: 'Synthetic account required' } });
    const raw = JSON.stringify(body);
    if (!raw.includes(control.marker)) return json(res, 400, { type: 'error', error: { type: 'invalid_request_error', message: 'A13 marker missing' } });
    const entry = { index: events.length, case: control.case, account_hash: digest(rawToken),
      startedMs: Date.now(), inputSha256: digest(raw), model: body.model, requestedStream: !!body.stream,
      pairs: 0, emittedTextChunks: 0, completed: false, reset: false };
    events.push(entry);
    if (control.case === 'failover' && events.length === 1) {
      entry.status = 500;
      return json(res, 500, { type: 'error', error: { type: 'api_error', message: 'Synthetic first account failure' } });
    }
    let content = { text: `A13_${control.case.toUpperCase()}_DONE` };
    if (control.case === 'tools') {
      try { content = toolRound(body, control.fixtureDir); } catch (error) {
        entry.pairingError = error.message;
        return json(res, 400, { type: 'error', error: { type: 'invalid_request_error', message: 'Synthetic tool pairing failed' } });
      }
      entry.pairs = content.pairs;
      if (content.tool && !body.tools?.some(tool => tool.name === 'Read')) return json(res, 400, { type: 'error', error: { type: 'invalid_request_error', message: 'Read tool absent' } });
    }
    const usage = { input_tokens: 1234, output_tokens: 24, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
    const block = content.tool || { type: 'text', text: content.text };
    const stop = content.tool ? 'tool_use' : 'end_turn';
    const message = { id: `msg_a13_${entry.index}`, type: 'message', role: 'assistant', model: body.model,
      content: [block], usage, stop_reason: stop, stop_sequence: null };
    entry.status = 200;
    if (!body.stream) { entry.completed = true; entry.finishedMs = Date.now(); return json(res, 200, message); }
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    res.write(frame('message_start', { message: { ...message, content: [], stop_reason: null, usage: { ...usage, output_tokens: 0 } } }));
    res.write(frame('content_block_start', { index: 0, content_block: content.tool ? { ...block, input: {} } : { type: 'text', text: '' } }));
    let timer;
    res.once('close', () => { clearTimeout(timer); entry.closedMs = Date.now(); });
    if (content.tool) {
      res.write(frame('content_block_delta', { index: 0, delta: { type: 'input_json_delta', partial_json: JSON.stringify(block.input) } }));
      entry.toolId = block.id;
    } else {
      const count = control.case === 'long_stream' ? 35 : control.case === 'stream' ? 4 : 1;
      for (let i = 0; i < count; i++) {
        if (i) await new Promise(resolve => { timer = setTimeout(resolve, control.case === 'long_stream' ? 1000 : 80); });
        if (res.destroyed) return;
        const text = i + 1 === count ? content.text : `A13_PART_${i} `;
        res.write(frame('content_block_delta', { index: 0, delta: { type: 'text_delta', text } }));
        entry.emittedTextChunks++;
        if (control.case === 'disconnect') {
          entry.reset = true;
          entry.resetMs = Date.now();
          timer = setTimeout(() => res.socket?.destroy(), 250);
          return;
        }
      }
    }
    res.write(frame('content_block_stop', { index: 0 }));
    res.write(frame('message_delta', { delta: { stop_reason: stop, stop_sequence: null }, usage }));
    res.end(frame('message_stop', {}));
    entry.completed = true;
    entry.finishedMs = Date.now();
  });
  return server;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const port = Number(process.env.A13_MOCK_PORT || '39191');
  if (!Number.isInteger(port) || port < 1024 || port > 65535) throw Error('Invalid loopback port');
  createControlledServer().listen(port, '127.0.0.1', () => console.log(`A13 controlled upstream on 127.0.0.1:${port}`));
}
