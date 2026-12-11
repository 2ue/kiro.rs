import * as React from 'react'
import { cn } from '@/lib/utils'
import { Card, CardContent, CardHeader, CardTitle, CardDescription } from '@/components/ui'

/** 区块卡片:统一的内容容器(标题 + 操作 + 内容) */
interface SectionCardProps {
  title?: React.ReactNode
  description?: React.ReactNode
  actions?: React.ReactNode
  children: React.ReactNode
  className?: string
  bodyClassName?: string
  noPadding?: boolean
  icon?: React.ReactNode
  /**
   * 不画卡片：标题和内容直接放在页面上。内容本身是一组卡片时用它——
   * 页面上的块最多一层，卡片里不再套卡片。
   */
  plain?: boolean
}

export function SectionCard({
  title,
  description,
  actions,
  children,
  className,
  bodyClassName,
  noPadding,
  icon,
  plain,
}: SectionCardProps) {
  const hasHeader = title || description || actions
  const header = hasHeader && (
    <CardHeader className={plain ? 'px-1 pt-0' : undefined}>
      <div className="flex min-w-0 items-start gap-2.5">
        {icon && (
          <span className="mt-0.5 flex shrink-0 items-center justify-center text-primary [&_svg]:size-4">
            {icon}
          </span>
        )}
        <div className="min-w-0">
          {title && <CardTitle>{title}</CardTitle>}
          {description && <CardDescription>{description}</CardDescription>}
        </div>
      </div>
      {actions && <div className="flex shrink-0 flex-wrap items-center gap-1.5">{actions}</div>}
    </CardHeader>
  )
  if (plain) {
    return (
      <section className={className}>
        {header}
        <div className={bodyClassName}>{children}</div>
      </section>
    )
  }
  return (
    <Card className={cn('overflow-hidden', className)}>
      {header}
      {noPadding ? <div className={bodyClassName}>{children}</div> : <CardContent className={bodyClassName}>{children}</CardContent>}
    </Card>
  )
}
