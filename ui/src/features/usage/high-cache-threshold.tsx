import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { Button, Input, Popover, PopoverContent, PopoverTrigger } from '@/components/ui'
import { useRuntimeConfig, useUpdateRuntimeConfig } from '@/hooks/use-runtime-config'
import { extractErrorMessage } from '@/lib/utils'

const MAX_HIGH_CACHE_THRESHOLD = 2_147_483_647

/** “缓存命中较高”的判定阈值，就在用到它的那张统计卡上改；保存后各项统计按新阈值重新取。 */
export function HighCacheThresholdEditor() {
  const runtime = useRuntimeConfig()
  const update = useUpdateRuntimeConfig()
  const client = useQueryClient()
  const [open, setOpen] = useState(false)
  const [draft, setDraft] = useState('')
  const saved = runtime.data?.highCacheThreshold
  const value = Number(draft)
  const valid = draft.trim() !== '' && Number.isInteger(value) && value >= 0 && value <= MAX_HIGH_CACHE_THRESHOLD
  const save = async () => {
    if (!valid || value === saved) return
    try {
      await update.mutateAsync({ highCacheThreshold: value })
      toast.success('阈值已保存')
      setOpen(false)
      // 不等重新取数完成再关小窗：用量页的查询多，等它们会让小窗卡在那里。
      void client.invalidateQueries()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    }
  }
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (next) setDraft(saved === undefined ? '' : String(saved))
      }}
    >
      <PopoverTrigger asChild>
        <button
          type="button"
          disabled={saved === undefined}
          className="rounded text-link underline-offset-2 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60 disabled:opacity-50"
        >
          改阈值
        </button>
      </PopoverTrigger>
      <PopoverContent className="w-64 space-y-2.5">
        <label htmlFor="high-cache-threshold" className="block text-xs font-medium">单次缓存读取达到多少 token 算“命中较高”</label>
        <div className="flex items-center gap-2">
          <Input
            id="high-cache-threshold"
            inputMode="numeric"
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => { if (event.key === 'Enter') void save() }}
            className="h-8"
          />
          <Button size="sm" disabled={!valid || value === saved || update.isPending} onClick={() => void save()}>保存</Button>
        </div>
        <p className="text-[0.7rem] leading-4 text-muted-foreground">
          {valid || draft.trim() === '' ? '只影响这里的统计，不改变请求的处理。' : '请输入 0 或正整数。'}
        </p>
      </PopoverContent>
    </Popover>
  )
}
