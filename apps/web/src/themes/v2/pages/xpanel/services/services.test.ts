import { describe, expect, it } from 'vitest'
import type { Account, Certificate, Domain } from '@xpanel/core'
import { renderV2CronPage, renderV2DnsPage, renderV2PanelServicePage, renderV2TlsPage } from './index.ts'
import { technical } from './common.ts'
import { parseMarkup } from '../../../../markup.ts'

const account: Account = {
  id: '10000000-0000-4000-8000-000000000001', username: 'alice', uid: 20014, gid: 20014,
  home: '/home/alice', primaryDomain: 'alice.example', planId: 'plan', ownerId: null,
  status: 'active', suspendReason: null, contactEmail: '', ipv4: '192.0.2.10', shell: 'none', createdAt: '2026-10-29T00:00:00Z',
}
const domain: Domain = {
  id: '10000000-0000-4000-8000-000000000002', accountId: account.id, name: account.primaryDomain, kind: 'primary',
  parentId: null, docRoot: '/home/alice/public_html', siteType: 'php', upstream: null, redirect: null,
  php: { version: '8.3', handler: 'fpm', fpm: { mode: 'ondemand', maxChildren: 4, startServers: 1, minSpareServers: 1, maxSpareServers: 2, maxRequests: 0, processIdleTimeoutSec: 10 }, ini: {} },
  wildcard: false, certificateId: 'cert-owned', suspended: false, expiresAt: null, pathQuotaMb: 'unlimited',
}
const certificate: Certificate = { id: 'cert-owned', accountId: account.id, names: [account.primaryDomain], source: 'acme', challenge: 'http-01', notAfter: '2027-01-01T00:00:00Z', autoRenew: true }

