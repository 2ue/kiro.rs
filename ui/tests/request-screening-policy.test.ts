import assert from 'node:assert/strict'
import test from 'node:test'
import {
  canFallbackOnScreeningRisk,
  changeGlobalScreeningPolicy,
  defaultGlobalScreeningPolicy,
  loadedRequestScreening,
  screeningMode,
} from '../src/lib/request-screening-policy.ts'
import type { GlobalScreeningPolicy, RequestScreeningConfig } from '../src/types/api.ts'

test('fresh defaults are explicit Off; missing global policy remains Legacy', () => {
  assert.equal(screeningMode(defaultGlobalScreeningPolicy()), 'off')
  assert.equal(screeningMode(undefined), 'legacy')
  const defaults = { rules: [], globalPolicy: defaultGlobalScreeningPolicy() }
  const old: RequestScreeningConfig = { rules: [] }
  const loaded = loadedRequestScreening(old, defaults)
  assert(!Object.hasOwn(loaded, 'globalPolicy'))
  assert(!Object.hasOwn(loadedRequestScreening(loaded, defaults), 'globalPolicy'))
  const off = loadedRequestScreening({ ...old, globalPolicy: defaultGlobalScreeningPolicy() }, defaults)
  assert(Object.hasOwn(off, 'globalPolicy'))
  assert.equal(screeningMode(off.globalPolicy), 'off')
})

test('all global ranges have a distinct effective mode and fallback eligibility', () => {
  for (const enabled of [false, true]) for (const local of [false, true]) for (const external of [false, true]) {
    const p = { enabled, localPoolEnabled: local, externalPoolEnabled: external, riskFallbackEnabled: false }
    const expected = !enabled || (!local && !external) ? 'off' : local && external ? 'both' : local ? 'local_only' : 'external_only'
    assert.equal(screeningMode(p), expected)
    assert.equal(canFallbackOnScreeningRisk(p), enabled && local !== external)
    const next = changeGlobalScreeningPolicy(p, { riskFallbackEnabled: true })
    assert.equal(next.riskFallbackEnabled, enabled && local !== external)
  }
})

test('single-side scope changes atomically clear invalid fallback but preserve scope preferences', () => {
  const local: GlobalScreeningPolicy = { enabled: true, localPoolEnabled: true, externalPoolEnabled: false, riskFallbackEnabled: true }
  assert.deepEqual(changeGlobalScreeningPolicy(local, { enabled: false }), { ...local, enabled: false, riskFallbackEnabled: false })
  assert.deepEqual(changeGlobalScreeningPolicy(local, { externalPoolEnabled: true }), { ...local, externalPoolEnabled: true, riskFallbackEnabled: false })
  assert.deepEqual(changeGlobalScreeningPolicy(local, { localPoolEnabled: false }), { ...local, localPoolEnabled: false, riskFallbackEnabled: false })
  const external = changeGlobalScreeningPolicy(local, { localPoolEnabled: false, externalPoolEnabled: true })
  assert.equal(external.riskFallbackEnabled, true)
  assert.equal(screeningMode(external), 'external_only')
  assert.deepEqual(local, { enabled: true, localPoolEnabled: true, externalPoolEnabled: false, riskFallbackEnabled: true })
})

test('unrelated runtime loads and saves preserve old rule actions, session settings and fee', () => {
  const old = {
    rules: [{ id: 'legacy', action: 'external_only' }],
    sessionProtection: { enabled: false, handlingFee: { enabled: true, amountUsd: '0.5' } },
  } as RequestScreeningConfig
  const loaded = loadedRequestScreening(old, { rules: [], globalPolicy: defaultGlobalScreeningPolicy() })
  assert.deepEqual(loaded, old)
  const next = { ...loaded, globalPolicy: changeGlobalScreeningPolicy(defaultGlobalScreeningPolicy(), { enabled: true, localPoolEnabled: true, riskFallbackEnabled: true }) }
  assert.equal(next.rules, old.rules)
  assert.equal(next.sessionProtection, old.sessionProtection)
  const roundTrip = loadedRequestScreening(next, { rules: [], globalPolicy: defaultGlobalScreeningPolicy() })
  assert.deepEqual(roundTrip, next)
  assert.notEqual(roundTrip.globalPolicy, next.globalPolicy)
})
