import type { GlobalScreeningPolicy, RequestScreeningConfig } from '../types/api.ts'

export type GlobalScreeningMode = 'legacy' | 'off' | 'local_only' | 'external_only' | 'both'

export const defaultGlobalScreeningPolicy = (): GlobalScreeningPolicy => ({
  enabled: false,
  localPoolEnabled: false,
  externalPoolEnabled: false,
  riskFallbackEnabled: false,
})

export function screeningMode(policy: GlobalScreeningPolicy | undefined): GlobalScreeningMode {
  if (!policy) return 'legacy'
  if (!policy.enabled || (!policy.localPoolEnabled && !policy.externalPoolEnabled)) return 'off'
  if (policy.localPoolEnabled && policy.externalPoolEnabled) return 'both'
  return policy.localPoolEnabled ? 'local_only' : 'external_only'
}

export function canFallbackOnScreeningRisk(policy: GlobalScreeningPolicy): boolean {
  return policy.enabled && policy.localPoolEnabled !== policy.externalPoolEnabled
}

/** Use for UI edits only, so changing scope disables an invalid fallback atomically. */
export function changeGlobalScreeningPolicy(
  policy: GlobalScreeningPolicy,
  patch: Partial<GlobalScreeningPolicy>,
): GlobalScreeningPolicy {
  const next = { ...policy, ...patch }
  if (!canFallbackOnScreeningRisk(next)) next.riskFallbackEnabled = false
  return next
}

/** Preserve field presence on both server load and unrelated runtime saves. */
export function loadedRequestScreening(
  value: RequestScreeningConfig | undefined,
  defaults: RequestScreeningConfig,
): RequestScreeningConfig {
  const next = { ...defaults, ...value }
  if (value?.globalPolicy === undefined) delete next.globalPolicy
  else next.globalPolicy = { ...value.globalPolicy }
  return next
}
