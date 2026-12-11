import * as React from 'react'
import { cn } from '@/lib/utils'

type StatTone = 'default' | 'primary' | 'success' | 'warning' | 'error' | 'info'

/** 统计指标卡片 */
interface StatCardProps {
  title: string
  value: React.ReactNode
  /** 悬停在主数值上显示的完整值（用于缩写数字展示完整数字） */
  valueTitle?: string
  desc?: React.ReactNode
  icon?: React.ReactNode
  tone?: StatTone
  className?: string
  /** 传了这张卡就能点（比如只看它数的那些条目）；`active` 表示它对应的条件正在生效，`actionTitle` 是悬停提示。 */
  onClick?: () => void
  active?: boolean
  actionTitle?: string
}

// 用色克制：数字默认是墨色，只有需要留意（预警、错误）时数字和图标才上色；其余色调只在标题前留一个小圆点。
const dotMap: Record<StatTone, string> = {
  default: '',
  primary: 'bg-brand',
  success: 'bg-success',
  warning: 'bg-warning',
  error: 'bg-destructive',
  info: 'bg-info',
}

// 图标只有颜色，不带底：卡片里不再套一块底色。
const iconMap: Record<StatTone, string> = {
  default: 'text-muted-foreground/70',
  primary: 'text-muted-foreground/70',
  success: 'text-muted-foreground/70',
  warning: 'text-warning',
  error: 'text-destructive',
  info: 'text-muted-foreground/70',
}

const valueMap: Record<StatTone, string> = {
  default: 'text-foreground',
  primary: 'text-foreground',
  success: 'text-foreground',
  warning: 'text-warning',
  error: 'text-destructive',
  info: 'text-foreground',
}

export function StatCard({ title, value, valueTitle, desc, icon, tone = 'default', className, onClick, active, actionTitle }: StatCardProps) {
  const action = onClick && {
    role: 'button',
    tabIndex: 0,
    title: actionTitle,
    'aria-pressed': Boolean(active),
    onClick,
    onKeyDown: (event: React.KeyboardEvent) => {
      if (event.key !== 'Enter' && event.key !== ' ') return
      event.preventDefault()
      onClick()
    },
  }
  return (
    <div
      {...action}
      className={cn(
        'flex min-h-[5.75rem] flex-col justify-between rounded-xl bg-card px-4 py-3.5 shadow-sm transition-shadow hover:shadow-md',
        onClick && 'cursor-pointer select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/40',
        active && 'ring-1 ring-primary/60',
        className
      )}
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5 text-[0.72rem] font-medium text-muted-foreground">
            {dotMap[tone] && <span className={cn('size-1.5 shrink-0 rounded-full', dotMap[tone])} />}
            <span className="truncate">{title}</span>
          </div>
          <div className={cn('mt-1.5 break-words text-[1.6rem] font-semibold leading-8 tracking-tight tabular-nums', valueMap[tone])} title={valueTitle}>
            {value}
          </div>
        </div>
        {icon && (
          <div className={cn('flex shrink-0 items-start pt-0.5 [&_svg]:size-4', iconMap[tone])}>
            {icon}
          </div>
        )}
      </div>
      {desc && <div className="mt-2 truncate text-[0.72rem] text-muted-foreground">{desc}</div>}
    </div>
  )
}

/** 统计卡网格 */
export function StatGrid({
  children,
  className,
  min = '11rem',
}: {
  children: React.ReactNode
  className?: string
  min?: string
}) {
  return (
    <div
      className={cn('grid gap-3', className)}
      style={{ gridTemplateColumns: `repeat(auto-fit, minmax(min(${min}, 100%), 1fr))` }}
    >
      {children}
    </div>
  )
}
