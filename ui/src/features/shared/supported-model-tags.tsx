import { RotateCcw, X } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Badge, Button, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import { useModelCapabilities } from '@/hooks/use-usage'
import type { ModelFilterMode } from '@/types/api'

import type { Platform } from '@/types/routes'
import { buildSupportedModelChoices, mergeSupportedModels, parseSupportedModelItems, supportedModelPlaceholder } from './supported-model-options.ts'
export { mergeSupportedModels, parseSupportedModelItems } from './supported-model-options.ts'

export function SupportedModelTagsEditor({
  value,
  disabled = false,
  platform = 'claude',
  placeholder,
  onChange,
  mode = 'allowlist',
  onModeChange,
  options = [],
  inheritTier = false,
}: {
  value: string[]
  platform?: Platform
  mode?: ModelFilterMode
  onModeChange?: (mode: ModelFilterMode) => void
  options?: string[]
  inheritTier?: boolean
  disabled?: boolean
  placeholder?: string
  onChange: (next: string[]) => void
}) {
  const catalog = useModelCapabilities(platform)
  const [cleared, setCleared] = useState<string[] | null>(null)
  const normalized = useMemo(() => mergeSupportedModels([], value), [value])
  const choices = useMemo(() => buildSupportedModelChoices(catalog.data?.models ?? [], platform, options, normalized), [catalog.data?.models, platform, options, normalized])
  const emptyLabel = mode === 'denylist' ? '黑名单为空：不排除任何模型' : inheritTier ? '白名单为空：继承订阅等级模型配置' : '白名单为空：不限制模型'
  useEffect(() => {
    if (normalized.length) setCleared(null)
  }, [value])
  // 从清单里选一个，或者直接输入清单里没有的模型 ID；输入的内容按空格、逗号、分号拆开，一次可以加多个。
  const addModels = (text: string) => {
    const incoming = parseSupportedModelItems(text)
    if (!incoming.length) return
    setCleared(null)
    onChange(mergeSupportedModels(normalized, incoming))
  }
  const removeAt = (index: number) => {
    setCleared(null)
    onChange(normalized.filter((_, itemIndex) => itemIndex !== index))
  }

  return (
    <div className="space-y-2">
      {onModeChange && (
        <div className="space-y-1">
          <label className="text-xs text-muted-foreground">模型筛选模式</label>
          <Select value={mode} disabled={disabled} onValueChange={(next) => onModeChange(next as ModelFilterMode)}>
            <SelectTrigger aria-label="模型筛选模式"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="allowlist">白名单：只允许列表内模型</SelectItem>
              <SelectItem value="denylist">黑名单：只禁止列表内模型</SelectItem>
            </SelectContent>
          </Select>
          <p className="text-xs text-muted-foreground">{mode === 'denylist' ? '未列出的模型允许调度；不会与订阅等级白名单叠加。' : '非空时只允许所选模型。'} 同一账号仅启用一种模式，切换后当前列表按新模式解释；保存后生效。</p>
        </div>
      )}
      <div className="flex gap-2">
        <Select value="" allowCustom searchPlaceholder="搜索模型" disabled={disabled} onValueChange={addModels}>
          <SelectTrigger aria-label="选择或输入模型" className="min-w-0 flex-1 font-mono text-xs">
            <SelectValue placeholder={catalog.isLoading ? '加载系统模型…' : `选择或输入模型，如 ${placeholder ?? supportedModelPlaceholder(platform)}`} />
          </SelectTrigger>
          <SelectContent>
            {choices.map((model) => (
              <SelectItem key={model} value={model} className="font-mono text-xs" disabled={normalized.some((item) => item.toLowerCase() === model.toLowerCase())}>
                {model}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button type="button" size="sm" variant="outline" disabled={disabled || !choices.length} onClick={() => onChange(mergeSupportedModels(normalized, choices))}>一键填充</Button>
      </div>
      {catalog.isError && <p className="text-xs text-destructive">系统模型清单加载失败，仍可直接输入模型 ID。</p>}
      <div className="flex min-h-7 flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground" aria-live="polite">{normalized.length ? `已选 ${normalized.length} 个模型` : emptyLabel}</span>
        <div className="flex items-center gap-1">
          {cleared && normalized.length === 0 && (
            <Button type="button" size="xs" variant="ghost" disabled={disabled} onClick={() => {
              onChange(cleared); setCleared(null)
            }}><RotateCcw className="h-3.5 w-3.5" />撤销清空</Button>
          )}
          <Button type="button" size="xs" variant="ghost" disabled={disabled || !normalized.length} onClick={() => {
            setCleared(normalized); onChange([])
          }}>清空列表</Button>
        </div>
      </div>
      <div className="min-h-28 rounded-lg border border-input bg-card p-2">
        {normalized.length === 0 ? (
          <div className="flex h-20 items-center justify-center text-xs text-muted-foreground">{emptyLabel}</div>
        ) : (
          <div className="flex max-h-56 flex-wrap gap-2 overflow-y-auto pr-1">
            {normalized.map((model, index) => (
              <Badge key={`${model}-${index}`} tone="secondary" className="h-auto max-w-full gap-1 rounded-md py-1 font-mono text-[0.68rem]">
                <span className="truncate">{model}</span>
                <button
                  type="button"
                  className="rounded-sm text-muted-foreground hover:text-foreground disabled:cursor-not-allowed disabled:opacity-50"
                  disabled={disabled}
                  onClick={() => removeAt(index)}
                  aria-label={`删除 ${model}`}
                >
                  <X className="h-3 w-3" />
                </button>
              </Badge>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
