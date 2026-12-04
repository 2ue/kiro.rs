import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Badge } from '@/components/ui'
import { PLATFORM_FILTER_OPTIONS } from '@/lib/enum-labels'
import type { Platform } from '@/types/routes'
import { platformLabel, type AnalysisPlatform } from './analysis-platform'

export function PlatformFilter({ value, onChange }: { value: AnalysisPlatform; onChange: (value: AnalysisPlatform) => void }) {
  return <label className="flex items-center gap-2 text-sm"><span>平台</span><Select value={value} onValueChange={(next) => onChange(next as AnalysisPlatform)}><SelectTrigger className="w-32" aria-label="平台"><SelectValue /></SelectTrigger><SelectContent>{PLATFORM_FILTER_OPTIONS.map((item) => <SelectItem key={item.value} value={item.value}>{item.label}</SelectItem>)}</SelectContent></Select></label>
}
export function PlatformBadge({ platform }: { platform?: Platform | null }) {
  return <Badge className="border border-border bg-transparent text-foreground">{platformLabel(platform)}</Badge>
}
