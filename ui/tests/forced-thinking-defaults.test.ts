import assert from 'node:assert/strict'
import test from 'node:test'
import { defaultForcedModelMapping, normalizeForcedModelMapping } from '../src/lib/runtime-config-defaults.ts'

test('forced thinking follows client and model defaults for old or missing settings', () => {
  const defaults = defaultForcedModelMapping()
  assert.equal(defaults.defaultThinkingEnabled, false)
  assert.equal(defaults.defaultThinkingDisplay, 'model')
  const migrated = normalizeForcedModelMapping({ enabled: true })
  assert.equal(migrated.defaultThinkingEnabled, false)
  assert.equal(migrated.defaultThinkingDisplay, 'model')
})

test('forced thinking preserves explicit follow, hidden and model defaults through normalization', () => {
  for (const display of ['model', 'omitted', 'summarized'] as const) {
    const config = normalizeForcedModelMapping({ defaultThinkingEnabled: false, defaultThinkingDisplay: display })
    const restored = normalizeForcedModelMapping(JSON.parse(JSON.stringify(config)))
    assert.equal(restored.defaultThinkingEnabled, false)
    assert.equal(restored.defaultThinkingDisplay, display)
  }
})

test('forced thinking keeps explicit opt-in when following is the default', () => {
  const enabled = normalizeForcedModelMapping({ defaultThinkingEnabled: true, defaultThinkingDisplay: 'summarized' })
  assert.equal(enabled.defaultThinkingEnabled, true)
  assert.equal(enabled.defaultThinkingDisplay, 'summarized')
})
