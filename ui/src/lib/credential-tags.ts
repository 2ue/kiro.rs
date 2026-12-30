export const MAX_TAG_LENGTH = 64
const MAX_USER_TAGS = 32

// Match the backend allowance for a full set of operator tags plus both review markers.
function isReviewMarker(tag: string): boolean {
  return tag === 'NoClaudeModels' || tag === 'api_payment_required'
}

export function normalizeTag(value: string): string {
  return value.trim().slice(0, MAX_TAG_LENGTH)
}

export function normalizeCredentialTags(tags: string[]): string[] {
  const unique = new Set(tags.map(normalizeTag).filter(Boolean))
  let userCount = 0
  return Array.from(unique).filter(tag => isReviewMarker(tag) || ++userCount <= MAX_USER_TAGS)
}

export function credentialTagLimitReached(selected: string[]): boolean {
  return selected.filter(tag => !isReviewMarker(tag)).length >= MAX_USER_TAGS
}
