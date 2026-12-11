import * as React from 'react'
import * as PopoverPrimitive from '@radix-ui/react-popover'
import { Check, ChevronDown, Search } from 'lucide-react'
import { customCandidate, matchesQuery, moveActive, nodeText, showsSearch, type Searchable } from '@/lib/select-search'
import { cn } from '@/lib/utils'

// 下拉选择，都能搜索：选项达到 8 个时列表上方有搜索框，选项少时直接敲字符也会唤出搜索框。
// 写法是 Select / SelectTrigger / SelectValue / SelectContent / SelectItem 的组合；`allowCustom` 打开后
// 可以把输入的内容当作新值（列表里没有的也能选）。浮层用 Popover，在弹窗里也能用。

interface ItemRecord {
  label: React.ReactNode
  text: string
  disabled: boolean
}

interface SelectContextValue {
  value: string | undefined
  disabled: boolean
  open: boolean
  setOpen: (open: boolean) => void
  select: (value: string) => void
  items: Map<string, ItemRecord>
  register: (value: string, record: ItemRecord) => void
  unregister: (value: string) => void
  query: string
  setQuery: (query: string) => void
  active: string | null
  setActive: (value: string | null) => void
  listId: string
  searchable: Searchable
  searchPlaceholder: string
  allowCustom: boolean
}

const SelectContext = React.createContext<SelectContextValue | null>(null)

/**
 * 选项渲染两遍：`register` 只登记、不画任何东西，让触发按钮在列表关着的时候也能显示选中项的文字；
 * `list` 才是浮层里看得见的那一份。
 */
const ItemModeContext = React.createContext<'register' | 'list'>('register')

function useSelect(part: string): SelectContextValue {
  const context = React.useContext(SelectContext)
  if (!context) throw new Error(`${part} must be used inside <Select>`)
  return context
}

interface SelectProps {
  value?: string
  defaultValue?: string
  onValueChange?: (value: string) => void
  disabled?: boolean
  open?: boolean
  onOpenChange?: (open: boolean) => void
  /** 搜索框：`auto`（默认）在选项达到 8 个时显示；`true` 一直显示；`false` 不显示，敲字符时仍会唤出。 */
  searchable?: Searchable
  searchPlaceholder?: string
  /** 允许把输入的内容当作新值。 */
  allowCustom?: boolean
  children?: React.ReactNode
}

function Select({
  value: valueProp,
  defaultValue,
  onValueChange,
  disabled = false,
  open: openProp,
  onOpenChange,
  searchable = 'auto',
  searchPlaceholder = '搜索',
  allowCustom = false,
  children,
}: SelectProps) {
  const [innerValue, setInnerValue] = React.useState(defaultValue)
  const value = valueProp !== undefined ? valueProp : innerValue
  const [innerOpen, setInnerOpen] = React.useState(false)
  const open = openProp ?? innerOpen
  const [query, setQuery] = React.useState('')
  const [active, setActive] = React.useState<string | null>(null)
  const itemsRef = React.useRef(new Map<string, ItemRecord>())
  const [, rerender] = React.useReducer((count: number) => count + 1, 0)
  const listId = React.useId()

  const register = React.useCallback((itemValue: string, record: ItemRecord) => {
    const previous = itemsRef.current.get(itemValue)
    itemsRef.current.set(itemValue, record)
    if (!previous || previous.text !== record.text || previous.disabled !== record.disabled) rerender()
  }, [])
  const unregister = React.useCallback((itemValue: string) => {
    if (itemsRef.current.delete(itemValue)) rerender()
  }, [])

  const setOpen = (next: boolean) => {
    if (next && disabled) return
    if (next) {
      setQuery('')
      setActive(value || null)
    }
    if (openProp === undefined) setInnerOpen(next)
    onOpenChange?.(next)
  }
  const select = (next: string) => {
    if (valueProp === undefined) setInnerValue(next)
    if (next !== value) onValueChange?.(next)
    setOpen(false)
  }

  return (
    <SelectContext.Provider
      value={{
        value,
        disabled,
        open,
        setOpen,
        select,
        items: itemsRef.current,
        register,
        unregister,
        query,
        setQuery,
        active,
        setActive,
        listId,
        searchable,
        searchPlaceholder,
        allowCustom,
      }}
    >
      <PopoverPrimitive.Root open={open} onOpenChange={setOpen}>
        {children}
      </PopoverPrimitive.Root>
    </SelectContext.Provider>
  )
}

