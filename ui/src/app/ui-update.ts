import * as React from 'react'
import { toast } from 'sonner'
import { entryScriptOf } from '@/lib/ui-build'

/** 这个标签页正在运行的入口脚本；开发模式下没有。 */
function runningEntry(): string | null {
  for (const script of Array.from(document.querySelectorAll('script[type="module"][src]'))) {
    const entry = entryScriptOf(script.getAttribute('src') ?? '')
    if (entry) return entry
  }
  return null
}

/**
 * 界面是单页应用：标签页开着不关，就一直运行打开时加载的那一版脚本，数据照常刷新，
 * 所以界面更新了也看不出来。这里隔一会儿取一次入口页，入口脚本换了名字就提示刷新。
 */
export function useUiUpdatePrompt() {
  React.useEffect(() => {
    const current = runningEntry()
    if (!current) return
    let notified = false
    const check = async () => {
      if (notified || document.visibilityState !== 'visible') return
      try {
        const response = await fetch(`${import.meta.env.BASE_URL}index.html`, { cache: 'no-store' })
        if (!response.ok) return
        const latest = entryScriptOf(await response.text())
        if (latest && latest !== current) {
          notified = true
          toast.info('界面有新版本', {
            id: 'ui-update',
            description: '这个标签页还在运行旧版本的界面，刷新后生效。',
            duration: Infinity,
            action: { label: '刷新', onClick: () => window.location.reload() },
          })
        }
      } catch {
        // 取不到就等下一次
      }
    }
    const timer = window.setInterval(() => void check(), 60_000)
    const onVisible = () => void check()
    document.addEventListener('visibilitychange', onVisible)
    window.addEventListener('focus', onVisible)
    void check()
    return () => {
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisible)
      window.removeEventListener('focus', onVisible)
    }
  }, [])
}
