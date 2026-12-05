export function mixedMarker(body) {
  const text = JSON.stringify(body);
  return text.match(/B2_[a-zA-Z0-9_-]+/)?.[0];
}

export function createMixedPlatformMock() {
  const state = { holdPlatforms: [], headerDelayMs: 150, arrivals: [], active: { claude: 0, gemini: 0 } };
  const held = new Set();
  const json = (res, data) => {
    res.writeHead(200, { 'content-type': 'application/json', 'x-mock-upstream': 'mixed-platform-isolation' });
    res.end(JSON.stringify(data));
  };
  const snapshot = () => ({ ...state, active: { ...state.active }, arrivals: [...state.arrivals], held: held.size });
  const patch = (value) => {
    if (value.holdPlatforms && (!Array.isArray(value.holdPlatforms) || value.holdPlatforms.some((p) => !['claude', 'gemini'].includes(p)))) throw new Error('invalid mixed hold platform');
    if (value.headerDelayMs !== undefined && (!Number.isFinite(value.headerDelayMs) || value.headerDelayMs < 0 || value.headerDelayMs > 1000)) throw new Error('mixed response delay outside 0..1000ms');
    if (value.holdPlatforms) state.holdPlatforms = [...value.holdPlatforms];
    if (value.headerDelayMs !== undefined) state.headerDelayMs = value.headerDelayMs;
    if (value.release) for (const release of [...held]) release();
    if (value.reset) {
      if (held.size || Object.values(state.active).some(Boolean)) throw new Error('cannot reset active mixed requests');
      state.arrivals = [];
    }
    return snapshot();
  };
  async function respond(req, res, body, platform, model) {
    const marker = mixedMarker(body);
    if (!marker) throw new Error('mixed request requires B2 marker');
    const arrival = { marker, platform, arrivedAtMs: Date.now(), outcome: 'active' };
    state.arrivals.push(arrival);
    state.active[platform] += 1;
    res.once('close', () => { state.active[platform] -= 1; if (arrival.outcome === 'active') arrival.outcome = 'client_closed'; });
    if (state.holdPlatforms.includes(platform)) {
      await new Promise((resolve) => {
        const release = () => { held.delete(release); res.off('close', release); resolve(); };
        held.add(release);
        res.once('close', release);
      });
    }
    if (res.destroyed) return;
    await new Promise((resolve) => setTimeout(resolve, state.headerDelayMs));
    if (res.destroyed) return;
    arrival.outcome = 'completed';
    arrival.respondedAtMs = Date.now();
    json(res, platform === 'gemini' ? {
      candidates: [{ content: { role: 'model', parts: [{ text: 'B2 mock response' }] }, finishReason: 'STOP', index: 0 }],
      usageMetadata: { promptTokenCount: 30, cachedContentTokenCount: 10, candidatesTokenCount: 4, thoughtsTokenCount: 2, totalTokenCount: 36 },
      modelVersion: model,
    } : {
      id: `msg_${marker}`, type: 'message', role: 'assistant', model: body.model,
      content: [{ type: 'text', text: 'B2 mock response' }], stop_reason: 'end_turn', stop_sequence: null,
      usage: { input_tokens: 20, cache_read_input_tokens: 10, cache_creation_input_tokens: 0, output_tokens: 6 },
    });
  }
  return { snapshot, patch, respond, json };
}
