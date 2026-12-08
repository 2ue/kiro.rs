import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Badge, Segmented } from '@/components/ui'
import { PLATFORM_FILTER_OPTIONS } from '@/lib/enum-labels'
import { cn } from '@/lib/utils'
import type { Platform } from '@/types/routes'
import { platformLabel, type AnalysisPlatform } from './analysis-platform'

const PLATFORM_BADGE_CLASS: Record<Platform, string> = {
  claude: 'border-platform-claude/35 bg-platform-claude/10 text-platform-claude-ink',
  gemini: 'border-platform-gemini/35 bg-platform-gemini/10 text-platform-gemini-ink',
}

/** 平台的图形标记：Claude 是放射线，Gemini 是四角星。形状不同，所以不只靠颜色区分。 */
export function PlatformMark({ platform, className }: { platform: Platform; className?: string }) {
  if (platform === 'claude') {
    return (
      <svg viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" className={cn('size-2.5 shrink-0 text-platform-claude', className)}>
        <path d="M8 1.5v13M1.5 8h13M3.4 3.4l9.2 9.2M12.6 3.4l-9.2 9.2" />
      </svg>
    )
  }
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true" fill="currentColor" className={cn('size-2.5 shrink-0 text-platform-gemini', className)}>
      <path d="M8 .5c.4 4.1 3.4 7.1 7.5 7.5-4.1.4-7.1 3.4-7.5 7.5C7.6 11.4 4.6 8.4.5 8 4.6 7.6 7.6 4.6 8 .5Z" />
    </svg>
  )
}

/** 平台标识：方角、带描边和图形标记，和圆角的状态徽标区分开。没有记录平台时用中性色。 */
export function PlatformBadge({
  platform,
  size = 'sm',
  className,
  title,
}: {
  platform?: Platform | null
  size?: 'sm' | 'xs'
  className?: string
  title?: string
}) {
  if (platform !== 'claude' && platform !== 'gemini') {
    return (
      <Badge size={size} title={title} className={cn('rounded-md border border-border bg-transparent font-medium text-muted-foreground', className)}>
        {platformLabel(platform)}
      </Badge>
    )
  }
  return (
    <Badge size={size} title={title} data-platform={platform} className={cn('rounded-md border', PLATFORM_BADGE_CLASS[platform], className)}>
      <PlatformMark platform={platform} className={size === 'xs' ? 'size-2' : undefined} />
      {platformLabel(platform)}
    </Badge>
  )
}

/**
 * 平台筛选。默认是一排分段按钮（全部 / Claude / Gemini），`counts` 给了就在每段后面带上数量；
 * `stacked` 是下拉框，标签放在控件上方并撑满所在的格子，用在表单网格里。
 */
export function PlatformFilter({
  value,
  onChange,
  layout = 'inline',
  counts,
}: {
  value: AnalysisPlatform
  onChange: (value: AnalysisPlatform) => void
  layout?: 'inline' | 'stacked'
  counts?: Partial<Record<AnalysisPlatform, number>>
}) {
  if (layout !== 'stacked') {
    return (
      <div className="flex items-center gap-2 text-sm">
        <span className="text-muted-foreground">平台</span>
        <Segmented<AnalysisPlatform>
          aria-label="平台"
          value={value}
          onChange={onChange}
          options={PLATFORM_FILTER_OPTIONS.map((item) => ({
            value: item.value,
            label: (
              <span className="flex items-center gap-1.5">
                {item.value !== 'all' && <PlatformMark platform={item.value} className="size-3" />}
                {item.label}
                {counts?.[item.value] !== undefined && <span className="tabular-nums text-muted-foreground">{counts[item.value]}</span>}
              </span>
            ),
          }))}
        />
      </div>
    )
  }
  return (
    <label className="grid gap-1.5 text-xs font-medium text-muted-foreground">
      <span className="text-muted-foreground">平台</span>
      <Select value={value} onValueChange={(next) => onChange(next as AnalysisPlatform)}>
        <SelectTrigger className="w-full font-normal" aria-label="平台">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {PLATFORM_FILTER_OPTIONS.map((item) => (
            <SelectItem key={item.value} value={item.value}>
              <span className="flex items-center gap-1.5">
                {item.value !== 'all' && <PlatformMark platform={item.value} className="size-3" />}
                {item.label}
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </label>
  )
}
