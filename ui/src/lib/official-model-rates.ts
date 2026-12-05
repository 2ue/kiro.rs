export interface CreditRateBand { throughInputTokens: number | null; multiplier: string }

export function officialCreditRateLabel(rate: string, bands?: readonly CreditRateBand[]): string {
  if (!bands?.length) return rate
  return bands.map((band, index) => {
    const boundary = index === 0 ? band.throughInputTokens : bands[index - 1].throughInputTokens
    const label = `${index === 0 ? '≤' : '>'}${(boundary || 0) / 1000}K`
    const ceiling = index > 0 && band.throughInputTokens ? `–${band.throughInputTokens / 1000}K` : ''
    return `${label}${ceiling}: ${band.multiplier}x`
  }).join(' / ')
}
