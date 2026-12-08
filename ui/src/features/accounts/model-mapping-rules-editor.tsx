// 账号表单的“映射规则”：逐行用下拉选来源和目标，也可以点预设、把多行文本粘贴进来自动拆成规则，或一键复制成文本。
// 草稿里存的仍是每行一条 `来源 -> 目标` 的文本；没填完的行只留在界面上。
import { useConfirm } from '@/components/patterns'
import { Button, Textarea } from '@/components/ui'
import { OptionSelect } from '@/features/shared/option-select'
import { cn } from '@/lib/utils'
import { ArrowRight, Copy, Eraser, ListPlus, Plus, Upload, X } from 'lucide-react'
import { useEffect, useId, useRef, useState, type ClipboardEvent } from 'react'
import { toast } from 'sonner'
import { modelMappingPresetClass, type AccountModelMappingPreset } from './account-utils'
import { appendRows, completeRowCount, duplicateSources, rowsFromText, textFromRows, type MappingRow } from './model-mapping-rows.ts'

export function ModelMappingRulesEditor({
  value,
  onChange,
  presets,
  sourceNames,
  targetNames,
  example,
  disabled = false,
}: {
  /** 规则文本，每行一条 `来源 -> 目标`。 */
  value: string
  onChange: (text: string) => void
  /** 快捷预设：点一下追加一条。 */
  presets: AccountModelMappingPreset[]
  sourceNames: string[]
  targetNames: string[]
  /** 粘贴框里的示例。 */
  example: string
  disabled?: boolean
}) {
  const confirm = useConfirm()
  const pasteId = useId()
  const [rows, setRows] = useState<MappingRow[]>(() => rowsFromText(value))
  const [pasteText, setPasteText] = useState('')
  // 自己写出去的文本记下来：外面的文本和它不一样，才说明是别处改的（切平台、换账号），行跟着重读。
  const emitted = useRef(value)
  useEffect(() => {
    if (value === emitted.current) return
    emitted.current = value
    setRows(rowsFromText(value))
  }, [value])

  const commit = (next: MappingRow[]) => {
    setRows(next)
    const text = textFromRows(next)
    if (text === emitted.current) return
    emitted.current = text
    onChange(text)
  }
  const updateRow = (index: number, patch: Partial<MappingRow>) => commit(rows.map((row, rowIndex) => (rowIndex === index ? { ...row, ...patch } : row)))

  /** 追加一批规则，返回加了几条；`quiet` 时不弹提示，由调用方自己说。 */
  const addRules = (incoming: MappingRow[], quiet = false) => {
    const result = appendRows(rows, incoming)
    if (result.added > 0) commit(result.rows)
    if (!quiet) {
      if (result.added > 0) toast.success(`已添加 ${result.added} 条映射规则${result.skipped ? `，${result.skipped} 条的来源已经有了，跳过` : ''}`)
      else toast.info(result.skipped ? '这些规则的来源都已经有了' : '没有可添加的映射规则')
    }
    return result.added
  }
  const addPreset = (preset: AccountModelMappingPreset) => {
    if (addRules([{ source: preset.source, target: preset.target }], true) > 0) toast.success('模型映射规则已添加')
    else toast.info('该模型映射规则已存在')
  }
  /** 把一段文本当规则解析；一条都解析不出来时返回 false，交给调用方按普通文本处理。 */
  const addFromText = (text: string) => {
    const parsed = rowsFromText(text)
    if (parsed.length === 0) return false
    addRules(parsed)
    return true
  }
  const clear = async () => {
    const count = completeRowCount(rows)
    const ok = count === 0 || (await confirm({ title: '清空映射规则？', message: `会清空当前表单里的 ${count} 条映射规则，保存后才生效。`, confirmText: '清空', tone: 'danger' }))
    if (ok) commit([])
  }
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(textFromRows(rows))
      toast.success(`已复制 ${completeRowCount(rows)} 条映射规则`)
    } catch {
      toast.error('复制失败：浏览器没有给剪贴板权限')
    }
  }
  // 焦点不在输入框里时（比如刚点过某个下拉按钮）直接粘贴多行规则，也自动拆成行。
  const pasteAnywhere = (event: ClipboardEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement
    if (disabled || target.tagName === 'INPUT' || target.tagName === 'TEXTAREA') return
    if (addFromText(event.clipboardData.getData('text'))) event.preventDefault()
  }

  const complete = completeRowCount(rows)
  const unfinished = rows.length - complete
  const duplicates = duplicateSources(rows)
  return (
    <div className="space-y-3" onPaste={pasteAnywhere}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          {complete} 条规则{unfinished > 0 ? `，另有 ${unfinished} 行没填完，保存时不带` : ''}
        </span>
        <div className="flex flex-wrap gap-1">
          {presets.length > 0 && (
            <Button type="button" size="xs" variant="ghost" disabled={disabled} onClick={() => addRules(presets.map((preset) => ({ source: preset.source, target: preset.target })))}>
              <ListPlus />
              全部添加
            </Button>
          )}
          <Button type="button" size="xs" variant="ghost" disabled={complete === 0} title="复制成每行一条 来源 -> 目标 的文本" onClick={() => void copy()}>
            <Copy />
            复制为文本
          </Button>
          <Button type="button" size="xs" variant="ghost" disabled={disabled || rows.length === 0} onClick={() => void clear()}>
            <Eraser />
            清空
          </Button>
        </div>
      </div>

      {rows.length === 0 ? (
        <p className="py-2 text-xs text-muted-foreground">还没有规则</p>
      ) : (
        // 规则多的时候在这一块里滚动，不把表单后面的内容顶得太远。
        <div className="scrollbar-thin max-h-[22rem] space-y-2 overflow-y-auto pr-1">
          {rows.map((row, index) => (
            <div key={index} className="grid grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)_auto] items-center gap-2">
              <OptionSelect
                value={row.source}
                onChange={(source) => updateRow(index, { source })}
                options={sourceNames}
                placeholder="匹配的模型名"
                searchPlaceholder="搜索模型"
                size="default"
                mono
                disabled={disabled}
                aria-label="来源模型名"
              />
              <ArrowRight className="size-4 text-muted-foreground" aria-hidden />
              <OptionSelect
                value={row.target}
                onChange={(target) => updateRow(index, { target })}
                options={targetNames}
                placeholder="发给上游的模型名"
                searchPlaceholder="搜索模型"
                size="default"
                mono
                disabled={disabled}
                aria-label="目标模型名"
              />
              <Button type="button" variant="ghost" size="icon-sm" className="text-muted-foreground hover:text-destructive" disabled={disabled} title="删除这条规则" aria-label="删除这条规则" onClick={() => commit(rows.filter((_, rowIndex) => rowIndex !== index))}>
                <X />
              </Button>
            </div>
          ))}
        </div>
      )}
      {duplicates.length > 0 && <p className="text-xs text-warning">来源重复：<span className="font-mono">{duplicates.join('、')}</span>。同一个来源只留一条。</p>}
      <Button type="button" size="xs" variant="outline" disabled={disabled} onClick={() => commit([...rows, { source: '', target: '' }])}>
        <Plus />
        添加规则
      </Button>

      {presets.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {presets.map((preset) => (
            <button
              key={`${preset.source}->${preset.target}`}
              type="button"
              className={cn('rounded-lg px-3 py-1 text-xs transition-colors disabled:cursor-not-allowed disabled:opacity-50', modelMappingPresetClass(preset.tone))}
              title={`${preset.source} -> ${preset.target}`}
              disabled={disabled}
              onClick={() => addPreset(preset)}
            >
              + {preset.label}
            </button>
          ))}
        </div>
      )}

      <div className="space-y-1.5">
        <label htmlFor={pasteId} className="block text-xs font-medium text-foreground">粘贴多行文本</label>
        <Textarea
          id={pasteId}
          rows={2}
          className="font-mono text-xs"
          value={pasteText}
          placeholder={example}
          disabled={disabled}
          onChange={(event) => setPasteText(event.target.value)}
          onPaste={(event) => {
            // 粘贴的内容能解析成规则就直接拆成行，不留在框里；解析不出来才当普通文字贴进去。
            if (addFromText(event.clipboardData.getData('text'))) {
              event.preventDefault()
              event.stopPropagation()
              setPasteText('')
            }
          }}
        />
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p className="text-xs text-muted-foreground">每行一条 来源 -&gt; 目标（也认 =&gt;、→、=）；粘贴进来自动拆成上面的规则，来源已经有的跳过。</p>
          {pasteText.trim() !== '' && (
            <Button
              type="button"
              size="xs"
              variant="outline"
              disabled={disabled}
              onClick={() => {
                if (addFromText(pasteText)) setPasteText('')
                else toast.error('没有解析出映射规则')
              }}
            >
              <Upload />
              解析
            </Button>
          )}
        </div>
      </div>
    </div>
  )
}
