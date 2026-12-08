import test from 'node:test'
import assert from 'node:assert/strict'
import { entryScriptOf } from '../src/lib/ui-build.ts'

test('entryScriptOf finds the hashed entry script of a built index page', () => {
  const html = '<script type="module" crossorigin src="/ui/assets/index-BhAuoNOu.js"></script><link rel="stylesheet" href="/ui/assets/index-BhWqFL1B.css">'
  assert.equal(entryScriptOf(html), 'assets/index-BhAuoNOu.js')
  assert.equal(entryScriptOf('/ui/assets/index-a_b-C9.js'), 'assets/index-a_b-C9.js')
})

test('entryScriptOf ignores pages without a built entry script', () => {
  assert.equal(entryScriptOf('<script type="module" src="/src/main.tsx"></script>'), null)
  assert.equal(entryScriptOf('<link rel="stylesheet" href="/ui/assets/index-BhWqFL1B.css">'), null)
  assert.equal(entryScriptOf(''), null)
})

test('a different entry script means a different build', () => {
  const running = entryScriptOf('/ui/assets/index-OLD00000.js')
  const latest = entryScriptOf('<script type="module" src="/ui/assets/index-NEW11111.js"></script>')
  assert.notEqual(running, latest)
})
