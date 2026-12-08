// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  admitsAnyModel,
  customModels,
  datedCounterparts,
  globalMappingSourcesOutsideEveryCatalog,
  intersectWithBuiltin,
  isValidModelName,
  mappingSourcesOutsideCatalog,
  mappingTargetsOutsideAllowlist,
  missingBuiltinModels,
  normalizeModelId,
  parseModelNames,
  quickAddGroups,
  thinkingVariants,
} from '../src/features/models/model-catalog.ts'

const models = (...ids: string[]) => ids.map((model) => ({ model }))

const CLAUDE_BUILTIN = models(
  'claude-opus-5-5',
  'claude-opus-5',
  'claude-sonnet-5',
  'claude-haiku-4-5',
  'claude-haiku-4-5-20251001',
  'claude-opus-4-5',
  'claude-opus-4-5-20251101',
)

test('模型名只去空格、转小写；Gemini 另去掉 models/ 前缀', () => {
  assert.equal(normalizeModelId('  Claude-Opus-5 ', 'claude'), 'claude-opus-5')
  assert.equal(normalizeModelId('models/Gemini-4-Carbon', 'gemini'), 'gemini-4-carbon')
  // Claude 不认这个前缀；别的写法一律原样。
  assert.equal(normalizeModelId('models/x', 'claude'), 'models/x')
  for (const name of ['claude-opus-5-thinking', 'claude-opus-5[1m]', 'anthropic/claude-opus-5', 'claude-opus-5.5']) {
    assert.equal(normalizeModelId(name, 'claude'), name)
  }
})

test('清单为空表示不限制模型', () => {
  assert.equal(admitsAnyModel([]), true)
  assert.equal(admitsAnyModel(models('claude-opus-5')), false)
})

test('内置表里缺的模型按内置表顺序给出，自己加的模型单独列出', () => {
  const catalog = models('Claude-Opus-5', 'claude-haiku-4-5', 'provider-custom', 'claude-opus-5-thinking')
  assert.deepEqual(missingBuiltinModels(CLAUDE_BUILTIN, catalog, 'claude'), [
    'claude-opus-5-5',
    'claude-sonnet-5',
    'claude-haiku-4-5-20251001',
    'claude-opus-4-5',
    'claude-opus-4-5-20251101',
  ])
  assert.deepEqual(customModels(CLAUDE_BUILTIN, catalog, 'claude'), ['provider-custom', 'claude-opus-5-thinking'])
  assert.deepEqual(missingBuiltinModels(CLAUDE_BUILTIN, CLAUDE_BUILTIN, 'claude'), [])
  assert.deepEqual(
    missingBuiltinModels(models('gemini-4-carbon', 'gemini-4-neon'), models('models/Gemini-4-Carbon'), 'gemini'),
    ['gemini-4-neon'],
  )
})

test('日期写法互补：带日期的给出不带日期的，不带日期的给出内置表里已知的带日期写法', () => {
  // 清单里只有带日期的 haiku 和不带日期的 opus-4-5。
  assert.deepEqual(
    datedCounterparts(models('claude-haiku-4-5-20251001', 'claude-opus-4-5', 'claude-opus-5'), CLAUDE_BUILTIN, 'claude'),
    [
      { model: 'claude-haiku-4-5', inheritFrom: 'claude-haiku-4-5-20251001' },
      { model: 'claude-opus-4-5-20251101', inheritFrom: 'claude-opus-4-5' },
    ],
  )
  // 两种写法都在清单里：没有可补的。opus-5 没有带日期的官方写法，也不会编一个出来。
  assert.deepEqual(
    datedCounterparts(models('claude-haiku-4-5', 'claude-haiku-4-5-20251001', 'claude-opus-5'), CLAUDE_BUILTIN, 'claude'),
    [],
  )
  // 自己加的带日期名字同样给出不带日期的写法；`claude-opus-4-5` 不会被当成 `claude-opus-4` 的带日期写法。
  assert.deepEqual(datedCounterparts(models('provider-model-20260101', 'claude-opus-4'), CLAUDE_BUILTIN, 'claude'), [
    { model: 'provider-model', inheritFrom: 'provider-model-20260101' },
  ])
})

test('-thinking 写法只给 Claude 的不带后缀模型，已有的不重复给', () => {
  assert.deepEqual(
    thinkingVariants(models('claude-opus-5', 'claude-opus-5-thinking', 'claude-sonnet-5', 'claude-opus-5[1m]', 'provider-custom'), 'claude'),
    [{ model: 'claude-sonnet-5-thinking', inheritFrom: 'claude-sonnet-5' }],
  )
  assert.deepEqual(thinkingVariants(models('gemini-4-carbon'), 'gemini'), [])
})

test('快捷添加只返回有候选的分组', () => {
  const groups = quickAddGroups('claude', CLAUDE_BUILTIN, models('claude-opus-5', 'claude-haiku-4-5-20251001'))
  assert.deepEqual(groups.map((group) => group.key), ['builtin', 'dated', 'thinking'])
  assert.deepEqual(groups[0].items[0], { model: 'claude-opus-5-5' })
  assert.deepEqual(groups[1].items, [{ model: 'claude-haiku-4-5', inheritFrom: 'claude-haiku-4-5-20251001' }])
  // 清单为空：只有内置模型一组，全部都是候选。
  const empty = quickAddGroups('claude', CLAUDE_BUILTIN, [])
  assert.deepEqual(empty.map((group) => group.key), ['builtin'])
  assert.equal(empty[0].items.length, CLAUDE_BUILTIN.length)
  // Gemini 的内置模型都在清单里：没有任何分组。
  const gemini = models('gemini-4-carbon', 'gemini-4-neon')
  assert.deepEqual(quickAddGroups('gemini', gemini, gemini), [])
})

