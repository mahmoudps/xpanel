import { renderToStaticMarkup } from 'react-dom/server'
import { expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { SwitchReview, type SwitchPlan } from '../surfaces/xwhm/server/ImportSwitch.tsx'

const plan: SwitchPlan = {
  account: 'bobby',
  source: '198.51.100.4',
  here: '203.0.113.9',
  switchedAt: null,
  tasks: 1,
  written: null,
  checks: [
    { id: 'copy', state: 'passed', detail: '', subjects: [] },
    { id: 'certificates', state: 'attention', detail: 'x', subjects: ['shop.example'] },
    { id: 'site', state: 'attention', detail: 'shop.example answers 500 here', subjects: ['shop.example'] },
  ],
  steps: [
    { id: 'dns', server: 'old', text: 'x', commands: ['/usr/local/cpanel/bin/swapip 198.51.100.4 203.0.113.9 203.0.113.9 shop.example'] },
    { id: 'later-step', server: 'here', text: 'A step this page does not know', commands: [] },
  ],
  back: [{ id: 'open', server: 'old', text: 'x', commands: ['a', 'b'] }],
}
const render = (p: SwitchPlan) => renderToStaticMarkup(<I18nProvider><SwitchReview plan={p} /></I18nProvider>)
const words = (html: string) => html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim()

it('names what stands in the way and gives every command to copy', () => {
  const html = render(plan)
  const text = words(html)
  expect(text).toContain('Last copy In order')
  expect(text).toContain('These names have none: shop.example')
  expect(text).toContain('shop.example answers 500 here')
  expect(text).toMatch(/change 198\.51\.100\.4 to 203\.0\.113\.9\s+there/)
  expect(text).toContain('A step this page does not know')
  expect(html.match(/<section data-code-block/g)).toHaveLength(2)
  expect(html).not.toContain('<details class="min-w-0" open')
})

it('shows what was written here and the way back once the account runs here', () => {
  const html = render({ ...plan, switchedAt: '2026-12-29T10:00:00Z', written: { files: 3, tables: 4, mail: [{ mailbox: 'a@b', messages: 2 }, { mailbox: 'c@b', messages: 5 }] } })
  expect(words(html)).toContain('files 3, messages 7, database tables 4')
  expect(words(html)).not.toContain('Give the DNS zones of the old server the new address')
  expect(html).toContain('<details class="min-w-0" open')
})
