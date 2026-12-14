import * as DialogPrimitive from '@radix-ui/react-dialog'
import { ArrowRight, Compass, Globe, LogOut, Moon, Search, Sun } from 'lucide-react'
import { useEffect, useId, useMemo, useState, type ReactNode } from 'react'
import { useNavigate } from 'react-router'
import { useAuth } from '../lib/auth-context.tsx'
import { useI18n } from '../lib/i18n.tsx'
import type { RoutePageDef, Surface } from '../lib/types.ts'

interface PaletteItem {
  readonly id: string
  readonly kind: 'route' | 'action'
  readonly label: string
  readonly meta: string
  readonly keywords: string
  readonly icon: ReactNode
  readonly onExecute: () => void
}

export interface CommandPaletteProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly surface: Surface
  readonly sections: readonly {
    readonly id: string
    readonly name: string
    readonly pages: readonly RoutePageDef[]
  }[]
}

export function CommandPalette({ open, onOpenChange, surface, sections }: CommandPaletteProps) {
  const navigate = useNavigate()
  const { locale, t, tPage, tSection } = useI18n()
  const { theme, setTheme, setLanguage, logout } = useAuth()
  const [query, setQuery] = useState('')
  const [activeIndex, setActiveIndex] = useState(0)
  const listId = useId()

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        onOpenChange(!open)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [open, onOpenChange])

  const allItems = useMemo<PaletteItem[]>(() => {
    const routeItems: PaletteItem[] = sections.flatMap((section) => {
      const secTitle = tSection(surface, section.id, section.name)
      return section.pages.map((page) => {
        const pageTitle = tPage(surface, page.id, page.name)
        return {
          id: `route:${page.route}`,
          kind: 'route' as const,
          label: pageTitle,
          meta: secTitle,
          keywords: `${pageTitle} ${page.name} ${secTitle} ${page.route} ${page.id}`,
          icon: <Compass className="size-4 text-muted" aria-hidden="true" />,
          onExecute: () => {
            onOpenChange(false)
            void navigate(page.route)
          },
        }
      })
    })

    const quickActions: PaletteItem[] = [
      {
        id: 'action:theme',
        kind: 'action',
        label: theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark'),
        meta: t('shell.quickActions'),
        keywords: `theme light dark ${t('shell.switchTheme')}`,
        icon: theme === 'dark' ? <Sun className="size-4 text-muted" aria-hidden="true" /> : <Moon className="size-4 text-muted" aria-hidden="true" />,
        onExecute: () => {
          setTheme(theme === 'dark' ? 'light' : 'dark')
          onOpenChange(false)
        },
      },
      {
        id: 'action:locale',
        kind: 'action',
        label: locale === 'en' ? 'العربية' : 'English',
        meta: t('shell.switchLanguage'),
        keywords: 'language locale arabic english العربية',
        icon: <Globe className="size-4 text-muted" aria-hidden="true" />,
        onExecute: () => {
          setLanguage(locale === 'en' ? 'ar' : 'en')
          onOpenChange(false)
        },
      },
      {
        id: 'action:logout',
        kind: 'action',
        label: t('shell.signOut'),
        meta: t('shell.quickActions'),
        keywords: `logout sign out ${t('shell.signOut')}`,
        icon: <LogOut className="size-4 text-muted" aria-hidden="true" />,
        onExecute: () => {
          onOpenChange(false)
          void logout().then(() => navigate('/login'))
        },
      },
    ]

    return [...routeItems, ...quickActions]
  }, [sections, surface, tSection, tPage, navigate, onOpenChange, theme, setTheme, locale, setLanguage, logout, t])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return allItems.slice(0, 40)
    return allItems.filter(item => item.keywords.toLowerCase().includes(q)).slice(0, 50)
  }, [allItems, query])

  return (
    <DialogPrimitive.Root
      open={open}
      onOpenChange={(next) => {
        onOpenChange(next)
        if (!next) setQuery('')
        else setActiveIndex(0)
      }}
    >
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content className="ds-palette" aria-label={t('shell.searchShortcut')}>
          <DialogPrimitive.Title className="sr-only">{t('shell.searchShortcut')}</DialogPrimitive.Title>
          <div className="flex items-center gap-3 px-4 py-3 border-b border-line">
            <Search className="size-4 text-muted shrink-0" aria-hidden="true" />
            <input
              type="text"
              value={query}
              onChange={(e) => {
                setQuery(e.target.value)
                setActiveIndex(0)
              }}
              onKeyDown={(e) => {
                if (e.key === 'ArrowDown') {
                  e.preventDefault()
                  setActiveIndex(prev => (filtered.length === 0 ? 0 : (prev + 1) % filtered.length))
                } else if (e.key === 'ArrowUp') {
                  e.preventDefault()
                  setActiveIndex(prev => (filtered.length === 0 ? 0 : (prev - 1 + filtered.length) % filtered.length))
                } else if (e.key === 'Enter' && filtered[activeIndex]) {
                  e.preventDefault()
                  filtered[activeIndex]!.onExecute()
                }
              }}
              placeholder={t('shell.searchPlaceholder')}
              aria-label={t('shell.searchPlaceholder')}
              aria-controls={filtered.length > 0 ? listId : undefined}
              className="w-full bg-transparent text-text text-[14px] leading-[22px] outline-none"
              autoFocus
            />
          </div>

          {filtered.length === 0 ? (
            <div className="px-4 py-8 text-center text-[14px] leading-[22px] text-muted">
              {t('shell.noSearchMatches')}
            </div>
          ) : (
            <ul
              id={listId}
              role="listbox"
              aria-label={t('shell.searchShortcut')}
              className="max-h-80 overflow-y-auto p-2 m-0 list-none space-y-1"
            >
              {filtered.map((item, idx) => {
                const active = idx === activeIndex
                return (
                  <li key={item.id} role="none">
                    <button
                      type="button"
                      role="option"
                      aria-selected={active}
                      onClick={item.onExecute}
                      className={`w-full flex items-center justify-between gap-3 rounded-control px-3 py-2 text-start text-[14px] leading-[22px] cursor-pointer ${
                        active ? 'bg-accent-soft text-accent' : 'text-text hover:bg-subtle'
                      }`}
                    >
                      <span className="flex items-center gap-3 min-w-0 flex-1">
                        {item.icon}
                        <span className="truncate font-medium">{item.label}</span>
                      </span>
                      <span className="flex items-center gap-2 shrink-0 text-[12px] text-muted">
                        <span>{item.meta}</span>
                        <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
                      </span>
                    </button>
                  </li>
                )
              })}
            </ul>
          )}

          <div className="px-4 py-2 border-t border-line bg-subtle text-[12px] leading-[18px] text-muted">
            {t('shell.searchHint')}
          </div>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
