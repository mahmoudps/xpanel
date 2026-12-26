import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it } from 'vitest'
import { LiveReadState } from '../components/LiveReadState.tsx'
import { PageHeader } from '../components/PageHeader.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { PageReadsContext } from '../lib/page-reads.ts'
import type { CapabilityState } from '../lib/types.ts'

function states(fails: boolean, header: CapabilityState) {
  const html = renderToStaticMarkup(
    <MemoryRouter><I18nProvider>
      <PageReadsContext value={{ fails, report: () => {} }}>
        <PageHeader title="Files" breadcrumbs={[]} statusPill={<LiveReadState state={header} />} />
        <LiveReadState state="verified" />
      </PageReadsContext>
    </I18nProvider></MemoryRouter>,
  )
  return Array.from(html.matchAll(/data-capability-state="([^"]+)"/g), match => match[1])
}

describe('the state in a page header', () => {
  it('is not "Verified" while a read of the page fails', () => {
    expect(states(false, 'verified')).toEqual(['verified', 'verified'])
    expect(states(true, 'verified')).toEqual(['unavailable', 'verified'])
    expect(states(true, 'host-gated')).toEqual(['host-gated', 'verified'])
  })

  it('is not a good state of the page itself either', () => {
    const header = (fails: boolean, tone: 'ok' | 'bad') => renderToStaticMarkup(
      <MemoryRouter><I18nProvider>
        <PageReadsContext value={{ fails, report: () => {} }}>
          <PageHeader title="Files" breadcrumbs={[]} statusPill={<StatusBadge tone={tone} label="Clean" />} />
        </PageReadsContext>
      </I18nProvider></MemoryRouter>,
    )
    expect(header(false, 'ok')).toContain('Clean')
    expect(header(true, 'ok')).not.toContain('Clean')
    expect(header(true, 'ok')).toContain('Unavailable')
    expect(header(true, 'bad')).toContain('Clean')
  })
})