const SelectTrigger = React.forwardRef<
  HTMLButtonElement,
  React.ButtonHTMLAttributes<HTMLButtonElement> & { size?: 'sm' | 'default' }
>(({ className, children, size = 'default', disabled, onKeyDown, ...props }, ref) => {
  const context = useSelect('SelectTrigger')
  const showsPlaceholder = !context.value || (!context.items.has(context.value) && !context.allowCustom)
  return (
    <PopoverPrimitive.Trigger asChild>
      <button
        ref={ref}
        type="button"
        role="combobox"
        aria-haspopup="listbox"
        aria-expanded={context.open}
        aria-controls={context.open ? context.listId : undefined}
        disabled={context.disabled || disabled}
        data-placeholder={showsPlaceholder ? '' : undefined}
        className={cn(
          'flex w-full items-center justify-between gap-2 rounded-md border border-input bg-card px-3 text-sm text-foreground shadow-xs transition-colors',
          'data-[placeholder]:text-muted-foreground/70',
          'focus:outline-none focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/25',
          'disabled:cursor-not-allowed disabled:opacity-60',
          '[&>span]:line-clamp-1 [&>span]:text-left',
          size === 'sm' ? 'h-8 text-[0.8125rem]' : 'h-9',
          className
        )}
        {...props}
        onKeyDown={(event) => {
          onKeyDown?.(event)
          if (event.defaultPrevented || context.open) return
          // 回车在按下时就打开并拦掉默认动作，免得随后的点击又把它关上；空格走按钮自己的点击。
          if (event.key === 'ArrowDown' || event.key === 'ArrowUp' || event.key === 'Enter') {
            event.preventDefault()
            context.setOpen(true)
          }
        }}
      >
        {children}
        <ChevronDown className="size-4 shrink-0 opacity-50" aria-hidden />
      </button>
    </PopoverPrimitive.Trigger>
  )
})
SelectTrigger.displayName = 'SelectTrigger'

function SelectValue({ placeholder, className }: { placeholder?: React.ReactNode; className?: string }) {
  const context = useSelect('SelectValue')
  const record = context.value ? context.items.get(context.value) : undefined
  const content = record ? record.label : context.allowCustom && context.value ? context.value : placeholder
  return <span className={className}>{content}</span>
}

const ITEM_CLASS = cn(
  'relative flex w-full cursor-pointer select-none items-center rounded-md py-1.5 pl-2 pr-8 text-sm outline-none',
  'data-[highlighted]:bg-muted data-[highlighted]:text-foreground data-[state=checked]:font-medium data-[state=checked]:text-primary',
  'data-[disabled]:pointer-events-none data-[disabled]:opacity-50'
)

const SelectContent = React.forwardRef<
  HTMLDivElement,
  { className?: string; children?: React.ReactNode; align?: 'start' | 'center' | 'end' }
