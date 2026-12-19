import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { TransferMailRouting } from '../surfaces/xwhm/server/TransferMailRouting.tsx'

it('shows every address, including the catch-all, before the operator chooses whether to import', () => {
  const rows = [{
    domain: 'site.test',
    forwarders: [{ local: 'support', to: ['desk@site.test', 'help@site.test'] }],
    defaultAddress: { kind: 'forward', to: ['inbox@site.test'] },
  }] as const
  const render = (selection?: boolean) => renderToStaticMarkup(<I18nProvider>
    <TransferMailRouting rows={rows} selection={selection} disabled={false} onChange={() => {}} />
  </I18nProvider>)
  const initial = render()
  for (const address of ['support@site.test', 'desk@site.test', 'help@site.test', '*@site.test', 'inbox@site.test']) {
    expect(initial).toContain(address)
  }
  expect(initial.match(/type="radio"/g)).toHaveLength(2)
  expect(initial).not.toContain('checked=')
  expect(render(false).match(/checked=/g)).toHaveLength(1)
  expect(render(true).match(/checked=/g)).toHaveLength(1)
})
