import * as DialogPrimitive from '@radix-ui/react-dialog'
import { ArrowRight, Compass, Globe, KeyRound, List, LogOut, Moon, Search, Sun, X } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useNavigate } from 'react-router'
import { useAuth } from '../lib/auth-context.tsx'
import { formatNumber } from '../lib/formatters.ts'
import { ACCOUNT_PASSWORD_ROUTE, passwordSettingsRoute } from '../lib/password-settings.ts'
import { pageLabel, useI18n } from '../lib/i18n.tsx'
import { matchesToolSearch, normalizeToolSearch } from '../lib/tool-search.ts'
import type { RoutePageDef, Surface } from '../lib/types.ts'
import { IsolatedText } from './Bdi.tsx'

interface PaletteItem {
  readonly id: string
  readonly label: string
  readonly meta: string
  readonly keywords: string
  readonly icon: ReactNode
  readonly onExecute: () => void
}

export interface CommandPaletteProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly onSignOut?: () => void
  readonly surface: Surface
  readonly routeForPage?: (surface: Surface, route: string) => string
  readonly sections: readonly {
    readonly id: string
    readonly name: string
    readonly pages: readonly RoutePageDef[]
  }[]
}

// Exact labels and paths precede prefix matches, then other matches in menu order.
export function filterPaletteItems<T extends Pick<PaletteItem, 'id' | 'label' | 'meta' | 'keywords'>>(
  items: readonly T[], query: string,
): readonly T[] {
  const raw = query.trim().toLowerCase()
  if (!raw) return items
  const needle = normalizeToolSearch(raw)
  const exact: T[] = []
  const prefixes: T[] = []
  const rest: T[] = []
  for (const item of items) {
    if (!matchesToolSearch(`${item.label} ${item.meta} ${item.keywords}`, raw)) continue
    const label = normalizeToolSearch(item.label)
    if (item.id === `route:${raw}` || label === needle) exact.push(item)
    else if (label.startsWith(needle)) prefixes.push(item)
    else rest.push(item)
  }
  return [...exact, ...prefixes, ...rest]
}

export function CommandPalette(props: CommandPaletteProps) {
  const { open, onOpenChange } = props
  const { t } = useI18n()
  const previous = useRef<HTMLElement | null>(null)

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey) return
      if (!(event.ctrlKey || event.metaKey) || (event.code !== 'KeyK' && event.key.toLowerCase() !== 'k')) return
      event.preventDefault()
      if (!open && document.querySelector('dialog[open], [role="dialog"], [role="alertdialog"]')) return
      if (!event.repeat) onOpenChange(!open)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, onOpenChange])

  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content
          className="ds-palette"
          onOpenAutoFocus={() => {
            const active = document.activeElement
            previous.current = active instanceof HTMLElement && active !== document.body ? active : null
          }}
          onCloseAutoFocus={event => {
            // The trigger belongs to the shell. A shortcut can also originate in an editor.
            event.preventDefault()
            if (document.activeElement !== document.body) return
            const target = previous.current
            if (target?.isConnected && target.getClientRects().length) target.focus({ preventScroll: true })
            else document.querySelector<HTMLElement>('[aria-keyshortcuts~="Control+K"]')?.focus({ preventScroll: true })
          }}
        >
          <DialogPrimitive.Title className="sr-only">{t('shell.searchShortcut')}</DialogPrimitive.Title>
          <PaletteSearch {...props} />
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}