test('手动输入的名字按分隔符拆开、去重，并校验字符', () => {
  assert.deepEqual(parseModelNames(' Claude-Opus-5,claude-opus-5；provider/custom@1\nplain-name  ', 'claude'), [
    'claude-opus-5',
    'provider/custom@1',
    'plain-name',
  ])
  assert.deepEqual(parseModelNames('models/Gemini-4-Carbon gemini-4-carbon', 'gemini'), ['gemini-4-carbon'])
  assert.deepEqual(parseModelNames('  ', 'claude'), [])
  for (const ok of ['claude-opus-5', 'claude-opus-5[1m]', 'vendor/model@2026', 'us.anthropic.claude-opus-5:0', 'a_b']) {
    assert.equal(isValidModelName(ok), true, ok)
  }
  for (const bad of ['', 'bad name', '中文', 'a!b', 'x'.repeat(161)]) {
    assert.equal(isValidModelName(bad), false, bad)
  }
})

test('上游模型与内置表求交集：按内置表顺序，上游自己的名字不进结果', () => {
  assert.deepEqual(
    intersectWithBuiltin(['provider-only', 'Claude-Sonnet-5', 'claude-opus-5-5', 'claude-opus-5-5'], CLAUDE_BUILTIN, 'claude'),
    ['claude-opus-5-5', 'claude-sonnet-5'],
  )
  assert.deepEqual(intersectWithBuiltin(['provider-only'], CLAUDE_BUILTIN, 'claude'), [])
  // 不做写法转换：上游报的是带 -thinking 的名字，就不算内置的那个模型。
  assert.deepEqual(intersectWithBuiltin(['claude-opus-5-thinking', 'opus'], CLAUDE_BUILTIN, 'claude'), [])
  assert.deepEqual(
    intersectWithBuiltin(['models/gemini-4-carbon'], models('gemini-4-neon', 'gemini-4-carbon'), 'gemini'),
    ['gemini-4-carbon'],
  )
})

test('账号白名单非空时，映射目标不在名单里的规则要提示', () => {
  const rules = [
    { source: 'claude-opus-5', target: 'Claude-Opus-5-5' },
    { source: 'claude-sonnet-5', target: 'provider-sonnet' },
    { source: 'disabled', target: 'nowhere', enabled: false },
  ]
  assert.deepEqual(mappingTargetsOutsideAllowlist(rules, ['claude-opus-5-5'], 'allowlist', 'claude'), [rules[1]])
  // 名单为空（不限制）或黑名单：没有这个问题。
  assert.deepEqual(mappingTargetsOutsideAllowlist(rules, [], 'allowlist', 'claude'), [])
  assert.deepEqual(mappingTargetsOutsideAllowlist(rules, ['claude-opus-5-5'], 'denylist', 'claude'), [])
  // 名单里写的是映射前的名字：目标都不在名单里。
  assert.deepEqual(
    mappingTargetsOutsideAllowlist(rules, ['claude-opus-5', 'claude-sonnet-5'], 'allowlist', 'claude').map((rule) => rule.source),
    ['claude-opus-5', 'claude-sonnet-5'],
  )
})

test('映射来源不在平台清单里时要提示；清单为空不提示', () => {
  const rules = [
    { source: 'opus', target: 'claude-opus-5-5' },
    { source: 'Claude-Opus-5', target: 'claude-opus-5-5' },
    { source: 'opus', target: 'claude-opus-5' },
    { source: 'off', target: 'x', enabled: false },
  ]
  assert.deepEqual(mappingSourcesOutsideCatalog(rules, models('claude-opus-5', 'claude-opus-5-5'), 'claude'), ['opus'])
  assert.deepEqual(mappingSourcesOutsideCatalog(rules, [], 'claude'), [])
  assert.deepEqual(mappingSourcesOutsideCatalog(rules, models('opus', 'claude-opus-5'), 'claude'), [])
})

test('全局映射不分平台：来源名在任何一个平台用得上就不提示', () => {
  const rules = [
    { source: 'opus', target: 'claude-opus-5-5' },
    { source: 'gemini-4-neon', target: 'gemini-4-carbon' },
    { source: 'nowhere', target: 'x' },
  ]
  const claude = { platform: 'claude' as const, models: models('claude-opus-5-5') }
  const gemini = { platform: 'gemini' as const, models: models('gemini-4-neon', 'gemini-4-carbon') }
  assert.deepEqual(globalMappingSourcesOutsideEveryCatalog(rules, [claude, gemini]), ['opus', 'nowhere'])
  // 有一个平台的清单为空：所有名字在那个平台都放行，不提示。
  assert.deepEqual(globalMappingSourcesOutsideEveryCatalog(rules, [claude, { platform: 'gemini', models: [] }]), [])
  assert.deepEqual(globalMappingSourcesOutsideEveryCatalog(rules, []), [])
})
