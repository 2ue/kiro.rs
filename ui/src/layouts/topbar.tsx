import { useLocation } from 'react-router-dom'
import { Check, LogOut, Menu, Moon, Palette as PaletteIcon, Sun } from 'lucide-react'
import {
  Button,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from '@/components/ui'
import { getPageFromPathname, domainLabelOf } from '@/app/router-utils'
import { pageMeta, type PageKey } from '@/types/ui'
import { PALETTES, useTheme, type Palette } from '@/app/theme'

function TopbarView({
  page,
  onLogout,
  onOpenMobileMenu,
  onToggleTheme,
  onSelectPalette,
}: {
  page: PageKey
  onLogout?: () => void
  onOpenMobileMenu?: () => void
  onToggleTheme?: () => void
  onSelectPalette?: (palette: Palette) => void
}) {
  const meta = pageMeta[page]
  const domainLabel = domainLabelOf(page)
  const { theme, palette } = useTheme()

  const paletteButton = (
    <Button variant="ghost" size="icon-sm" aria-label="切换配色" title="切换配色">
      <PaletteIcon className="size-4" />
    </Button>
  )

  return (
    <header className="sticky top-0 z-30 flex h-[var(--header-h)] shrink-0 items-center gap-4 border-b border-border/70 bg-card/85 px-4 backdrop-blur-md lg:px-6">
      <Button
        variant="ghost"
        size="icon-sm"
        className="lg:hidden"
        onClick={onOpenMobileMenu}
        aria-label="打开菜单"
      >
        <Menu className="size-5" />
      </Button>

      <div className="flex min-w-0 flex-1 items-baseline gap-2.5">
        <h1 className="truncate text-[0.98rem] font-semibold tracking-tight text-foreground">
          {meta.title}
        </h1>
        <span className="hidden truncate text-xs text-muted-foreground md:inline">
          {meta.subtitle}
        </span>
      </div>

      <span className="hidden rounded-md bg-muted px-2 py-0.5 text-[0.7rem] font-medium text-muted-foreground sm:inline">
        {domainLabel}
      </span>

      <div className="flex items-center gap-1">
        {onSelectPalette ? (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>{paletteButton}</DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-64">
              <DropdownMenuLabel>配色</DropdownMenuLabel>
              {PALETTES.map((item) => (
                <DropdownMenuItem key={item.value} onSelect={() => onSelectPalette(item.value)} className="gap-2.5 py-2">
                  <span className="flex size-5 shrink-0 overflow-hidden rounded-full ring-1 ring-border" aria-hidden="true">
                    <span className="h-full w-1/2" style={{ backgroundColor: item.swatch[0] }} />
                    <span className="h-full w-1/2" style={{ backgroundColor: item.swatch[1] }} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block font-medium leading-5">{item.label}</span>
                    <span className="block text-xs leading-4 text-muted-foreground">{item.description}</span>
                  </span>
                  {palette === item.value && <Check className="text-foreground" />}
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        ) : (
          paletteButton
        )}

        <Button
          variant="ghost"
          size="icon-sm"
          onClick={onToggleTheme}
          aria-label={theme === 'dark' ? '切换到亮色' : '切换到暗色'}
          title={theme === 'dark' ? '切换到亮色' : '切换到暗色'}
        >
          {theme === 'dark' ? <Sun className="size-4" /> : <Moon className="size-4" />}
        </Button>
      </div>

      <Button
        variant="ghost"
        size="sm"
        onClick={onLogout}
        className="text-destructive hover:bg-destructive/10 hover:text-destructive"
      >
        <LogOut className="size-4" />
        <span className="hidden sm:inline">退出</span>
      </Button>
    </header>
  )
}

export function Topbar({
  onLogout,
  onOpenMobileMenu,
}: {
  onLogout: () => void
  onOpenMobileMenu: () => void
}) {
  const location = useLocation()
  const { toggleTheme, setPalette } = useTheme()
  return (
    <TopbarView
      page={getPageFromPathname(location.pathname)}
      onLogout={onLogout}
      onOpenMobileMenu={onOpenMobileMenu}
      onToggleTheme={toggleTheme}
      onSelectPalette={setPalette}
    />
  )
}

/** The same top bar for the public read-only pool page: every button is there and does nothing. */
export function InertTopbar({ page }: { page: PageKey }) {
  return <TopbarView page={page} />
}
