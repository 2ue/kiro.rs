import assert from 'node:assert/strict'
import test from 'node:test'
import { defaultForcedModelMapping, normalizeForcedModelMapping } from '../src/lib/runtime-config-defaults.ts'

test('forced thinking starts enabled and visible for old or missing settings', () => {
  const defaults = defaultForcedModelMapping()
  assert.equal(defaults.defaultThinkingEnabled, true)
  assert.equal(defaults.defaultThinkingDisplay, 'summarized')
  const migrated = normalizeForcedModelMapping({ enabled: true })
  assert.equal(migrated.defaultThinkingEnabled, true)
  assert.equal(migrated.defaultThinkingDisplay, 'summarized')
})

test('forced thinking preserves explicit disabled, hidden and model defaults through normalization', () => {
  for (const display of ['model', 'omitted', 'summarized'] as const) {
    const config = normalizeForcedModelMapping({ defaultThinkingEnabled: false, defaultThinkingDisplay: display })
    const restored = normalizeForcedModelMapping(JSON.parse(JSON.stringify(config)))
    assert.equal(restored.defaultThinkingEnabled, false)
    assert.equal(restored.defaultThinkingDisplay, display)
  }
})
