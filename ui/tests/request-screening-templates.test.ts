import { readFileSync } from 'node:fs'
import assert from 'node:assert/strict'
import test from 'node:test'

test('request screening templates stay identical across isolated frontend and Rust build contexts', () => {
  const frontend = JSON.parse(readFileSync(new URL('../src/lib/request-screening-templates.json', import.meta.url), 'utf8'))
  const backend = JSON.parse(readFileSync(new URL('../../src/model/request_screening_defaults.json', import.meta.url), 'utf8'))
  assert.deepEqual(frontend, backend)
  assert.equal(new Set(frontend.rules.map((rule: { id: string }) => rule.id)).size, frontend.rules.length)
  assert(frontend.rules.every((rule: { action: string }) => rule.action === 'off'))
})
