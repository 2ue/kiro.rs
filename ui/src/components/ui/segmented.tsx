import * as React from 'react'
import { cn } from '@/lib/utils'

export interface SegmentedOption<T extends string> {
  value: T
  label: React.ReactNode
  title?: string
}

/** 分段控件：一组互斥的选项排成一条；`value` 不在选项里时没有选中项。 */
export function Segmented<T extends string>({
  value,
  onChange,
  options,
  className,
  'aria-label': ariaLabel,
}: {
  value: T | undefined
  onChange: (value: T) => void
  options: ReadonlyArray<SegmentedOption<T>>
  className?: string
  'aria-label'?: string
}) {
  const selectedIndex = options.findIndex((option) => option.value === value)
  return (
    <div role="radiogroup" aria-label={ariaLabel} className={cn('inline-flex min-h-8 max-w-full flex-wrap items-center gap-0.5 rounded-lg bg-muted p-0.5', className)}>
      {options.map((option, index) => {
        const selected = option.value === value
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={selected}
            tabIndex={index === Math.max(0, selectedIndex) ? 0 : -1}
            title={option.title}
            onClick={() => onChange(option.value)}
            onKeyDown={(event) => {
              const { key } = event
              const step = key === 'ArrowRight' || key === 'ArrowDown' ? 1 : -1
              if (!['ArrowRight', 'ArrowDown', 'ArrowLeft', 'ArrowUp', 'Home', 'End'].includes(key)) return
              event.preventDefault()
              const next = key === 'Home' ? 0 : key === 'End' ? options.length - 1 : (index + step + options.length) % options.length
              event.currentTarget.parentElement?.querySelectorAll('button')[next]?.focus()
              onChange(options[next].value)
            }}
            className={cn(
              'inline-flex h-7 items-center gap-2 whitespace-nowrap rounded-md px-2.5 text-[0.8125rem] font-medium transition-colors',
              'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60',
              selected ? 'bg-card text-foreground shadow-sm' : 'text-muted-foreground hover:text-foreground',
            )}
          >
            {option.label}
          </button>
        )
      })}
    </div>
  )
}
