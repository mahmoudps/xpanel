import * as Dialog from '@radix-ui/react-dialog'
import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from 'react'
import { useLocation, useNavigationType } from 'react-router'
import { useI18n } from '../lib/i18n.tsx'

const narrow = () => window.matchMedia('(max-width: 959px)')

function subscribe(listener: () => void) {
  const breakpoint = narrow()
  breakpoint.addEventListener('change', listener)
  return () => breakpoint.removeEventListener('change', listener)
}

export function useNarrowLayout() {
  return useSyncExternalStore(subscribe, () => narrow().matches, () => false)
}

export function useNavigationDrawer() {
  const trigger = useRef<HTMLButtonElement>(null)
  const [opened, setOpen] = useState(false)
  const mobile = useNarrowLayout()
  const { pathname, search, hash } = useLocation()
  useLayoutEffect(() => {
    const button = trigger.current
    const panelId = button?.getAttribute('aria-controls')
    if (mobile && panelId && document.getElementById(panelId)?.contains(document.activeElement)) {
      button?.focus({ preventScroll: true })
    }
  }, [mobile])
  useEffect(() => setOpen(false), [mobile, pathname, search, hash])
  return { open: opened && mobile, setOpen, mobile, trigger }
}

/**
 * Opens a page at its start. Back, forward and a reload keep the place the browser remembers, and a
 * hash names its own place.
 */
export function usePageStart(page: string) {
  const { hash } = useLocation()
  const type = useNavigationType()
  const shown = useRef(page)
  useLayoutEffect(() => {
    if (shown.current === page) return
    shown.current = page
    if (type !== 'POP' && !hash) window.scrollTo({ top: 0, behavior: 'instant' })
  }, [page, hash, type])
}

/**
 * Scrolls a long navigation, never the document, to the entry of the current page: its section comes
 * to the top, and an entry without a section moves only when it is out of view.
 */
export function revealCurrentEntry(scroller: HTMLElement) {
  const entry = scroller.querySelector<HTMLElement>('[aria-current]')
  if (!entry) return
  const view = scroller.getBoundingClientRect()
  const current = entry.getBoundingClientRect()
  const section = entry.closest('[data-nav-section]')?.getBoundingClientRect()
  if (section) {
    // A section longer than the view gives its place to the entry itself.
    const start = current.bottom - section.top > view.height ? current.top : section.top
    scroller.scrollTop += start - view.top
  } else if (current.top < view.top || current.bottom > view.bottom) {
    scroller.scrollTop += current.top - view.top - (view.height - current.height) / 2
  }
}

// Keep a single navigation tree. Only an open phone drawer is modal.
export function NavigationDrawer({ children, open, onOpenChange, trigger, backdrop, id, className }: {
  readonly children: ReactNode
  readonly id: string
  readonly className: string
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly trigger: RefObject<HTMLButtonElement | null>
  readonly backdrop: string
}) {
  const { t } = useI18n()
  const panel = (
    <div id={id} className={className} data-open={open ? 'true' : 'false'}>
      {open && <Dialog.Title className="sr-only">{t('shell.primaryNav')}</Dialog.Title>}
      <div className={`${className}__view`}>{children}</div>
    </div>
  )
  if (!open) return panel
  return (
    <Dialog.Root open onOpenChange={onOpenChange}>
      <Dialog.Overlay className={backdrop} />
      <Dialog.Content
        asChild
        aria-describedby={undefined}
        onCloseAutoFocus={event => {
          event.preventDefault()
          // A rail link can already have moved focus to the selected group. On a
          // switch to desktop the opener disappears, so use visible navigation.
          if (document.activeElement !== document.body) return
          const button = trigger.current
          if (button?.getClientRects().length) {
            button.focus({ preventScroll: true })
            return
          }
          const rail = document.getElementById(id)
          const target = rail?.querySelector<HTMLElement>('nav a[aria-current], nav button[aria-current]')
            ?? rail?.querySelector<HTMLElement>('nav a, nav button')
          if (target?.getClientRects().length) target.focus()
          else document.querySelector<HTMLElement>('[aria-keyshortcuts~="Control+K"]')?.focus({ preventScroll: true })
        }}
      >
        {panel}
      </Dialog.Content>
    </Dialog.Root>
  )
}
