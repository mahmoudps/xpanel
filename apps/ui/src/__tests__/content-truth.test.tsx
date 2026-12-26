import { renderToStaticMarkup } from 'react-dom/server'
import type { ReactNode } from 'react'
import { MemoryRouter } from 'react-router'
import { describe, expect, it, vi } from 'vitest'
import { Combobox } from '../components/Combobox.tsx'
import { DataTable } from '../components/DataTable.tsx'
import { Pagination } from '../components/Pagination.tsx'
import { diskReservedBytes, diskUsedPercent, formatNumber } from '../lib/formatters.ts'
import { expectedServices, hostServiceTone } from '../lib/host-services.ts'
import { I18nProvider } from '../lib/i18n.tsx'
import { stateLabel } from '../lib/state-labels.ts'
import { webStackName } from '../lib/web-stack.ts'
import { diskSplit, healthEvidence, healthReasonLabel } from '../surfaces/xwhm/monitoring/i18n.ts'
import { HealthChecks } from '../surfaces/xwhm/monitoring/ServerHealthCard.tsx'
import type { ServerHealthCheck } from '../surfaces/xwhm/monitoring/types.ts'

const render = (node: ReactNode) => renderToStaticMarkup(<MemoryRouter><I18nProvider>{node}</I18nProvider></MemoryRouter>)

describe('shared lists', () => {
  const list = (action?: ReactNode) => render(
    <DataTable rows={[]} columns={[{ id: 'name', header: 'Name', cell: () => null }]} getRowId={() => ''} emptyAction={action} />,
  )

  it('invites the reader to create a record only where the list can create one', () => {
    expect(list()).toContain('Nothing here yet')
    expect(list()).not.toContain('Create your first')
    expect(list(<button>Add</button>)).toContain('Create your first record')
  })

  it('says what the number beside the page field is', () => {
    const html = render(<Pagination page={2} pageSize={25} total={396} onPageChange={vi.fn()} onPageSizeChange={vi.fn()} />)
    expect(html).toContain('>Page</span>')
    expect(html).toContain('>of 16</span>')
    expect(html).not.toContain('/ <bdi')
  })

  it('shows a chosen value its options leave out', () => {
    const html = render(<Combobox value="Etc/GMT-3" onChange={vi.fn()} options={[{ value: 'UTC', label: 'UTC' }]} />)
    expect(html).toContain('Etc/GMT-3')
    expect(html).not.toContain('Search')
  })
})

describe('host figures', () => {
  // 44 GiB used, 99 available of 150: 7 kept for root.
  const disk = { totalBytes: 150 * 2 ** 30, usedBytes: 44 * 2 ** 30, availableBytes: 99 * 2 ** 30 }

  it('counts a full disk as df does and names what is kept for root', () => {
    expect(diskUsedPercent(disk)?.toFixed(1)).toBe('30.8')
    expect(diskUsedPercent({ usedBytes: 0, availableBytes: 0 })).toBeNull()
    expect(diskReservedBytes(disk)).toBe(7 * 2 ** 30)
    expect(diskSplit(disk, 'en')).toBe('99.0\u00a0GiB free, 7.0\u00a0GiB kept for root')
    expect(diskSplit({ ...disk, availableBytes: 106 * 2 ** 30 }, 'en')).toBe('106.0\u00a0GiB free')
  })

  it('keeps every digit of a 64-bit value', () => {
    expect(formatNumber(BigInt('9223372036854775807'), 'en')).toBe('9,223,372,036,854,775,807')
  })

  it('counts only the services that should run', () => {
    const row = (id: string, state: string) => ({ id, label: id, unit: null, state })
    const rows = [row('nginx', 'active'), row('ssh', 'inactive'), row('php-fpm-81', 'unused'), row('redis', 'not-installed')]
    expect(expectedServices(rows).map(r => r.id)).toEqual(['nginx', 'ssh'])
    expect(hostServiceTone('unused')).toBe('neutral')
    expect(stateLabel('en', 'unused')).toBe('Installed, no site uses it')
    expect(webStackName('apache')).toBe('NGINX + Apache')
  })

  it('writes identifiers without grouping', () => {
    const pages = import.meta.glob<string>('../surfaces/**/*.tsx', { query: '?raw', import: 'default', eager: true })
    const grouped = /format(?:Number|Num|Count)\((?:[\w!?[\]]+\.)*(?:uid|gid|pid|\w*[pP]ort|serial|\w*[gG]enerationId|generation\.id|row\.id|seq|number|signatureVersion)!?(?:, locale)?\)/
    expect(Object.keys(pages).length).toBeGreaterThan(100)
    expect(Object.entries(pages).filter(([, source]) => grouped.test(source)).map(([file]) => file)).toEqual([])
  })
})

describe('a confirmation', () => {
  const pages = import.meta.glob<string>('../surfaces/**/*.tsx', { query: '?raw', import: 'default', eager: true })
  const dialogs = Object.entries(pages).flatMap(([file, source]) =>
    [...source.matchAll(/<ConfirmDialog\b([\s\S]*?)\n\s*\/>/g)].map(match => ({ file, code: match[1]! })))
  const catalogs = import.meta.glob<Record<string, unknown>>('../lib/locales/*/en.json', { import: 'default', eager: true })
  const text = (key: string) => {
    const [namespace, ...path] = key.split('.')
    return String(path.reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], catalogs[`../lib/locales/${namespace}/en.json`]))
  }
  const words = (code: string) =>
    [...code.split('onConfirm')[0]!.matchAll(/'([A-Za-z]+(?:\.[A-Za-z0-9]+)+)'/g)].map(match => text(match[1]!))

  it('says the same about undo in its text and in its flag', () => {
    expect(dialogs.length).toBeGreaterThan(50)
    const undone = /you can undo|the account trash|it from the trash|to go back\./i
    const permanent = /cannot be (?:undone|brought back)/i
    const wrong = dialogs.filter(({ code }) =>
      (code.includes('reversible={false}') && words(code).some(line => undone.test(line)))
      || (/reversible\s*\n/.test(code) && words(code).some(line => permanent.test(line))))
    expect(wrong.map(({ file, code }) => `${file}: ${words(code).join(' ')}`)).toEqual([])
  })

  it('names what it deletes in its title', () => {
    expect(dialogs.filter(({ code }) => /title=\{t\('common\.delete'\)\}/.test(code)).map(({ file }) => file)).toEqual([])
  })
})

