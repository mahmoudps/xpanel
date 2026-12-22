import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { loadCatalog, lookupMessage } from '../lib/i18n.tsx'
import { PlanRow, reasonMessageKey, reasonValue } from '../surfaces/xwhm/server/ServerTuningPage.tsx'
import planner from '../../../../rust/crates/xpanel-api/src/server_tuning.rs?raw'

function row(state: 'change' | 'keep' | 'unknown' | 'advisory', managed = true) {
  const item = {
    id: 'nginx.workerConnections', group: 'web', setting: 'worker_connections',
    current: state === 'unknown' ? null : 1024, recommended: 2048,
    state, managed, unit: null, reason: { key: 'reason', params: {} },
  }
  return renderToStaticMarkup(<PlanRow item={item} checked onToggle={() => {}}
    reason="Reason" value={v => String(v)} t={key => key} />)
}

describe('Server tuning review', () => {
  it('offers only managed changes and associates the setting label with its checkbox', () => {
    const change = row('change')
    expect(change).toContain('for="tuning-row-nginx.workerConnections"')
    expect(change).toContain('checked=""')
    expect(change).not.toContain('disabled=""')
    for (const html of [row('unknown'), row('keep'), row('advisory'), row('change', false)]) {
      expect(html).toContain('disabled=""')
      expect(html).not.toContain('checked=""')
    }
  })

  it('has a message in both languages for every reason the planner sends', async () => {
    await loadCatalog('en')
    await loadCatalog('ar')
    const keys = [...new Set((planner.match(/"tuning\.reason\.[A-Za-z]+"/g) ?? []).map(quoted => quoted.slice(1, -1)))]
    expect(keys.length).toBeGreaterThan(10)
    for (const key of keys) for (const locale of ['en', 'ar'] as const) {
      const message = lookupMessage(locale, reasonMessageKey(key))
      expect(message, `${locale} ${key}`).not.toBeNull()
      // A size comes with its unit from `reasonValue`: a unit in the sentence would stand on the wrong side in Arabic.
      expect(message, `${locale} ${key}`).not.toMatch(/\} ?[KMGT]i?B/)
    }
  })

  it('writes sizes with their unit and counts without one', () => {
    expect(reasonValue('memoryMib', 64_073, 'en')).toBe('62.6\u00a0GiB')
    expect(reasonValue('workerMib', 96, 'en')).toBe('96.0\u00a0MiB')
    expect(reasonValue('sites', 1200, 'en')).toBe('1,200')
    expect(reasonValue('mode', 'ondemand', 'en')).toBe('ondemand')
  })
})
