// @vitest-environment jsdom
import { beforeAll, describe, expect, it } from 'vitest'
import { loadNamespace } from '../lib/i18n.tsx'
import { manualWork, notArrived, serviceStates, settledNotes, transferReport, type AccountReport } from '../surfaces/xwhm/server/transfer-report.ts'

const readers: Record<string, string> = import.meta.glob(
  ['../../../../rust/crates/xpanel-agent/src/cpanel_import.rs', '../../../../rust/crates/xpanel-agent/src/cpanel_import/**/*.rs'],
  { query: '?raw', import: 'default', eager: true },
)

const account = (over: Partial<AccountReport> = {}): AccountReport => ({
  id: '1', filename: 'cpmove-bob.tar.gz', username: 'bob', state: 'imported', error: null, updatedAt: '2026-01-02T03:04:05Z',
  checks: [
    { kind: 'files', state: 'passed', source: 12, here: 12 },
    { kind: 'database', subject: 'bob_shop', state: 'passed', source: 4, here: 4 },
    { kind: 'mailbox', subject: 'info@bob.example', state: 'passed', source: 9, here: 9 },
  ],
  notices: [],
  ...over,
})
const page = (locale: 'en' | 'ar', reports: readonly AccountReport[], mailClosed: string | null = null) =>
  new DOMParser().parseFromString(transferReport(locale, reports, mailClosed, 'panel.example.com', new Date('2026-01-02T03:04:05Z')), 'text/html')

