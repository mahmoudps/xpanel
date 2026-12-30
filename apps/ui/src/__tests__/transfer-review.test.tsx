import { renderToStaticMarkup } from 'react-dom/server'
import type { ReactNode } from 'react'
import { expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { TransferLost, TransferServices, TransferWork } from '../surfaces/xwhm/server/TransferServices.tsx'

const render = (part: ReactNode) => renderToStaticMarkup(<I18nProvider>{part}</I18nProvider>)
const words = (html: string) => html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim()

it('gives each service its number and what is left of it, and no number where the source does not say', () => {
  const text = words(render(<TransferServices
    services={[
      { service: 'web', held: 'read', found: 23 }, { service: 'databases', held: 'read', found: 4 },
      { service: 'mail', held: 'read', found: 0 }, { service: 'dns', held: 'unsaid', found: 0 }, { service: 'cron', held: 'read', found: 3 },
    ]}
    notices={[{ code: 'cron-paused', message: '3 jobs' }, { code: 'database-skipped', message: 'old', missing: true }, { code: 'home-path-in-files', message: 'x' }]}
  />))
  expect(text).toContain('Sites 23 Included')
  expect(text).toContain('Databases 4 Not moved: 1')
  expect(text).toContain('Mailboxes and forwarders 0 None')
  expect(text).toContain('DNS zones — Not known')
  expect(text).toContain('Scheduled tasks 3 1 to do')
})

it('groups the notes under what to do, with every note in the page, and names lost data apart from them', () => {
  const notices = [
    { code: 'cron-paused', message: '3 jobs are paused' }, { code: 'cron-off-at-source', message: 'one was off' },
    { code: 'database-renamed', message: 'a is b here' }, { code: 'home-path-in-files', message: 'paths changed' },
    { code: 'database-skipped', message: 'old has no dump', missing: true },
  ]
  const html = render(<TransferWork notices={notices} />)
  expect(html.match(/<details/g)).toHaveLength(3)
  expect(words(html)).toContain('To do by hand (2)')
  expect(html.indexOf('a is b here')).toBeLessThan(html.indexOf('3 jobs are paused'))
  for (const note of ['one was off', 'paths changed']) expect(html).toContain(note)
  expect(html).not.toContain('old has no dump')
  expect(html).not.toContain('data-code-block')
  expect(render(<TransferLost notices={notices} />)).toContain('old has no dump')
  expect(render(<TransferLost notices={[]} />)).toBe('')
  expect(words(render(<TransferWork notices={[{ code: 'home-path-in-files', message: 'paths changed' }]} />))).toContain('Nothing to do by hand.')
})

it('gives the commands and settings of a note to copy, and keeps them out of the closed line', () => {
  const html = render(<TransferWork notices={[
    { code: 'database-events-off', message: 'to run them, add this:', snippet: '[mysqld]\nevent_scheduler = ON' },
    { code: 'no-limits', message: 'this command gives it some:', snippet: "xwhmapi account set-limits 'bob'" },
  ]} />)
  expect(html.match(/<section data-code-block/g)).toHaveLength(2)
  expect(html).toContain('<span data-line="1"><span>[mysqld]\n</span></span><span data-line="2"><span>event_scheduler = ON</span></span></code>')
  expect(html).toContain('>Terminal</span>')
  expect(html).toContain('>Details</span>')
  const [closed] = /<summary.*?<\/summary>/s.exec(html) ?? []
  expect(closed).toContain('to run them, add this:')
  expect(closed).not.toContain('event_scheduler')
})