describe('server health', () => {
  const load: ServerHealthCheck = {
    id: 'load', state: 'warning', reason: 'load_high',
    facts: { load1: 2.5, load5: 3, load15: 1, processors: 2, perProcessor: 1.5 },
  }
  const space: ServerHealthCheck = {
    id: 'disk-space', state: 'ok', reason: 'filesystems_ok', facts: { graded: 2, skipped: 5 },
    items: [{
      name: '/', state: 'ok', reason: 'space_ok',
      facts: { device: '/dev/sda1', type: 'ext4', usedBytes: 2 ** 30, availableBytes: 3 * 2 ** 30, usedPercent: 25 },
    }],
  }

  it('writes the evidence from the measured values in either language', () => {
    expect(healthEvidence('load', load, 'en')).toBe('1 min 2.5, 5 min 3, 15 min 1. Processors: 2, load on each: 1.5')
    expect(healthEvidence('disk-space', space.items![0]!, 'en')).toBe('/dev/sda1 (ext4): 1.0\u00a0GiB used, 3.0\u00a0GiB free (25.0% used)')
    const arabic = healthEvidence('disk-space', space, 'ar')
    expect(arabic).toMatch(/[\u0600-\u06ff]/)
    expect(arabic).not.toMatch(/\{|graded/)
    expect(healthEvidence('reboot', { id: 'reboot', state: 'ok', reason: 'reboot_not_required', facts: {} }, 'en')).toBeNull()
  })

  it('fills every placeholder of each sentence', () => {
    const rows: [ServerHealthCheck['id'], ServerHealthCheck | NonNullable<ServerHealthCheck['items']>[number]][] = [
      ['memory', { id: 'memory', state: 'ok', reason: 'memory_ok', facts: { availableBytes: 1, totalBytes: 2, availablePercent: 50 } }],
      ['swap', { id: 'swap', state: 'ok', reason: 'swap_ok', facts: { usedBytes: 1, totalBytes: 2, usedPercent: 50 } }],
      ['disk-inodes', { id: 'disk-inodes', state: 'ok', reason: 'filesystems_ok', facts: { graded: 1, dynamic: 0 } }],
      ['disk-inodes', { name: '/', state: 'ok', reason: 'inodes_ok', facts: { device: 'a', used: 1, total: 2, usedPercent: 50 } }],
      ['services', { id: 'services', state: 'ok', reason: 'services_ok', facts: { total: 3, active: 1, failed: 0, inactive: 0, unused: 1, notInstalled: 1, unchecked: 0 } }],
      ['drift', { id: 'drift', state: 'ok', reason: 'drift_none', facts: { generation: 1431, files: 0 } }],
      ['drift', { id: 'drift', state: 'problem', reason: 'manifest_missing', facts: { generation: 7 } }],
      ['certificates', { id: 'certificates', state: 'ok', reason: 'certificates_ok', facts: { saved: 1, expiring: 0, expired: 0, lost: 0, days: 14 } }],
      ['certificates', { name: 'a', state: 'warning', reason: 'cert_expiring', facts: { notAfter: '2027-01-01T00:00:00Z', source: 'acme', autoRenew: true, names: 'a' } }],
      ['bandwidth', { id: 'bandwidth', state: 'ok', reason: 'bandwidth_ok', facts: { limited: 1, unlimited: 2, month: '2026-12', serving: 0 } }],
      ['bandwidth', { name: 'a', state: 'problem', reason: 'bandwidth_problem', facts: { usedBytes: 3, limitBytes: 2, usedPercent: 150, month: '2026-12', mode: 'limited' } }],
      ['bandwidth', { name: 'a', state: 'unavailable', reason: 'bandwidth_unread', facts: { limitBytes: 2 } }],
      ['separation', { id: 'separation', state: 'warning', reason: 'separation_warning', facts: { names: 2, services: 1 } }],
      ['separation', { name: 'Redis', state: 'warning', reason: 'service_open', facts: { address: '127.0.0.1:6379' } }],
      ['separation', { name: 'shop.a.test', state: 'warning', reason: 'name_of_account', facts: { account: 'b', held: 'a.test', holder: 'a' } }],
      ['separation', { name: 'panel.test', state: 'warning', reason: 'name_of_server', facts: { account: 'b', held: 'panel.test' } }],
    ]
    for (const [id, row] of rows) {
      for (const locale of ['en', 'ar'] as const) {
        const text = healthEvidence(id, row, locale)
        expect(text, `${id} ${row.reason}`).toBeTruthy()
        expect(text).not.toMatch(/[{}]|monitoringLabels/)
        expect(healthReasonLabel(row.reason, locale)).not.toContain('monitoringLabels')
      }
    }
    expect(healthEvidence('drift', rows[5]![1], 'en')).toContain('#1431')
  })

  it('names every check on the overview and explains the ones that need attention', () => {
    const html = render(<HealthChecks report={{ checks: [load, space] }} />)
    expect(html).toContain('CPU load average')
    expect(html).toContain('High load')
    expect(html).toContain('Disk space')
    expect(html).not.toContain('Every file system has room')
  })
})
