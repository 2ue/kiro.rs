/** Canonical protocol identity. Provider-prefixed and non-Claude IDs retain their syntax. */
export function canonicalModelId(input: string): string {
  const value = input.trim().toLowerCase()
  return value.startsWith('claude-') ? value.replace(/(?<=\d)\.(?=\d)/g, '-') : value
}

export function parseModelIds(input: string): string[] {
  return [...new Set(input.split(/[\s,，;；]+/).map(canonicalModelId).filter(Boolean))]
}

/** Exact syntax aliases only; dates, providers and modifiers never become family aliases. */
export function modelQuerySpellings(input: string): string[] {
  const original = input.trim().toLowerCase()
  const canonical = canonicalModelId(input)
  const dotted = canonical.replace(/^(claude-(?:(?:opus|sonnet|haiku|fable)-)?\d+)-(\d{1,2})(?=-|\[|$)/, '$1.$2')
  return [...new Set([original, canonical, dotted].filter(Boolean))]
}