>(({ className, children, align = 'start' }, ref) => {
  const context = useSelect('SelectContent')
  const activeOptionId = context.active === null ? undefined : `${context.listId}-${encodeURIComponent(context.active)}`
  const listRef = React.useRef<HTMLDivElement | null>(null)
  const searchRef = React.useRef<HTMLInputElement>(null)
  // 选项少、没有显示搜索框时，敲一个字符就把搜索框唤出来。
  const [revealed, setRevealed] = React.useState(false)
  const searching = context.allowCustom || revealed || showsSearch(context.searchable, context.items.size)
  const { open, active, setActive, query } = context

  const optionValues = () =>
    Array.from(listRef.current?.querySelectorAll<HTMLElement>('[role="option"]:not([aria-disabled="true"])') ?? []).map(
      (element) => element.dataset.value ?? ''
    )

  React.useEffect(() => {
    if (!open) setRevealed(false)
  }, [open])
  React.useEffect(() => {
    if (revealed) searchRef.current?.focus()
  }, [revealed])
  // 高亮项被筛掉了（或者还没有）就落到第一项上。挂在列表的 ref 上而不是 effect 里：浮层比“打开”晚一拍才挂到页面，
  // 要等列表真的出来了再核对，否则会把“打开时高亮当前值”冲掉。只有需要时才改，不会循环。
  const ensureActive = () => {
    const values = optionValues()
    if (active === null || !values.includes(active)) setActive(values[0] ?? null)
  }
  React.useEffect(() => {
    if (!open || active === null) return
    listRef.current?.querySelector(`[role="option"][data-value="${CSS.escape(active)}"]`)?.scrollIntoView({ block: 'nearest' })
  }, [open, active, query])

  const onKeyDown = (event: React.KeyboardEvent) => {
    // 输入法选字时的回车和方向键归输入法。
    if (event.nativeEvent.isComposing) return
    const values = optionValues()
    const inSearch = event.target === searchRef.current
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      setActive(moveActive(values, active, event.key === 'ArrowDown' ? 1 : -1))
    } else if ((event.key === 'Home' || event.key === 'End') && !inSearch) {
      event.preventDefault()
      setActive(moveActive(values, active, event.key === 'Home' ? 'first' : 'last'))
    } else if (event.key === 'Enter') {
      event.preventDefault()
      if (active !== null && values.includes(active)) context.select(active)
    } else if (!searching && event.key.length === 1 && event.key !== ' ' && !event.ctrlKey && !event.metaKey && !event.altKey) {
      event.preventDefault()
      setRevealed(true)
      context.setQuery(event.key)
    }
  }

  const anyVisible = Array.from(context.items.values()).some((record) => matchesQuery(record.text, query))
  const custom = context.allowCustom ? customCandidate(query, Array.from(context.items.keys())) : null
  // 允许自填时，当前值可能不在列表里：单独列出来，免得看起来像什么都没选。
  const currentCustom =
    context.allowCustom && context.value && !context.items.has(context.value) && context.value !== custom && matchesQuery(context.value, query)
      ? context.value
      : null
  const customOption = (value: string, label: React.ReactNode, selected: boolean) => (
    <div
      key={`custom:${value}`}
      id={`${context.listId}-${encodeURIComponent(value)}`}
      role="option"
      aria-selected={selected}
      data-value={value}
      data-state={selected ? 'checked' : 'unchecked'}
      data-highlighted={active === value ? '' : undefined}
      className={ITEM_CLASS}
      onPointerMove={() => {
        if (active !== value) setActive(value)
      }}
      onClick={() => context.select(value)}
    >
      <span className="min-w-0 flex-1 break-all">{label}</span>
      {selected && (
        <span className="absolute right-2 flex size-4 items-center justify-center">
          <Check className="size-4" />
        </span>
      )}
    </div>
  )

  return (
    <>
      <ItemModeContext.Provider value="register">{children}</ItemModeContext.Provider>
      <PopoverPrimitive.Portal>
        <PopoverPrimitive.Content
          ref={ref}
          align={align}
          sideOffset={4}
          collisionPadding={8}
          onOpenAutoFocus={(event) => {
            event.preventDefault()
            ;(searchRef.current ?? listRef.current)?.focus()
          }}
          className={cn(
            'z-[60] flex min-w-[max(8rem,var(--radix-popover-trigger-width))] max-w-[min(32rem,calc(100vw-1rem))] flex-col overflow-hidden rounded-lg border border-border bg-popover text-popover-foreground shadow-lg outline-none',
            'data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
            className
          )}
        >
          {searching && (
            <div className="flex shrink-0 items-center gap-2 border-b border-border px-2.5">
              <Search className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
              <input
                ref={searchRef}
                value={query}
                onChange={(event) => context.setQuery(event.target.value)}
                onKeyDown={onKeyDown}
                placeholder={context.allowCustom ? `${context.searchPlaceholder}，或输入新值` : context.searchPlaceholder}
                aria-label="搜索选项"
                role="combobox"
                aria-expanded={open}
                aria-autocomplete="list"
                aria-controls={context.listId}
                aria-activedescendant={activeOptionId}
                autoComplete="off"
                spellCheck={false}
                className="h-8 min-w-0 flex-1 bg-transparent text-[0.8125rem] outline-none placeholder:text-muted-foreground/70"
              />
            </div>
          )}
          {/* 弹窗会拦住浮层里的滚轮和触摸滚动：在这里截住，列表才滚得动。 */}
          <div
            ref={(element) => {
              listRef.current = element
              if (element) ensureActive()
            }}
            id={context.listId}
            role="listbox"
            aria-activedescendant={activeOptionId}
            tabIndex={-1}
            onKeyDown={onKeyDown}
            onWheel={(event) => event.stopPropagation()}
            onTouchMove={(event) => event.stopPropagation()}
            className="scrollbar-thin max-h-[min(18rem,calc(var(--radix-popover-content-available-height)-3rem))] overflow-y-auto p-1 outline-none"
          >
            {currentCustom && customOption(currentCustom, currentCustom, true)}
            <ItemModeContext.Provider value="list">{children}</ItemModeContext.Provider>
            {custom && customOption(custom, <>使用“{custom}”</>, false)}
            {!anyVisible && !custom && !currentCustom && (
              <div className="px-2 py-3 text-center text-xs text-muted-foreground">没有匹配的选项</div>
            )}
          </div>
        </PopoverPrimitive.Content>
      </PopoverPrimitive.Portal>
    </>
  )
})
SelectContent.displayName = 'SelectContent'

