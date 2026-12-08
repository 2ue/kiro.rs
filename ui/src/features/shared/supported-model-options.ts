import type { Platform } from '../../types/routes.ts'

export function parseSupportedModelItems(value: string): string[] {
  const seen = new Set<string>()
  const models: string[] = []
  for (const item of value.split(/[\s,，;；]+/)) {
    const model = item.trim()
    if (!model) continue
    const key = model.toLowerCase()
    if (seen.has(key)) continue
    seen.add(key)
    models.push(model)
  }
  return models
}

export function mergeSupportedModels(current: string[], incoming: string[]): string[] {
  const seen = new Set<string>()
  const next: string[] = []
  for (const model of [...current, ...incoming]) {
    const trimmed = model.trim()
    if (!trimmed) continue
    const key = trimmed.toLowerCase()
    if (seen.has(key)) continue
    seen.add(key)
    next.push(trimmed)
  }
  return next
}

export function supportedModelPlaceholder(platform: Platform = 'claude'): string {
  return platform === 'gemini' ? 'gemini-4-carbon' : 'claude-sonnet-5'
}

export function buildSupportedModelChoices(
  catalog: ReadonlyArray<{ platform: Platform; model: string }>,
  platform: Platform = 'claude',
  options: string[] = [],
  current: string[] = [],
): string[] {
  return mergeSupportedModels(catalog.filter((item) => item.platform === platform).map((item) => item.model), [...options, ...current]).sort()
}
