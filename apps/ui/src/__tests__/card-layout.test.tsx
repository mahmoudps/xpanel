import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ScrollRegion } from '../components/ScrollRegion.tsx'
import { StatStrip } from '../components/StatStrip.tsx'
import { StatusSummary, type StatusItem } from '../components/StatusSummary.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

describe('StatStrip', () => {
  it('has only full rows: the columns divide the cards at every width', () => {
    for (let count = 1; count <= 12; count++) {
      const html = renderToStaticMarkup(
        <StatStrip items={Array.from({ length: count }, (_, i) => ({ id: String(i), label: `Card ${i}`, value: i }))} />,
      )
      const columns = [...(html.match(/<dl [^>]*class="([^"]*)"/)?.[1] ?? '').matchAll(/grid-cols-(\d+)/g)].map(match => Number(match[1]))
      expect(columns.filter(number => count % number !== 0), `${count} cards`).toEqual([])
    }
  })
})

describe('ScrollRegion', () => {
  it('is a named region the keyboard can reach and scroll', () => {
    const html = renderToStaticMarkup(<ScrollRegion label="Recent activity"><ul /></ScrollRegion>)
    expect(html).toContain('role="region"')
    expect(html).toContain('aria-label="Recent activity"')
    expect(html).toContain('tabindex="0"')
  })
})

describe('StatusSummary', () => {
  const render = (items: readonly StatusItem[]) => renderToStaticMarkup(<I18nProvider><StatusSummary items={items} healthyLabel="Running" /></I18nProvider>)
  const rows = (html: string) => [...html.matchAll(/data-status-row="([^"]+)"/g)].map(match => match[1])
  const nginx: StatusItem = { id: 'nginx', label: 'nginx', tone: 'ok', state: 'Active', detail: 'nginx.service' }

  it('puts what needs attention first, the worst before a warning, and explains it', () => {
    const html = render([
      nginx,
      { id: 'cron', label: 'cron', tone: 'warn', state: 'Inactive' },
      { id: 'mariadb', label: 'MariaDB', tone: 'bad', state: 'Failed', reason: 'Exited with code 1' },
    ])
    expect(rows(html)).toEqual(['attention', 'healthy'])
    expect(html.indexOf('MariaDB')).toBeLessThan(html.indexOf('cron'))
    expect(html).toContain('Exited with code 1')
    expect(html).toContain('nginx.service')
  })

  it('never counts a state nobody checked as healthy, and names it', () => {
    const html = render([
      nginx,
      { id: 'redis', label: 'Redis', tone: 'neutral', state: 'Not installed' },
      { id: 'dovecot', label: 'Dovecot', tone: 'neutral', state: 'Not checked' },
      { id: 'postfix', label: 'Postfix', tone: 'neutral', state: 'Not installed' },
    ])
    expect(rows(html)).toEqual(['state-Not installed', 'state-Not checked', 'healthy'])
    expect(html.slice(html.indexOf('data-status-row="healthy"'))).not.toMatch(/Redis|Dovecot|Postfix/)
  })

  it('shows one row when everything is healthy', () => {
    expect(rows(render([nginx]))).toEqual(['healthy'])
    expect(render([nginx])).toContain('Running')
  })
})
