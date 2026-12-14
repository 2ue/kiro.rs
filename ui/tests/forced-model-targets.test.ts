import assert from 'node:assert/strict'
import test from 'node:test'
import { forcedTargetPresetModel, normalizeForcedModelMapping } from '../src/lib/runtime-config-defaults.ts'

test('all forced mapping paths keep non-Claude upstream ids through save and reload', () => {
  for (const target of ['qwen3-coder-next', 'claude-haiku-5-5', 'deepseek-3.2', 'minimax-m2.5', 'minimax-m2.1', 'glm-4', 'glm-5']) {
    const config = normalizeForcedModelMapping({
      defaultTarget: ` ${target.toUpperCase()} `,
      rules: [{ families: ['sonnet'], target }],
      modelOverrides: { 'claude-opus-5.5': target },
    })
    const restored = normalizeForcedModelMapping(JSON.parse(JSON.stringify(config)))
    assert.equal(restored.defaultTarget, target)
    assert.equal(restored.rules[0].target, target)
    assert.equal(restored.modelOverrides['claude-opus-5-5'], target)
  }
})

test('Claude target spelling stays compatible in every mapping path', () => {
  const config = normalizeForcedModelMapping({ defaultTarget: 'Claude-Haiku-4.5', rules: [{ families: ['sonnet'], target: 'Claude-Sonnet-4.5' }], modelOverrides: { 'claude-opus-5.5': 'Claude-Haiku-4.5' } })
  assert.equal(config.defaultTarget, 'claude-haiku-4-5')
  assert.equal(config.rules[0].target, 'claude-sonnet-4-5')
  assert.equal(config.modelOverrides['claude-opus-5-5'], 'claude-haiku-4-5')
})

test('quick target selection uses exact catalog ids and does not invent availability', () => {
  const catalog = [{ model: 'deepseek-3.2' }, { model: 'minimax-m2.5' }, { model: 'claude-haiku-4.5' }]
  assert.equal(forcedTargetPresetModel('deepseek-3.2', catalog), 'deepseek-3.2')
  assert.equal(forcedTargetPresetModel('deepseek-3-2', catalog), undefined)
  assert.equal(forcedTargetPresetModel('claude-haiku-4-5', catalog), 'claude-haiku-4.5')
  assert.equal(forcedTargetPresetModel('claude-haiku-5-5', catalog), undefined)
})
