import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { Card, CardBody, CardHeader } from '../components/Card.tsx'
import { EmptyState } from '../components/EmptyState.tsx'
import { ErrorState } from '../components/ErrorState.tsx'
import { LiveFormNotice } from '../components/LiveFormNotice.tsx'
import { LiveReadState } from '../components/LiveReadState.tsx'
import { PageHeader } from '../components/PageHeader.tsx'
import { TableSkeleton } from '../components/Skeleton.tsx'
import { Sparkline } from '../components/Sparkline.tsx'
import { StatStrip } from '../components/StatStrip.tsx'
import { ToastProvider, unanswered } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

function render(node: ReactNode, language = 'en') {
  if (language === 'ar') vi.stubGlobal('window', { location: { search: '?lang=ar' } })
  return renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)
}

afterEach(() => { vi.unstubAllGlobals() })

describe('shared content states', () => {
  it('omits only a single unlinked breadcrumb repeating the page title', () => {
    const header = (label: string, to?: string) => render(
      <MemoryRouter><PageHeader title="Inbox" breadcrumbs={[{ label, to }]} /></MemoryRouter>,
    )
    expect(header('Inbox')).not.toContain('<nav')
    expect(header('Inbox').match(/Inbox/g)).toHaveLength(1)
    expect(header('Account')).toContain('<nav')
    expect(header('Inbox', '/mail/inbox')).toContain('href="/mail/inbox"')
  })

  it('keeps the breadcrumb target, capability detail and current heading distinct', () => {
    const html = render(<MemoryRouter><PageHeader
      title="Mail queue"
      breadcrumbs={[{ label: 'Server', to: '/whm' }, { label: 'Mail queue' }]}
      statusPill={<LiveReadState state="host-gated" detail="Mail service required" />}
      primaryAction={{ label: 'Check queue', disabled: true, onClick: vi.fn() }}
    /></MemoryRouter>)
    expect(html).toContain('href="/whm"')
    expect(html).toContain('aria-current="page"')
    expect(html.match(/<h1\b/g)).toHaveLength(1)
    expect(html).toContain('data-capability-state="host-gated"')
    expect(html).toContain('Mail service required')
    expect(html).toContain('disabled=""')
  })

  it('keeps the empty state specific to the card and renders only supplied actions', () => {
    const html = render(<Card><CardHeader title="Reports" /><CardBody>
      <EmptyState title="No reports" description="No entries match the filter." />
    </CardBody></Card>)
    expect(html).toContain('<h2')
    expect(html).toContain('role="status"')
    expect(html).toContain('No entries match the filter.')
    expect(html).not.toContain('<button')
    expect(render(<EmptyState title="No results" action={<button>Clear</button>} />)).toContain('<button>Clear</button>')
  })

  it('associates the supplied retry with the failure and explains uncertain outcomes only once', () => {
    const retry = vi.fn()
    const html = render(<ErrorState message="Unavailable" unknownOutcome onRetry={retry} />)
    const target = /aria-describedby="([^"]+)"/.exec(html)?.[1]
    expect(html).toContain(`id="${target}"`)
    expect(html).toContain('Outcome unverified')
    expect(html.match(/Review the current server state/g)).toHaveLength(1)
    expect(retry).not.toHaveBeenCalled()
  })

  it('explains in Arabic that loading the latest values discards local edits', () => {
    const discard = vi.fn()
    expect(render(<LiveFormNotice form={{ changedUnderneath: false, discard }} />)).toBe('')
    const html = render(<LiveFormNotice form={{ changedUnderneath: true, discard }} />, 'ar')
    expect(html).toContain('تغيّرت هذه الإعدادات')
    expect(html).toContain('تجاهل التعديلات')
    expect(html).toContain('aria-describedby=')
    expect(discard).not.toHaveBeenCalled()
  })

  it('announces table loading once, outside the busy placeholders', () => {
    const html = render(<TableSkeleton rows={3} columns={4} />)
    expect(html.match(/role="status"/g)).toHaveLength(1)
    expect(html).toMatch(/Loading\.\.\.<\/span><div aria-busy="true">/)
    expect(html).toContain('aria-hidden="true"')
    expect(html).not.toContain('Nothing here yet')
  })

  it('preserves zero measurements and associates their labels, values and chart ranges', () => {
    const html = render(<StatStrip items={[{ id: 'events', label: 'Events', value: 0, sparkline: [9, 12, 0] }]} />)
    expect(html).toContain('<dl data-ds-kpi-strip="true"')
    expect(html).toContain('<dt')
    expect(html).toContain('<dd')
    expect(html).toContain('data-ds-metric="true">0<')
    expect(html).toContain('First 9, last 0, low 0, high 12')
    expect(render(<StatStrip items={[]} />)).toBe('')
  })

  it('draws a single point and centers a constant series, preserving ASCII values in Arabic', () => {
    const single = render(<Sparkline label="Memory" values={[4]} width={100} height={40} />)
    expect(single).toContain('<circle cx="50" cy="20"')
    expect(single).not.toContain('<polyline')
    const flat = render(<Sparkline label="الذاكرة" values={[4, 4]} width={100} height={40} />, 'ar')
    expect(flat).toContain('القيمة الأولى 4')
    expect(flat).toContain('points="3.0,20.0 97.0,20.0"')
    expect(flat).not.toMatch(/[٠-٩۰-۹]/)
  })

  it('reports an unavailable series instead of inventing points or drawing through gaps', () => {
    for (const values of [[], [NaN], [1, Infinity, 4]]) {
      const html = render(<Sparkline label="Load" values={values} />)
      expect(html).toContain('role="img"')
      expect(html).toContain('Load · Unavailable')
      expect(html).not.toContain('<svg')
    }
  })

  it('mounts a quiet announcement region before the first notification', () => {
    const html = render(<ToastProvider><main /></ToastProvider>)
    expect(html).toContain('aria-live="polite"')
    expect(html).not.toContain('role="alert"')
    expect(html).not.toContain('<button')
  })

  it('drops the errors the person has acted after, and only those', () => {
    const shown = [
      { tone: 'bad', at: 30 }, { tone: 'ok', at: 10 }, { tone: 'warn', at: 10 }, { tone: 'bad', at: 5 },
    ] as const
    expect(unanswered(shown, 20)).toEqual([shown[0], shown[1]])
    expect(unanswered(shown, 1)).toBe(shown)
  })
})
