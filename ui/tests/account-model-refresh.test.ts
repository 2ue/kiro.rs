// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { modelRefreshDiff, modelRefreshSkipReason } from '../src/features/accounts/account-model-refresh.ts'

test('批量刷新模型只处理白名单非空的账号：没限制模型的、黑名单模式的都不处理', () => {
  assert.equal(modelRefreshSkipReason({ supportedModels: ['a'], modelFilterMode: 'allowlist' }), null)
  assert.equal(modelRefreshSkipReason({ supportedModels: ['a'] }), null)
  assert.equal(modelRefreshSkipReason({ supportedModels: [], modelFilterMode: 'allowlist' }), 'unrestricted')
  assert.equal(modelRefreshSkipReason({ supportedModels: ['a'], modelFilterMode: 'denylist' }), 'denylist')
  assert.equal(modelRefreshSkipReason({ supportedModels: [], modelFilterMode: 'denylist' }), 'denylist')
})

test('上游结果和现有名单的差别：新增、移除按原名精确比对，写入的名单按上游的顺序去重', () => {
  assert.deepEqual(modelRefreshDiff(['a', 'b', 'c'], ['c', ' d ', 'a', 'd', '']), { next: ['c', 'd', 'a'], added: ['d'], removed: ['b'] })
  // 大小写、点和横杠不同都是不同的名字
  assert.deepEqual(modelRefreshDiff(['Claude-Opus-4-6'], ['claude-opus-4-6', 'claude-opus-4.6']), {
    next: ['claude-opus-4-6', 'claude-opus-4.6'],
    added: ['claude-opus-4-6', 'claude-opus-4.6'],
    removed: ['Claude-Opus-4-6'],
  })
  // 只是顺序不同不算变化
  const same = modelRefreshDiff(['a', 'b'], ['b', 'a'])
  assert.deepEqual([same.added, same.removed], [[], []])
})
