import * as React from 'react'
import { AlertCircle, Inbox } from 'lucide-react'
import { cn } from '@/lib/utils'
import { Spinner } from '@/components/ui'

/** 空状态 */
export function EmptyState({
  icon,
  title = '暂无数据',
  description,
  action,
  className,
}: {
  icon?: React.ReactNode
  title?: string
  description?: string
  action?: React.ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        'flex flex-col items-center justify-center px-6 py-14 text-center',
        className
      )}
    >
      <div className="mb-3 text-muted-foreground/40 [&_svg]:size-10">{icon ?? <Inbox />}</div>
      <div className="text-sm font-semibold text-foreground/70">{title}</div>
      {description && <div className="mt-1 max-w-sm text-xs text-muted-foreground">{description}</div>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  )
}

/** 加载状态 */
export function LoadingState({ text = '加载中...', className }: { text?: string; className?: string }) {
  return (
    <div className={cn('flex flex-col items-center justify-center gap-3 py-14', className)}>
      <Spinner size="md" />
      <span className="text-sm text-muted-foreground">{text}</span>
    </div>
  )
}

/** 错误状态 */
export function ErrorState({
  title = '加载失败',
  message = '发生未知错误',
  action,
  className,
}: {
  title?: string
  message?: string
  action?: React.ReactNode
  className?: string
}) {
  return (
    <div
      className={cn(
        'flex flex-col items-start gap-2 border-l-2 border-destructive/60 py-1 pl-3.5 text-sm',
        className
      )}
    >
      <div className="flex items-center gap-2 font-semibold text-destructive">
        <AlertCircle className="size-4" />
        {title}
      </div>
      <div className="text-destructive/80">{message}</div>
      {action && <div className="mt-1">{action}</div>}
    </div>
  )
}

/** 内联提示：左侧一条色线加带色的文字，不带底色块（它总在卡片或弹窗里，里面不再套一层底）。 */
export function Callout({
  tone = 'info',
  children,
  className,
}: {
  tone?: 'info' | 'warning' | 'success' | 'error'
  children: React.ReactNode
  className?: string
}) {
  const toneClass = {
    info: 'border-info/50 text-info',
    warning: 'border-warning/60 text-warning',
    success: 'border-success/50 text-success',
    error: 'border-destructive/60 text-destructive',
  }[tone]
  return (
    <div className={cn('border-l-2 py-0.5 pl-3 text-xs leading-relaxed', toneClass, className)}>
      {children}
    </div>
  )
}
