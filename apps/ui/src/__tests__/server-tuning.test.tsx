import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { PlanRow } from '../surfaces/xwhm/server/ServerTuningPage.tsx'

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
})