describe('v2 xPanel service pages', () => {
  it('dispatches only the implemented service routes without replacing unrelated pages', () => {
    expect(renderV2PanelServicePage({ account, activeRoute: '/home' })).toBeUndefined()
    expect(renderV2PanelServicePage({ account, activeRoute: '/security/ssl/issue' })).toBeUndefined()
    for (const route of ['/domains/zone-editor', '/security/ssl', '/advanced/cron']) {
      expect(renderV2PanelServicePage({ account, activeRoute: route })).toContain('data-v2-panel-service')
    }
  })

  it('requires an authorized account before emitting workspace controls or supplied collections', () => {
    for (const render of [renderV2DnsPage, renderV2TlsPage, renderV2CronPage]) {
      for (const authority of [{ canManage: true }, { canManage: false, presentation: 'read-only' as const, canReadFacts: true, authorizedTools: new Set(['domains', 'ssl-tls-status']) }]) {
        const html = render({ domains: [domain], certificates: [certificate] }, authority)
        const parsed = parseMarkup(html)
        const nodes = parsed.filter(node => node.namespace === 'html' && node.template === -1)
        if (authority.presentation === 'read-only') {
          expect(nodes.filter(node => node.attrs.has('data-v2-panel-service') && node.attrs.get('data-readonly') === 'true')).toHaveLength(1)
          const controls = nodes.filter(node => ['button', 'input', 'select', 'textarea'].includes(node.tag))
          expect(controls.length).toBeGreaterThan(0)
          for (const control of controls) {
            if (control.tag === 'button' && control.attrs.get('role') === 'tab' && control.attrs.has('data-presentation-tab')) {
              expect(control.attrs.get('type')).toBe('button')
              expect(control.attrs.has('data-action')).toBe(false)
              continue
            }
            let closed = control.attrs.has('disabled'), throughLegend = false
            for (let at = control.parent; !closed && at >= 0;) {
              const parent = parsed[at]
              if (parent === undefined) throw new Error('Missing control ancestor')
              if (parent.tag === 'legend') throughLegend = true
              if (parent.tag === 'fieldset' && parent.attrs.has('disabled') && !throughLegend) closed = true
              at = parent.parent
            }
            expect(closed, control.tag).toBe(true)
          }
        } else {
          expect(nodes.filter(node => node.attrs.get('role') === 'alert')).toHaveLength(1)
          expect(nodes.filter(node => ['form', 'button', 'input', 'select', 'textarea'].includes(node.tag))).toEqual([])
          expect(html).not.toContain('data-v2-panel-service')
        }
        expect(html).not.toContain(account.primaryDomain)
        expect(html).not.toContain(certificate.id)
      }
    }
  })

  it('does not grant DNS management from a populated account or expose a foreign domain', () => {
    const html = renderV2DnsPage({ account, domains: [domain, { ...domain, id: 'foreign', accountId: 'other', name: 'foreign.example' }], activeDomain: 'foreign.example' })
    expect(html).toContain('data-readonly="true"')
    expect(html).toContain(`<option value="${domain.name}" selected>`)
    expect(html).not.toContain('foreign.example')
    expect(html).toContain('data-dns-status data-state="unread"')
  })

  it('keeps zone editor hooks available while waiting for the authoritative API read', () => {
    const html = renderV2DnsPage({ account, domains: [domain] }, { canManage: true })
    for (const hook of ['editor', 'zone', 'account', 'new-name', 'records', 'status', 'add-record', 'add-zone', 'save', 'delete']) expect(html).toContain(`data-dns-${hook}`)
    expect(html).not.toContain('data-readonly="true"')
    expect(html).toContain('Pending')
    expect(html).not.toContain('In sync')
    expect(html).not.toContain('Passing')
  })

  it('filters foreign TLS records and never exposes internal certificate references as text', () => {
    const html = renderV2TlsPage({ account, domains: [domain], certificates: [certificate, { ...certificate, id: 'foreign-cert', accountId: 'other', names: ['foreign.example'] }] }, { canManage: true })
    expect(html).toContain(account.primaryDomain)
    expect(html).not.toContain('foreign.example')
    expect(html).not.toContain('cert-owned')
    expect(html).not.toContain('foreign-cert')
    expect(html).toContain('Requested')
    expect(html).toContain('Pending')
  })

  it('escapes stored certificate names and keeps private-key inputs empty until user entry', () => {
    const html = renderV2TlsPage({ account, domains: [domain], certificates: [{ ...certificate, names: ['<img src=x onerror=alert(1)>'] }] })
    expect(html).toContain('&lt;img src=x onerror=alert(1)&gt;')
    expect(html).not.toContain('<img src=x')
    expect(html).toMatch(/<textarea[^>]*data-account-ssl-key disabled><\/textarea>/)
    expect(html).toContain('data-ssl-can-manage="false"')
    expect(html).toMatch(/<form[^>]*data-certificate-form[\s\S]*?<fieldset disabled>/)
  })

  it('keeps certificate controls complete even before domains are returned', () => {
    const html = renderV2TlsPage({ account }, { canManage: true })
    for (const hook of ['rows', 'status', 'autossl', 'autossl-chip', 'domain', 'key', 'cert', 'bundle', 'install', 'detail', 'facts']) expect(html).toContain(`data-account-ssl-${hook}`)
    expect(html).toContain('data-ssl-can-manage="false"')
    expect(html).toContain('Pending')
    expect(html).not.toContain('value="0"')
  })

  it('keeps cron fields and real action hooks without inventing jobs or run outcomes', () => {
    const html = renderV2CronPage({ account }, { canManage: true })
    for (const hook of ['minute', 'hour', 'day', 'month', 'weekday', 'command', 'comment', 'runtime']) expect(html).toContain(`data-cron-field="${hook}"`)
    for (const hook of ['refresh', 'new', 'save', 'reset', 'run', 'observe', 'capacity', 'preview', 'preview-state', 'username', 'home', 'enabled', 'unlimited', 'preset']) expect(html).toContain(`data-cron-${hook}`)
    expect(html).toContain('data-cron-manage="true"')
    expect(html).toContain('data-cron-status data-state="unread" role="status">Pending<')
    expect(html).not.toContain('timers active')
    // The only outcome word is the board filter option; no row or tile claims a result.
    expect(html.split('Succeeded')).toHaveLength(2)
    expect(html).toContain('<button type="button" data-list-filter-value="succeeded" aria-pressed="false">Succeeded</button>')
    expect(html).toMatch(/<textarea[^>]*data-cron-field="command"[^>]*maxlength="4096"[^>]*disabled>/)
  })

  it('defaults cron authority to read only and keeps unconnected output mail disabled', () => {
    const html = renderV2CronPage({ account })
    expect(html).toContain('data-cron-manage="false"')
    expect(html).toMatch(/data-cron-refresh disabled/)
    expect(html).toMatch(/id="v2-cron-mailto"[^>]* disabled/)
    expect(html).toContain('Output email is unavailable; no delivery setting is saved from this control.')
  })

  it('isolates technical text and normalizes digit glyphs without changing the number', () => {
    expect(technical('\u0662\u0660\u0662\u0666-\u06f1\u06f0-29')).toBe('<bdi dir="ltr" class="v2-mono">2026-10-29</bdi>')
  })

  it('puts the cron New job control in the page header and wires the board filter to the shared list filter', () => {
    const html = renderV2CronPage({ account }, { canManage: true })
    expect(html.indexOf('data-cron-new')).toBeLessThan(html.indexOf('class="v2-kpi-row"'))
    expect(html.split('data-cron-new')).toHaveLength(2)
    // One filter root holds the controls and the rows; the cron controller stamps data-list-result on each row.
    expect(html.indexOf('data-list-filter>')).toBeLessThan(html.indexOf('data-list-filter-search'))
    expect(html.indexOf('data-list-filter-search')).toBeLessThan(html.indexOf('data-cron-jobs'))
    expect(html).toContain('<input id="v2-cron-filter" type="search" autocomplete="off" spellcheck="false" aria-describedby="v2-cron-filter-count" data-list-filter-search>')
    for (const value of ['""', '"succeeded"', '"failed"', '"never"']) expect(html).toContain('data-list-filter-value=' + value)
    expect(html).toContain('data-list-filter-key="result"')
    expect(html).toContain('data-list-filter-count')
    expect(html).toContain('data-list-filter-empty hidden')
    expect(html).toMatch(/<template data-xp-template="account-cron-row"><tr data-list-row>/)
    // Without the right to read jobs the filter stays closed.
    expect(renderV2CronPage({ account })).toContain('aria-describedby="v2-cron-filter-count" data-list-filter-search disabled>')
    expect(html).not.toContain('Filtering is unavailable here')
    expect(html).toContain('v2-panel-service__columns--drawer')
  })

  it('keeps the zone picker and Add record in the page header inside the one editor scope', () => {
    const html = renderV2DnsPage({ account, domains: [domain] }, { canManage: true })
    const scope = html.indexOf('data-dns-editor'), head = html.indexOf('class="v2-page-head"')
    expect(html.split('data-dns-editor')).toHaveLength(2)
    expect(scope).toBeLessThan(head)
    for (const hook of ['data-dns-zone', 'data-dns-add-record']) expect(html.indexOf(hook)).toBeLessThan(html.indexOf('v2-dns-summary-heading'))
    expect(html.indexOf('data-dnssec')).toBeGreaterThan(html.indexOf('data-dns-delete'))
    expect(html).toContain('<input id="v2-dns-filter" type="search" autocomplete="off" spellcheck="false" aria-describedby="v2-dns-filter-count" data-list-filter-search>')
    expect(html).toContain('data-list-filter-key="type"')
    for (const type of ['A', 'AAAA', 'CNAME', 'MX', 'TXT', 'NS', 'SRV', 'CAA']) expect(html).toContain(`data-list-filter-value="${type}"`)
    // The record rows come from the template, whose type select names the row type for the filter.
    expect(html).toMatch(/<template data-xp-template="dns-record-row"><tr data-list-row>/)
    expect(html).toContain('data-list-field="type"')
    expect(html.indexOf('data-list-filter>')).toBeLessThan(html.indexOf('data-dns-records'))
    // The summary carries no server count of records: the editor reads the zone itself.
    expect(html).not.toContain('Records read')
  })

  it('links the certificate wizard and the certificate files from the SSL/TLS header', () => {
    const html = renderV2TlsPage({ account, domains: [domain] }, { canManage: true })
    expect(html).toContain('<a class="v2-btn" href="/security/ssl/files">Certificate files</a><a class="v2-btn v2-btn--primary" href="/security/ssl/issue">Issue certificate</a>')
  })

})
