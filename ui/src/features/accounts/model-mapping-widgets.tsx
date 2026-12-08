// 配置模型映射的地方共用的两块：快捷预设标签（点一下加一条规则）和“粘贴多行文本”框（粘贴进来自动拆成规则）。
// 账号表单的映射规则和运行配置的全局映射都用它们。
import { Button, Textarea } from '@/components/ui'
import { cn } from '@/lib/utils'
import { Upload } from 'lucide-react'
import { useId, useState } from 'react'
import { toast } from 'sonner'
import { modelMappingPresetClass, type AccountModelMappingPreset } from './account-utils'
import { rowsFromText, type MappingRow } from './model-mapping-rows.ts'

/** 快捷预设：每个标签是一条现成的规则，点一下交给 `onSelect` 去添加。 */
export function ModelMappingPresetTags({ presets, disabled, onSelect }: {
  presets: AccountModelMappingPreset[]
  disabled?: boolean
  onSelect: (preset: AccountModelMappingPreset) => void
}) {
  if (!presets.length) return null
  return (
    <div className="flex flex-wrap gap-2">
      {presets.map((preset) => (
        <button
          key={`${preset.source}->${preset.target}`}
          type="button"
          className={cn('rounded-lg px-3 py-1 text-xs transition-colors disabled:cursor-not-allowed disabled:opacity-50', modelMappingPresetClass(preset.tone))}
          title={`${preset.source} -> ${preset.target}`}
          disabled={disabled}
          onClick={() => onSelect(preset)}
        >
          + {preset.label}
        </button>
      ))}
    </div>
  )
}

/**
 * 粘贴多行文本：每行一条 `来源 -> 目标`（也认 =>、→、=）。粘贴的内容能解析成规则就直接交给 `onRules`、框里不留文字；
 * 解析不出来才当普通文字贴进去。手敲的内容点“解析”。
 */
export function MappingPasteBox({ example, disabled, onRules }: {
  /** 框里的示例。 */
  example: string
  disabled?: boolean
  onRules: (rows: MappingRow[]) => void
}) {
  const id = useId()
  const [text, setText] = useState('')
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="block text-xs font-medium text-foreground">粘贴多行文本</label>
      <Textarea
        id={id}
        rows={2}
        className="font-mono text-xs"
        value={text}
        placeholder={example}
        disabled={disabled}
        onChange={(event) => setText(event.target.value)}
        onPaste={(event) => {
          const rows = rowsFromText(event.clipboardData.getData('text'))
          if (rows.length === 0) return
          event.preventDefault()
          event.stopPropagation()
          setText('')
          onRules(rows)
        }}
      />
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-xs text-muted-foreground">每行一条 来源 -&gt; 目标（也认 =&gt;、→、=）；粘贴进来自动拆成上面的规则，来源已经有的跳过。</p>
        {text.trim() !== '' && (
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={disabled}
            onClick={() => {
              const rows = rowsFromText(text)
              if (rows.length === 0) return void toast.error('没有解析出映射规则')
              setText('')
              onRules(rows)
            }}
          >
            <Upload />
            解析
          </Button>
        )}
      </div>
    </div>
  )
}