describe('the report of a transfer', () => {
  beforeAll(async () => {
    await loadNamespace('xwhmServer')
  })

  it('names mail that did not arrive before anything a person sets up by hand', () => {
    const doc = page('en', [account({
      checks: [
        { kind: 'files', state: 'passed', source: 12, here: 12 },
        { kind: 'mailbox', subject: 'info@bob.example', state: 'failed', source: 9, here: 2 },
      ],
      notices: [{ code: 'cron-paused', message: '3 cron jobs arrive paused', path: null }],
    })])
    const headings = [...doc.querySelectorAll('section h3')].map(h => h.textContent)
    expect(headings).toEqual(['Not proven to have arrived. Check these first', 'To do by hand'])
    expect(doc.querySelector('section ul')?.textContent).toContain('2/9')
    expect(doc.querySelector('tbody')?.textContent).toContain('Check now')
    expect(doc.body.textContent).not.toContain('arrived complete')
  })

  it('says before the accounts that mail programs outside cannot send, and only then', () => {
    const lines = (mailClosed: string | null) => [...page('ar', [account()], mailClosed).querySelectorAll('body > div.bad')]
    expect(lines(null)).toEqual([])
    const [line, ...others] = lines('لا تستطيع برامج البريد الإرسال؛ شغّل: xpanel-ctl tls apply --accept-acme-terms')
    expect(others).toEqual([])
    expect(line?.querySelector('pre[dir=ltr]')?.textContent).toBe('xpanel-ctl tls apply --accept-acme-terms')
    expect(line?.querySelector('bdi')?.textContent).toBe('لا تستطيع برامج البريد الإرسال؛ شغّل:')
  })

  it('sets the commands and settings of a note under its words, unchanged', () => {
    const snippet = "for login in 'a@bob.example'; do\n  echo <b>\ndone; unset password"
    const [note, ...others] = page('ar', [account({ notices: [{ code: 'mailbox-password-weak', message: 'a:', snippet }, { code: 'mailbox-password-weak', message: 'a:', snippet }] })])
      .querySelectorAll('.details li')
    expect(others).toEqual([])
    expect(note?.querySelector('button[type=button] + pre[dir=ltr]')?.textContent).toBe(snippet)
  })

  it('lists for the log what did not arrive, and nothing that only differs', () => {
    expect(notArrived('en', account({
      checks: [
        { kind: 'files', state: 'passed', source: 12, here: 12 },
        { kind: 'mailbox', subject: 'info@bob.example', state: 'failed', source: 9, here: 2 },
        { kind: 'site', subject: 'bob.example', state: 'differs' },
      ],
      notices: [
        { code: 'other-filesystem', message: 'A folder on another disk was not copied', path: 'cpmove-bob/homedir/backups', missing: true },
        { code: 'cron-paused', message: '3 cron jobs arrive paused', path: null },
      ],
    }))).toEqual(['A folder on another disk was not copied: backups', 'Mailbox info@bob.example · here/source 2/9'])
  })

  it('counts the files themselves, and the checks of every other part', () => {
    const cells = (over: Partial<AccountReport>) => [...page('en', [account(over)]).querySelectorAll('tbody td')].slice(2, 6).map(c => c.textContent)
    expect(cells({ checks: [{ kind: 'files', state: 'passed', source: 26805, here: 26805 }, { kind: 'database', subject: 'bob_shop', state: 'passed', source: 4, here: 4 }] }))
      .toEqual(['26,805/26,805', '1/1', '—', '—'])
    expect(cells({ checks: [{ kind: 'files', state: 'unverified', source: 12, here: null }] })[0]).toBe('?/12')
  })

  it('never says an account arrived when nothing was counted', () => {
    expect(page('en', [account({ checks: [] })]).querySelector('tbody')?.textContent).toContain('Not checked')
  })

  it('gives an account that did not move its reason alone, with no work to do by hand', () => {
    const doc = page('en', [account({
      state: 'failed', checks: [], error: 'the disk is full',
      notices: [{ code: 'cron-paused', message: '3 cron jobs arrive paused' }, { code: 'grant-converted', message: 'ALL' }],
    })])
    expect(doc.querySelector('section')?.textContent).toContain('the disk is full')
    expect(doc.querySelector('section :is(h3, ol, details)')).toBeNull()
  })

  it('puts data that did not arrive first, never among the settings to make again', () => {
    const lost = account({ notices: [{ code: 'database-skipped', message: 'bob_old: the source wrote no dump of it', missing: true }] })
    const doc = page('en', [lost])
    expect(doc.querySelector('section h3')?.textContent).toBe('Did not arrive. Take these from the old server')
    expect(doc.querySelector('tbody')?.textContent).toContain('Check now')
    expect(manualWork(lost)).toEqual([])
  })

  it('tells a site that could not be compared from one that fails', () => {
    const site = (state: 'failed' | 'differs' | 'unverified') => account({ checks: [{ kind: 'site', subject: 'bob.example', state, detail: 'bob.example answers HTTP 200 here' }] })
    expect(page('en', [site('unverified')]).querySelector('tbody')?.textContent).toContain('Arrived, with points to check')
    expect(page('en', [site('differs')]).querySelector('tbody')?.textContent).toContain('Arrived, with points to check')
    expect(page('en', [site('failed')]).querySelector('tbody')?.textContent).toContain('Check now')
  })

  it('answers for every service: what comes, what is left to do, and what the source does not say', () => {
    const services = [
      { service: 'web', held: 'read', found: 2 }, { service: 'databases', held: 'read', found: 0 }, { service: 'mail', held: 'read', found: 3 },
      { service: 'ftp', held: 'unsaid', found: 0 }, { service: 'limits', held: 'never', found: 0 },
    ] as const
    const notices = [
      { code: 'database-skipped', message: 'bob_old: no dump' }, { code: 'mailbox-suspended', message: 'gone@bob.example' },
      { code: 'account-password-kept', message: 'bob' },
    ]
    expect(serviceStates(services, notices).map(s => `${s.service} ${s.state}`))
      .toEqual(['web included', 'databases notIncluded', 'mail includedWithWork', 'ftp unknown', 'limits none'])
    const ftp = [{ service: 'ftp', held: 'read', found: 2 }] as const
    expect(serviceStates(ftp, [{ code: 'ftp-not-imported', message: 'login taken' }])[0]?.state).toBe('includedWithWork')
    const facts = (over: Partial<AccountReport>) => [...page('en', [account({ notices, services, ...over })]).querySelectorAll('section dl > div')].map(d => d.textContent)
    expect(facts({}).slice(0, 4)).toEqual(['Sites2 · Included', 'DatabasesNot included', 'Mailboxes and forwarders3 · 1 to do', 'FTP accountsNot known'])
    const lost = [{ code: 'database-skipped', message: 'bob_old: no dump', missing: true }, { code: 'database-sql-mode', message: 'x' }]
    expect(serviceStates([{ service: 'databases', held: 'read', found: 2 }], lost)[0]).toMatchObject({ lost: 1, work: 1 })
    expect(facts({ notices: lost })[1]).toBe('DatabasesNot moved: 1')
    expect(facts({ services: null })).toEqual([])
  })

  it('knows the service of every notice the readers of an archive write', () => {
    const calls = [
      /\b(?:warn|skip)\(\s*"([a-z0-9]+-[a-z0-9-]+)"/g, /\bskip\([^;"]*?,\s*"([a-z0-9]+-[a-z0-9-]+)"/g, /\bwarn_once\(\s*(?:&format!\([^)]*\)|[^,]+),\s*"([a-z0-9]+-[a-z0-9-]+)"/g,
      /\bnote\(\s*"[a-z]+",\s*"([a-z0-9]+-[a-z0-9-]+)"/g, /\bRefused\(\s*"([a-z0-9]+-[a-z0-9-]+)"/g, /\(\s*"([a-z]+(?:-[a-z0-9]+)+)",\s*(?:format!|"[^"]* [^"]*")/g,
      /=> "([a-z-]+-(?:not-kept|too-large))"/g, /"([a-z-]*file-too-large)"/g,
    ]
    const sources = Object.values(readers).map(text => text.split(/#\[cfg\(test\)\]\n(?:pub\(\w+\) )?mod tests/)[0]!)
    const codes = new Set(sources.flatMap(text => calls.flatMap(call => [...text.matchAll(call)].map(m => m[1]!))))
    expect(codes.size).toBeGreaterThan(100)
    const services = ['web', 'php', 'databases', 'mail', 'dns', 'ftp', 'cron', 'certificates', 'limits', 'programs'].map(service => ({ service, held: 'read', found: 1 } as const))
    const unfiled = [...codes].filter(code => {
      const notices = [{ code, message: 'x' }]
      return serviceStates(services, notices).every(s => s.state === 'included') && manualWork(account({ notices })).length > 0
    })
    expect(unfiled).toEqual([])
  })

  it('files a note that asks for something as work, and never says there is nothing to do', () => {
    const first = (code: string) => manualWork(account({ notices: [{ code: 'symlink-escape', message: 'a link' }, { code, message: 'x' }] }))[0]?.id
    expect(first('database-renamed')).toBe('renamed')
    expect(first('database-user-renamed')).toBe('renamed')
    const id = (code: string) => manualWork(account({ notices: [{ code, message: 'x' }] }))[0]?.id
    expect(['php-other-endings', 'mailing-list-changed', 'ftp-account-renamed', 'autoresponder-tags-kept'].map(id)).toEqual(['phpCode', 'listRules', 'ftpSignIn', 'autoresponders'])
    const asks = /use the new name|rename the ones|check its rules|edit its text|set it again|by hand/
    const sources = Object.values(readers).map(text => text.split(/#\[cfg\(test\)\]\n(?:pub\(\w+\) )?mod tests/)[0]!)
    const asking = sources.flatMap(text => [...text.matchAll(/"([a-z]+(?:-[a-z0-9]+)+)",[^";]{0,160}"((?:[^"\\]|\\[\s\S])*)"/g)]).filter(m => asks.test(m[2]!)).map(m => m[1]!)
    expect(asking).toEqual(expect.arrayContaining(['source-programs-not-started', 'autoresponder-not-imported']))
    expect(settledNotes(asking.map(code => ({ code, message: code })))).toEqual([])
  })

  it('files a password that was not kept under the service whose login it is', () => {
    const services = ['databases', 'mail', 'ftp', 'limits', 'web'].map(service => ({ service, held: 'read', found: 1 } as const))
    const left = (code: string) => serviceStates(services, [{ code, message: 'x' }]).filter(s => s.state !== 'included').map(s => s.service)
    expect(['password-not-kept', 'database-password-not-kept', 'mailbox-password-not-kept', 'ftp-password-not-kept', 'protected-directory-users'].map(left))
      .toEqual([['limits'], ['databases'], ['mail'], ['ftp'], ['web']])
    // Notices past the limit can be of any service.
    expect(left('warnings-truncated')).toHaveLength(services.length)
    expect(manualWork(account({ notices: [{ code: 'mailbox-password-not-kept', message: 'x' }] }))[0]?.id).toBe('passwords')
    // A mailbox that keeps a weak password still signs in: that is advice of its own.
    expect(left('mailbox-password-weak')).toEqual(['mail'])
    expect(manualWork(account({ notices: [{ code: 'mailbox-password-weak', message: 'x' }] }))[0]?.id).toBe('weakPasswords')
  })

  it('leaves no notice out: an unknown code is listed under its own words', () => {
    const work = manualWork(account({ notices: [
      { code: 'made-up-later', message: 'something new' },
      { code: 'grant-converted', message: 'ALL', path: 'bob_shop' },
      { code: 'duplicate-entry', message: 'twice', path: 'cpmove-bob/homedir/video.mp4' },
      { code: 'duplicate-entry', message: 'twice', path: 'cpmove-bob/homedir/video.mp4' },
    ] }))
    expect(work).toEqual([
      { id: 'files', page: 'file-manager', details: [{ text: 'twice: video.mp4' }] },
      { id: 'other', page: undefined, details: [{ text: 'something new' }] },
    ])
  })

  it('names each application with what runs it here, and one that is not here', () => {
    const doc = page('en', [account({ applications: [
      { site: 'bob.example', source: 'Node.js 18', here: 'Node.js 22.22.0' },
      { site: 'bob.example/api', source: 'Python 3.9', here: null },
    ] })])
    expect([...doc.querySelectorAll('section dl > div')].map(d => d.textContent)).toEqual(['bob.exampleNode.js 22.22.0', 'bob.example/apiNot added'])
    expect(doc.querySelector('section h3')?.textContent).toBe('Applications')
    expect(manualWork(account({ notices: [{ code: 'application-not-started', message: 'x' }] }))[0]).toMatchObject({ id: 'apps', page: 'applications' })
  })

  it('sets a name from the archive as text and reads from the right in Arabic', () => {
    const doc = page('ar', [account({ notices: [{ code: 'symlink-escape', message: '<img src=x onerror=alert(1)>', path: null }] })])
    expect(doc.documentElement.dir).toBe('rtl')
    expect(doc.body.querySelector('img, script')).toBeNull()
    expect(doc.head.querySelectorAll('img, script')).toHaveLength(1)
    expect(doc.body.textContent).toContain('<img src=x onerror=alert(1)>')
    expect(doc.querySelector('h1')?.textContent).toBe('العمل اليدوي بعد النقل')
    const named = page('ar', [account({ notices: [{ code: 'cron-paused', message: 'bob_shop: مهام متوقفة' }] })])
    expect(named.querySelector('.details bdi')?.getAttribute('dir')).toBe('rtl')
  })

  it('keeps a command, a path and a file name in their own order inside an Arabic line', () => {
    const parts = (message: string, path?: string) => [...page('ar', [account({ notices: [{ code: 'cron-paused', message, path }] })])
      .querySelectorAll('.details bdi bdi[dir="ltr"]')].map(n => n.textContent)
    expect(parts('راجع كل مهمة', '*/15 * * * * /usr/bin/php /home/bob/cron.php')).toEqual(['*/15 * * * * /usr/bin/php /home/bob/cron.php'])
    expect(parts('لم تُضبط 404.shtml في الصفحات: لا يوجد تغيير', 'bob.example')).toEqual(['404.shtml', 'bob.example'])
    expect(parts('كان لـ *.bob.example جذر خاص؛ صار يخدم public_html')).toEqual(['*.bob.example'])
    expect(parts('لم يُستورد MySQL: 192.0.2.7 (bob_shop)؛ أضف event_scheduler = ON')).toEqual([])
  })
})
