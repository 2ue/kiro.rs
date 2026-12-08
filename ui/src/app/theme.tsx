import * as React from 'react'

type Theme = 'light' | 'dark'
export type Palette = 'gold' | 'dailan' | 'shiqing' | 'zhuqing' | 'zhusha' | 'navy' | 'graphite'

/** 可选配色；变量定义在 styles/globals.css，`gold` 是不带 data-palette 时的默认值。 */
export const PALETTES: ReadonlyArray<{ value: Palette; label: string; description: string; swatch: readonly [string, string] }> = [
  { value: 'gold', label: '墨金', description: '暖白底，墨色按钮，金色点缀', swatch: ['#1f1d1a', '#c9a24a'] },
  { value: 'dailan', label: '黛蓝', description: '纸白底，黛蓝按钮', swatch: ['#344660', '#49688d'] },
  { value: 'shiqing', label: '石青', description: '纸白底，石青按钮', swatch: ['#19556b', '#28798f'] },
  { value: 'zhuqing', label: '竹青', description: '纸白底，竹青按钮', swatch: ['#3f5936', '#617e4e'] },
  { value: 'zhusha', label: '朱砂', description: '纸白底，墨色按钮，朱砂只作印记', swatch: ['#24201e', '#c53620'] },
  { value: 'navy', label: '藏蓝', description: '冷白底，宝蓝按钮', swatch: ['#2054c5', '#2f7cee'] },
  { value: 'graphite', label: '石墨', description: '中性灰，黑白按钮', swatch: ['#111113', '#a1a1aa'] },
]

const STORAGE_KEY = 'claude-pool-console:theme'
const PALETTE_STORAGE_KEY = 'claude-pool-console:palette'

interface ThemeContextValue {
  theme: Theme
  setTheme: (theme: Theme) => void
  toggleTheme: () => void
  palette: Palette
  setPalette: (palette: Palette) => void
}

const ThemeContext = React.createContext<ThemeContextValue | null>(null)

function getInitialTheme(): Theme {
  if (typeof window === 'undefined') return 'light'
  const saved = window.localStorage.getItem(STORAGE_KEY)
  if (saved === 'light' || saved === 'dark') return saved
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
}

function getInitialPalette(): Palette {
  if (typeof window === 'undefined') return 'gold'
  const saved = window.localStorage.getItem(PALETTE_STORAGE_KEY)
  return PALETTES.some((item) => item.value === saved) ? (saved as Palette) : 'gold'
}

function withTransition(apply: (root: HTMLElement) => void) {
  const root = document.documentElement
  root.classList.add('theme-transition')
  apply(root)
  window.setTimeout(() => root.classList.remove('theme-transition'), 220)
}

function applyTheme(theme: Theme) {
  withTransition((root) => root.classList.toggle('dark', theme === 'dark'))
}

function applyPalette(palette: Palette) {
  withTransition((root) => {
    if (palette === 'gold') root.removeAttribute('data-palette')
    else root.setAttribute('data-palette', palette)
  })
}

export function ThemeProvider({ children }: { children: React.ReactNode }) {
  const [theme, setThemeState] = React.useState<Theme>(getInitialTheme)
  const [palette, setPaletteState] = React.useState<Palette>(getInitialPalette)

  React.useEffect(() => {
    applyTheme(theme)
    window.localStorage.setItem(STORAGE_KEY, theme)
  }, [theme])

  React.useEffect(() => {
    applyPalette(palette)
    window.localStorage.setItem(PALETTE_STORAGE_KEY, palette)
  }, [palette])

  const value = React.useMemo<ThemeContextValue>(
    () => ({
      theme,
      setTheme: setThemeState,
      toggleTheme: () => setThemeState((t) => (t === 'dark' ? 'light' : 'dark')),
      palette,
      setPalette: setPaletteState,
    }),
    [theme, palette]
  )

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>
}

export function useTheme(): ThemeContextValue {
  const ctx = React.useContext(ThemeContext)
  if (!ctx) throw new Error('useTheme must be used within ThemeProvider')
  return ctx
}
