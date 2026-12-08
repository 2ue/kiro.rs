import * as React from 'react'
import { Outlet } from 'react-router-dom'
import { Sidebar } from './sidebar'
import { Topbar } from './topbar'
import { Dialog, DialogContent } from '@/components/ui'
import { useUiUpdatePrompt } from '@/app/ui-update'

/**
 * 应用外壳:左侧域导航(自适应宽度:域条 + 可选二级条) + 右侧主区域。
 * 移动端侧栏走 Dialog 抽屉。
 *
 * 外壳占满一屏、自己不滚动：侧栏和顶栏固定，只有内容区滚动，滚动条也只在内容区。
 * 弹窗打开时会锁住页面滚动；页面本身没有滚动条，就不会因为滚动条消失而整页横向抖一下。
 */
export function AppShell({ onLogout }: { onLogout: () => void }) {
  const [mobileOpen, setMobileOpen] = React.useState(false)
  useUiUpdatePrompt()

  return (
    <div className="flex h-dvh overflow-hidden bg-background">
      {/* 桌面侧栏 */}
      <aside className="hidden h-full shrink-0 lg:block">
        <Sidebar />
      </aside>

      {/* 移动抽屉 */}
      <Dialog open={mobileOpen} onOpenChange={setMobileOpen}>
        {mobileOpen && (
          <DialogContent
            width="w-auto max-w-[85vw]"
            hideClose
            className="left-0 top-0 h-dvh max-h-dvh translate-x-0 translate-y-0 rounded-none p-0 data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left"
          >
            <Sidebar onNavigate={() => setMobileOpen(false)} />
          </DialogContent>
        )}
      </Dialog>

      {/* 主区域 */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <Topbar onLogout={onLogout} onOpenMobileMenu={() => setMobileOpen(true)} />
        <main className="scrollbar-thin min-h-0 min-w-0 flex-1 overflow-y-auto px-4 py-4 [scrollbar-gutter:stable] lg:px-5 lg:py-5">
          <Outlet />
        </main>
      </div>
    </div>
  )
}
