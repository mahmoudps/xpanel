import { renderToStaticMarkup } from 'react-dom/server'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { AppShell } from '../components/AppShell.tsx'
import { IsolatedText } from '../components/Bdi.tsx'
import { DataTable } from '../components/DataTable.tsx'
import { Pagination } from '../components/Pagination.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

vi.mock('../lib/auth-context.tsx', () => ({
  useAuth: () => ({
    surface: 'xwhm',
    context: { branding: {} },
    principal: { login: 'operator' },
    me: { principal: { kind: 'root' }, impersonation: { issuer: 'owner', target: 'operator' } },
    canAccessPage: (page: { id: string }) => page.id === 'jobs',
    wsStatus: 'reconnecting',
  }),
}))

describe('shared navigation controls', () => {
  it('exposes a focusable skip target, the current authorized link and the actual connection state', () => {
    const html = renderToStaticMarkup(
      <MemoryRouter initialEntries={['/whm/jobs']}>
        <I18nProvider><AppShell>Workspace</AppShell></I18nProvider>
      </MemoryRouter>,
    )
    expect(html).toContain('href="#main-content"')
    expect(html).toMatch(/<main[^>]*id="main-content"[^>]*tabindex="-1"/i)
    const navigation = html.match(/<nav\b[^>]*>(.*?)<\/nav>/s)?.[1] ?? ''
    expect(navigation.match(/<a\b/g)).toHaveLength(1)
    expect(navigation).toContain('href="/whm/jobs"')
    expect(navigation).toContain('aria-current="page"')
    expect(html).toContain('Reconnecting live updates')
    expect(html).toContain('operator — Account menu')
    expect(html).toContain('<bdi dir="ltr">owner</bdi>')
  })

  it.each(['en', 'ar'])('links search, selection and paging to one named %s table and aligns quantities', locale => {
    vi.stubGlobal('window', { location: { search: `?lang=${locale}` } })
    try {
      const rows = Array.from({ length: 26 }, (_, index) => ({ id: String(index), total: index + 10 }))
      const html = renderToStaticMarkup(
        <I18nProvider>
          <DataTable
            scrollRegionLabel="Jobs"
            rows={rows}
            selectable
            matchingSelection={{ scope: 'all', label: 'Select all matching jobs' }}
            getRowId={row => row.id}
            columns={[
              { id: 'id', header: 'Job', cell: row => row.id },
              { id: 'count', header: 'Tasks', numeric: true, cell: row => row.total, sortValue: row => row.total },
            ]}
          />
        </I18nProvider>,
      )
      const id = html.match(/<table id="([^"]+)" aria-label="Jobs"/)?.[1]
      expect(id).toBeTruthy()
      const controls = html.match(/<(?:button|input|select)\b[^>]*>/g) ?? []
      for (const selector of ['type="search"', 'type="checkbox"', 'type="number"', locale === 'ar' ? 'الصفحة التالية' : 'Next page']) {
        expect(controls.find(control => control.includes(selector))).toContain(`aria-controls="${id}"`)
      }
      const edge = locale === 'ar' ? 'text-start' : 'text-end'
      expect(html).toContain(`<th scope="col" class="${edge}">`)
      const metric = html.match(/<td data-cell="metric" class="([^"]+)">(.*?)<\/td>/s)
      expect(metric?.[1]?.split(/\s+/)).toEqual(expect.arrayContaining([edge, 'tabular-nums']))
      expect(metric?.[2]).toContain('<span class="ds-table-field">Tasks</span>')
      expect(metric?.[2]).toContain('<bdi dir="ltr">10</bdi>')
      expect(html.match(/data-row-select=/g)).toHaveLength(25)
      expect(html).not.toContain('data-bulk-bar')
      expect(html).toContain('<bdi dir="ltr">1-25</bdi>')
      expect(html).toContain('<bdi dir="ltr">26</bdi>')
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('keeps the pager within the remaining page count after a refresh', () => {
    const html = renderToStaticMarkup(
      <I18nProvider><Pagination page={7} pageSize={25} total={26} onPageChange={() => {}} /></I18nProvider>,
    )
    expect(html).toContain('aria-valuetext="Page 2 of 2"')
    expect(html).toContain('<bdi dir="ltr">26-26</bdi>')
    expect(html).toMatch(/<button(?=[^>]*Next page)(?=[^>]*disabled="")/)
  })

  it('keeps a longer reference together even if its prefix and an empty token come first', () => {
    const html = renderToStaticMarkup(
      <IsolatedText text="job-1 / job-12" tokens={['', 'job-1', 'job-12', 'job-1']} />,
    )
    expect(html).toBe('<bdi dir="ltr">job-1</bdi> / <bdi dir="ltr">job-12</bdi>')
  })
})