interface SelectItemProps extends Omit<React.HTMLAttributes<HTMLDivElement>, 'value'> {
  value: string
  disabled?: boolean
  /** 搜索时用的文字；不传就取子内容里的文字。 */
  textValue?: string
}

const SelectItem = React.forwardRef<HTMLDivElement, SelectItemProps>(
  ({ className, children, value, disabled = false, textValue, ...props }, ref) => {
    const context = useSelect('SelectItem')
    const mode = React.useContext(ItemModeContext)
    const text = textValue ?? nodeText(children)
    const { register, unregister, items } = context

    React.useLayoutEffect(() => {
      if (mode !== 'register') return
      register(value, { label: children, text, disabled })
      return () => unregister(value)
      // 子内容每次渲染都是新对象，不放进依赖；文字没变就不用重新登记，下面那个 effect 负责换上最新的子内容。
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [mode, value, text, disabled, register, unregister])
    React.useLayoutEffect(() => {
      if (mode !== 'register') return
      const record = items.get(value)
      if (record) record.label = children
    })

    if (mode === 'register' || !matchesQuery(text, context.query)) return null
    const selected = context.value === value
    const active = context.active === value
    return (
      <div
        ref={ref}
        id={`${context.listId}-${encodeURIComponent(value)}`}
        role="option"
        aria-selected={selected}
        aria-disabled={disabled || undefined}
        data-value={value}
        data-state={selected ? 'checked' : 'unchecked'}
        data-highlighted={active ? '' : undefined}
        data-disabled={disabled ? '' : undefined}
        className={cn(ITEM_CLASS, className)}
        {...props}
        onPointerMove={() => {
          if (!disabled && !active) context.setActive(value)
        }}
        onClick={() => {
          if (!disabled) context.select(value)
        }}
      >
        <span className="min-w-0 flex-1 break-words">{children}</span>
        {selected && (
          <span className="absolute right-2 flex size-4 items-center justify-center">
            <Check className="size-4" />
          </span>
        )}
      </div>
    )
  }
)
SelectItem.displayName = 'SelectItem'

function SelectGroup({ className, children, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  const mode = React.useContext(ItemModeContext)
  if (mode === 'register') return <>{children}</>
  // 搜索后一个选项都不剩的分组整组不显示。
  return (
    <div role="group" className={cn('[&:not(:has([role=option]))]:hidden', className)} {...props}>
      {children}
    </div>
  )
}

function SelectLabel({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  const mode = React.useContext(ItemModeContext)
  if (mode === 'register') return null
  return <div className={cn('px-2 py-1.5 text-xs font-semibold text-muted-foreground', className)} {...props} />
}

function SelectSeparator({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  const context = useSelect('SelectSeparator')
  const mode = React.useContext(ItemModeContext)
  if (mode === 'register' || context.query.trim()) return null
  return <div aria-hidden className={cn('-mx-1 my-1 h-px bg-border', className)} {...props} />
}

export {
  Select,
  SelectGroup,
  SelectValue,
  SelectTrigger,
  SelectContent,
  SelectLabel,
  SelectItem,
  SelectSeparator,
}