// Query and selection live inside the portal so every opening starts a fresh search.
function PaletteSearch({ surface, sections, routeForPage, onOpenChange, onSignOut }: CommandPaletteProps) {
  const navigate = useNavigate()
  const { locale, offeredLocales, t, tPage, tSection, ensureCatalog } = useI18n()
  const { me, theme, setTheme, density, setDensity, setLanguage, logout } = useAuth()
  const passwordRoute = passwordSettingsRoute(surface, me)
  const [query, setQuery] = useState('')
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const search = useRef<HTMLInputElement>(null)
  const selectedRef = useRef<HTMLLIElement>(null)
  const listId = useId()
  const nextLanguage = locale === 'en' ? 'ar' : 'en'
  // The search also matches the other language's page names; their catalog loads on opening.
  useEffect(() => ensureCatalog(nextLanguage), [nextLanguage, ensureCatalog])

  const items = useMemo<PaletteItem[]>(() => {
    const routes: PaletteItem[] = sections.flatMap(section => {
      const meta = tSection(surface, section.id, section.name)
      return section.pages.map(page => ({
        id: `route:${page.route}`,
        label: tPage(surface, page.id, page.name),
        meta,
        keywords: `${page.name} ${page.route} ${page.id} ${section.name} ${pageLabel(nextLanguage, surface, page.id) ?? ''}`,
        icon: <Compass className="size-4" aria-hidden="true" />,
        onExecute: () => void navigate(routeForPage?.(surface, page.route) ?? page.route),
      }))
    })
    const nextTheme = theme === 'dark' ? 'light' : 'dark'
    const nextDensity = density === 'compact' ? 'comfortable' : 'compact'
    const actions: PaletteItem[] = []
    if (passwordRoute === ACCOUNT_PASSWORD_ROUTE) {
      actions.push({
        id: `route:${passwordRoute}`,
        label: t('shell.changePassword'),
        meta: t('shell.accountMenu'),
        keywords: `change password ${passwordRoute}`,
        icon: <KeyRound className="size-4" aria-hidden="true" />,
        onExecute: () => void navigate(passwordRoute),
      })
    }
    actions.push(
      {
        id: 'action:theme',
        label: nextTheme === 'light' ? t('shell.themeLight') : t('shell.themeDark'),
        meta: t('shell.quickActions'),
        keywords: `theme ${nextTheme} ${t('shell.switchTheme')}`,
        icon: nextTheme === 'light' ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />,
        onExecute: () => setTheme(nextTheme),
      },
      {
        id: 'action:density',
        label: nextDensity === 'compact' ? t('shell.densityCompact') : t('shell.densityComfortable'),
        meta: t('shell.quickActions'),
        keywords: `density ${nextDensity} ${t('shell.switchDensity')}`,
        icon: <List className="size-4" aria-hidden="true" />,
        onExecute: () => setDensity(nextDensity),
      },
    )
    const offered = offeredLocales.find(entry => entry.tag === nextLanguage)
    if (offered) {
      actions.push({
        id: 'action:locale',
        label: offered.nativeName,
        meta: t('shell.switchLanguage'),
        keywords: `language locale ${offered.name} ${nextLanguage}`,
        icon: <Globe className="size-4" aria-hidden="true" />,
        onExecute: () => setLanguage(nextLanguage),
      })
    }
    actions.push({
      id: 'action:logout',
      label: t('shell.signOut'),
      meta: t('shell.quickActions'),
      keywords: 'logout sign out',
      icon: <LogOut className="size-4 rtl:-scale-x-100" aria-hidden="true" />,
      onExecute: onSignOut ?? (() => void logout().then(() => navigate('/login'))),
    })
    return [...routes, ...actions]
  }, [sections, surface, passwordRoute, routeForPage, tSection, tPage, navigate, theme, setTheme, density, setDensity, locale, offeredLocales, setLanguage, logout, onSignOut, t])

  const filtered = useMemo(() => filterPaletteItems(items, query), [items, query])
  const activeIndex = Math.max(0, filtered.findIndex(item => item.id === selectedId))
  const active = filtered[activeIndex]
  const count = formatNumber(filtered.length, locale)
  useLayoutEffect(() => {
    selectedRef.current?.scrollIntoView({ block: 'nearest' })
  }, [active?.id, activeIndex, query])

  const execute = (item: PaletteItem) => {
    onOpenChange(false)
    item.onExecute()
  }

  return (
    <>
      <div className="flex items-center shrink-0 gap-2 ps-4 pe-2 py-2 border-b border-line">
        <Search className="size-4 text-muted shrink-0" aria-hidden="true" />
        <input
          ref={search}
          type="text"
          role="combobox"
          autoComplete="off"
          spellCheck={false}
          dir="auto"
          value={query}
          onChange={event => {
            setQuery(event.target.value)
            setSelectedId(null)
          }}
          onKeyDown={event => {
            if (event.nativeEvent.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || !active) return
            if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
              event.preventDefault()
              const step = event.key === 'ArrowDown' ? 1 : -1
              setSelectedId(filtered[(activeIndex + step + filtered.length) % filtered.length]!.id)
            } else if (event.key === 'PageDown' || event.key === 'PageUp') {
              event.preventDefault()
              const row = selectedRef.current
              const size = row?.offsetHeight ? Math.max(1, Math.floor((row.parentElement?.clientHeight ?? 0) / row.offsetHeight)) : 1
              const index = activeIndex + (event.key === 'PageDown' ? size : -size)
              setSelectedId(filtered[Math.max(0, Math.min(index, filtered.length - 1))]!.id)
            } else if (event.key === 'Enter') {
              event.preventDefault()
              if (!event.repeat) execute(active)
            }
          }}
          placeholder={t('shell.searchPlaceholder')}
          aria-label={t('shell.searchPlaceholder')}
          aria-autocomplete="list"
          aria-expanded={Boolean(active)}
          aria-controls={listId}
          aria-activedescendant={active ? `${listId}-${activeIndex}` : undefined}
          className="min-w-0 flex-1 min-h-11 rounded-control bg-transparent text-text text-[16px] leading-6"
        />
        {query && (
          <button
            type="button"
            className="min-h-11 min-w-11 shrink-0 px-2 rounded-control text-[13px] font-medium text-accent hover:bg-accent-soft"
            onClick={() => {
              setQuery('')
              setSelectedId(null)
              search.current?.focus({ preventScroll: true })
            }}
          >
            {t('common.clear')}
          </button>
        )}
        <DialogPrimitive.Close className="grid size-11 shrink-0 place-items-center rounded-control text-text-2 hover:bg-subtle" aria-label={t('common.close')}>
          <X className="size-4" aria-hidden="true" />
        </DialogPrimitive.Close>
      </div>
      <ul
        id={listId}
        role="listbox"
        aria-label={t('shell.searchShortcut')}
        hidden={!active}
        className="min-h-0 overflow-y-auto overscroll-contain p-2 list-none space-y-1 scroll-py-2"
      >
        {filtered.map((item, index) => {
          const selected = index === activeIndex
          return (
            <li
              key={item.id}
              id={`${listId}-${index}`}
              ref={selected ? selectedRef : null}
              role="option"
              aria-selected={selected}
              onMouseDown={event => event.preventDefault()}
              onPointerMove={event => {
                if (event.pointerType === 'mouse' && !selected) setSelectedId(item.id)
              }}
              onClick={() => execute(item)}
              className={`flex min-h-11 items-center gap-3 rounded-control px-3 py-2 text-start cursor-pointer ${
                selected ? 'bg-accent-soft text-accent' : 'text-text hover:bg-subtle'
              }`}
            >
              <span className="shrink-0">{item.icon}</span>
              <span className="min-w-0 flex-1 wrap-anywhere">
                <span className="block text-[14px] leading-[var(--ds-lh-14)] font-medium"><bdi>{item.label}</bdi></span>
                <span className="block text-[12px] leading-[var(--ds-lh-12)] text-text-2"><bdi>{item.meta}</bdi></span>
              </span>
              <span className="size-4 shrink-0">{selected && <ArrowRight className="size-4 rtl:-scale-x-100" aria-hidden="true" />}</span>
            </li>
          )
        })}
      </ul>
      <div className={`shrink-0 flex flex-wrap items-center gap-x-4 gap-y-1 px-4 ${active ? 'py-2 border-t border-line bg-subtle' : 'py-6 justify-center'}`}>
        <div role="status" aria-atomic="true" className={active
          ? 'text-[13px] leading-[var(--ds-lh-13)] text-text-2 tabular-nums'
          : 'text-center text-[14px] leading-[var(--ds-lh-14)] text-text-2'}>
          {active
            ? <IsolatedText text={t('shell.searchResultCount', { count })} tokens={[count]} />
            : t('shell.noSearchMatches')}
        </div>
        <DialogPrimitive.Description className={`sr-only text-[12px] leading-[var(--ds-lh-12)] text-text-2 ${active ? 'sm:not-sr-only sm:ms-auto' : ''}`}>
          <IsolatedText text={t('shell.searchHint')} tokens={['Enter', 'Escape']} />
        </DialogPrimitive.Description>
      </div>
    </>
  )
}
