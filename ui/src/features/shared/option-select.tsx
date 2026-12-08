import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import { cn } from '@/lib/utils'
import type { FilterOption } from './filter-options.ts'

const ALL = '__all__'

/**
 * 从一组已知的值里选一个：模型、入口路径、调用 Key、账号这类。能搜索；`allowCustom`（默认开）时列表里没有的也能直接输入。
 * 空串表示没选：传了 `allLabel` 就多一项“全部…”，没传则显示 `placeholder`。
 */
export function OptionSelect({
  value,
  onChange,
  options,
  allLabel,
  placeholder,
  allowCustom = true,
  searchPlaceholder,
  size = 'sm',
  mono = false,
  disabled,
  id,
  className,
  'aria-label': ariaLabel,
}: {
  value: string
  onChange: (value: string) => void
  options: ReadonlyArray<string | FilterOption>
  allLabel?: string
  placeholder?: string
  allowCustom?: boolean
  searchPlaceholder?: string
  size?: 'sm' | 'default'
  /** 等宽小字，适合模型 ID、路径这类。 */
  mono?: boolean
  disabled?: boolean
  id?: string
  className?: string
  'aria-label'?: string
}) {
  const items = options.map((option) => (typeof option === 'string' ? { value: option, label: option } : option))
  return (
    <Select
      value={value || (allLabel ? ALL : '')}
      onValueChange={(next) => onChange(next === ALL ? '' : next)}
      allowCustom={allowCustom}
      searchPlaceholder={searchPlaceholder}
      disabled={disabled}
    >
      <SelectTrigger id={id} size={size} aria-label={ariaLabel} className={cn('w-full', mono && 'font-mono text-xs', className)}>
        <SelectValue placeholder={placeholder ?? allLabel} />
      </SelectTrigger>
      <SelectContent>
        {allLabel && <SelectItem value={ALL}>{allLabel}</SelectItem>}
        {items.map((option) => (
          // 标签和值不一样时两样都能搜到：比如按名称找调用 Key，也能直接粘贴完整的 ID。
          <SelectItem
            key={option.value}
            value={option.value}
            textValue={option.label === option.value ? option.label : `${option.label} ${option.value}`}
            className={mono ? 'font-mono text-xs' : undefined}
          >
            {option.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
