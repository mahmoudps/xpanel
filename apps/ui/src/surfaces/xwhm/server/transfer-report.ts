import { apiGet } from '../../../lib/api-client.ts'
import { splitCommand } from '../../../lib/commands.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { formatDateTime, isolate } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { colors } from '../../../tokens/tokens.json'
import { formatCount } from './shared.tsx'
import './messages.ts'

/** What was counted at the source and here for one part of an account. */
export interface ArrivalCheck {
  readonly kind: 'files' | 'database' | 'mailbox' | 'site'
  readonly subject?: string
  readonly state: 'passed' | 'failed' | 'differs' | 'unverified'
  readonly source?: number | null
  readonly here?: number | null
  readonly detail?: string
  /** The old mail store the mailbox was read from, kept in the home for a later sync. */
  readonly store?: string
}

export interface ReportNotice {
  readonly code: string
  readonly message: string
  readonly path?: string | null
  /** Commands to run or settings to make here, apart from the words. */
  readonly snippet?: string
  /** A file, a database or mail that did not arrive, not a setting to make again. */
  readonly missing?: boolean
}

export interface AccountReport {
  readonly id: string
  readonly filename: string
  readonly username: string | null
  readonly state: string
  readonly error: string | null
  readonly updatedAt: string
  readonly checks: readonly ArrivalCheck[]
  readonly notices: readonly ReportNotice[]
  /** Absent in an import that was read before its services were listed. */
  readonly services?: readonly SourceService[] | null
  readonly applications?: readonly ArrivedApplication[]
}

/** An application of the account, with what ran it at the source and what runs it here; null where it is not here. */
export interface ArrivedApplication {
  readonly site: string
  readonly source: string | null
  readonly here: string | null
}

/** What the source says of one service of the account: read, not a service it has, or not told by this archive. */
export interface SourceService {
  readonly service: string
  readonly held: 'read' | 'never' | 'unsaid'
  readonly found: number
}

/**
 * The work each notice leaves, the most important first, and the page where it is done. A code that
 * is in no list is shown under `other` with its own words: nothing is left out for being unknown.
 */
const WORK: readonly { readonly id: string; readonly service: string; readonly page?: string; readonly codes: readonly string[] }[] = [
  { id: 'renamed', service: 'databases', page: 'file-manager', codes: ['database-renamed', 'database-user-renamed'] },
  { id: 'databases', service: 'databases', page: 'mariadb', codes: ['database-objects-not-dumped', 'databases-unassigned', 'database-file-too-large'] },
  { id: 'databaseSettings', service: 'databases', page: 'mariadb', codes: ['database-characters', 'database-connection-charset', 'database-sql-mode', 'database-events-off'] },
  { id: 'databaseUsers', service: 'databases', page: 'mariadb', codes: ['grant-dropped', 'grant-unparsed', 'grant-not-carried', 'grants-not-in-backup', 'database-login-of-server'] },
  { id: 'files', service: 'web', page: 'file-manager', codes: ['duplicate-entry', 'home-path-left', 'symlink-escape', 'special-file', 'link-ignored', 'files-not-in-backup', 'files-on-other-disk', 'other-filesystem', 'too-deep', 'unsupported-item'] },
  { id: 'phpCode', service: 'php', page: 'file-manager', codes: ['php-other-endings', 'htaccess-php-unread', 'php-encoded', 'php-encoded-unrunnable', 'phtml-runs-here', 'php-extensions-lacking'] },
  { id: 'mailboxes', service: 'mail', page: 'email-accounts', codes: ['mail-server-missing', 'mail-sign-in-address', 'maildir-orphan', 'mail-quota-unknown', 'mailbox-suspended', 'mail-not-carried', 'mail-file-too-large'] },
  { id: 'domains', service: 'web', page: 'domains', codes: ['domain-overlap', 'domain-skipped', 'domain-without-site', 'docroot-name', 'docroot-outside-home', 'wildcard-docroot', 'wildcard-php-version', 'userdata-missing', 'userdata-unreadable', 'subscription-skipped', 'primary-domain-chosen', 'web-config-not-carried'] },
  { id: 'passwords', service: 'limits', codes: ['password-not-kept', 'database-password-not-kept', 'mailbox-password-not-kept', 'ftp-password-not-kept'] },
  { id: 'weakPasswords', service: 'mail', page: 'email-accounts', codes: ['mailbox-password-weak'] },
  { id: 'cron', service: 'cron', page: 'cron', codes: ['cron-paused', 'cron-off-at-source', 'cron-source-program', 'cron-needs-sudo', 'cron-percent', 'cron-line-skipped', 'cron-variable-skipped', 'cron-mailto-not-carried', 'cron-notify-not-imported', 'cron-not-imported', 'scheduled-task-not-imported', 'system-cron-not-carried', 'cron-file-too-large'] },
  { id: 'php', service: 'php', page: 'php', codes: ['php-version-unknown', 'php-version-differs', 'php-version-installable', 'php-version-not-built', 'php-versions-unread', 'php-selector-unsure', 'php-selector-options', 'php-selector-unused', 'php-settings-not-carried', 'php-settings-above-site', 'php-setting-not-carried', 'php-setting-limited', 'php-uploads-limited', 'source-programs-not-started'] },
  { id: 'remoteDatabase', service: 'databases', page: 'remote-database-access', codes: ['remote-mysql-hosts', 'remote-mysql-any-host', 'remote-mysql-host-unusable', 'remote-mysql-own-address', 'remote-mysql-too-many', 'remote-mysql-not-imported'] },
  { id: 'defaultAddress', service: 'mail', page: 'forwarders', codes: ['default-address-skipped'] },
  { id: 'forwarders', service: 'mail', page: 'forwarders', codes: ['default-address-truncated', 'forwarder-skipped', 'forwarder-unsafe', 'forwarder-truncated', 'forwarder-keeps-copy', 'mail-route-not-imported', 'mail-routing-not-imported', 'mail-routing-unsure'] },
  { id: 'filters', service: 'mail', page: 'email-filters', codes: ['filters-not-imported', 'filter-not-imported', 'spam-not-carried'] },
  { id: 'lists', service: 'mail', page: 'mailing-lists', codes: ['mailing-list-not-imported', 'mailing-list-skipped'] },
  { id: 'listRules', service: 'mail', page: 'mailing-lists', codes: ['mailing-list-changed'] },
  { id: 'autoresponders', service: 'mail', page: 'email-accounts', codes: ['autoresponder-not-imported', 'autoresponder-end-not-kept', 'autoresponder-copy-not-kept', 'autoresponder-tags-kept'] },
  { id: 'webmail', service: 'mail', codes: ['webmail-calendars-not-imported', 'webmail-contacts-not-imported', 'webmail-identity-not-imported', 'webmail-identity-other-address', 'webmail-settings-not-carried'] },
  { id: 'ftp', service: 'ftp', page: 'ftp', codes: ['ftp-server-missing', 'ftp-account-skipped', 'ftp-accounts-not-imported', 'ftp-not-imported', 'ftp-file-too-large'] },
  { id: 'ftpSignIn', service: 'ftp', page: 'ftp', codes: ['ftp-needs-encryption', 'ftp-account-renamed'] },
  { id: 'certificates', service: 'certificates', page: 'ssl', codes: ['ssl-cert-expired', 'ssl-cert-foreign', 'ssl-cert-unbound', 'ssl-cert-unreadable', 'ssl-cert-unusable', 'ssl-key-missing', 'ssl-key-unreadable', 'certificate-key-missing', 'certificate-not-installed', 'ssl-file-too-large'] },
  { id: 'dns', service: 'dns', page: 'zone-editor', codes: ['source-address-unknown', 'dkim-keys-not-imported', 'dnssec-keys-not-imported', 'dns-record-skipped', 'zone-skipped', 'zone-unreadable', 'dns-file-too-large'] },
  { id: 'redirects', service: 'web', page: 'redirects', codes: ['redirect-not-imported', 'redirect-path-not-kept'] },
  { id: 'protection', service: 'web', page: 'directory-privacy', codes: ['protected-directory-open', 'protected-directory-users', 'leech-protection-unreadable'] },
  { id: 'errorPages', service: 'web', page: 'error-pages', codes: ['error-page-not-set'] },
  { id: 'webServer', service: 'web', codes: ['web-config-not-imported', 'web-config-not-everywhere', 'web-file-too-large', 'source-settings-left'] },
  { id: 'account', service: 'limits', codes: ['account-renamed', 'account-suspended', 'site-suspended', 'shell-not-in-plan', 'shell-unknown', 'disk-limit-not-enforced', 'cp-file-missing', 'cp-file-ignored', 'cp-user-mismatch', 'file-too-large', 'plan-name-unusable', 'customer-not-carried', 'reseller-created', 'reseller-not-created', 'reseller-name-unusable'] },
  { id: 'apps', service: 'programs', page: 'applications', codes: ['application-not-carried', 'application-not-added', 'application-plan', 'application-runtime-missing', 'application-packages-failed', 'application-not-started', 'application-version', 'application-variables', 'application-static-files', 'application-path'] },
  { id: 'programs', service: 'programs', codes: ['app-not-carried', 'programs-not-carried', 'git-not-listed'] },
  { id: 'postgresql', service: 'databases', codes: ['postgresql-unsupported'] },
  { id: 'logins', service: 'limits', codes: ['logins-not-imported'] },
]

/** Carried in this server's form, or of use on the old server only: listed, with nothing to do. A note that asks for something is work. */
const SETTLED: ReadonlySet<string> = new Set([
  'account-password-kept', 'application-off', 'autoresponder-subject-changed', 'access-logs-skipped',
  'cagefs-internal', 'certificate-renews', 'cleanup-limit', 'cpanel-internal', 'credentials-file-skipped', 'cron-mailto', 'cron-with-account',
  'database-collations', 'database-definers', 'database-shared', 'disk-limit-raised', 'feature-not-carried', 'feature-plan',
  'filter-translated', 'grant-converted', 'home-path-in-files', 'htaccess-home-path', 'htaccess-php-off', 'htaccess-php-settings', 'limit-converted',
  'limit-not-carried', 'limits-not-stated', 'mail-auth-file', 'mail-elsewhere', 'main-inbox', 'no-limits', 'panel-files-skipped', 'password-file-missing', 'php-setting-converted', 'php-short-tags', 'php-time-limit', 'php-workers',
  'quota-converted', 'remote-mysql-hosts-imported', 'shell-converted', 'shell-jailed', 'shell-none', 'source-database-users-unreadable',
  'error-pages-set', 'spam-carried', 'special-mode-bits', 'ssl-key-unused', 'web-config-kept', 'webmail-contacts',
])

/** The service of data that did not arrive, and of a login whose new password is set with the account's. */
const SERVICE: Readonly<Record<string, string>> = {
  'database-skipped': 'databases', 'mailbox-skipped': 'mail', 'home-missing': 'web', 'not-in-backup': 'web',
  'hardlink-skipped': 'web', 'unsupported-type': 'web', 'control-chars': 'web',
  'database-password-not-kept': 'databases', 'mailbox-password-not-kept': 'mail', 'ftp-password-not-kept': 'ftp',
}

export type ServiceState = 'included' | 'includedWithWork' | 'notIncluded' | 'none' | 'unknown'
const SERVICE_TONE = { included: 'ok', includedWithWork: 'warn', notIncluded: 'bad', none: 'neutral', unknown: 'warn' } as const

/** The review names 1000 notices and counts the others under this code: they can be of any service. */
const CUT = 'warnings-truncated'

const OTHER = 'other'
const workOf = (code: string) => WORK.find(w => w.codes.includes(code))?.id ?? OTHER

export interface ServiceRow {
  readonly service: string
  readonly found: number
  readonly state: ServiceState
  /** Its data that does not come. */
  readonly lost: number
  /** Its items among those of [manualWork]. */
  readonly work: number
}

/** Each service of an account, whether it comes with the transfer and what of it is left, before it starts and after it. */
export function serviceStates(services: readonly SourceService[], notices: readonly ReportNotice[]): readonly ServiceRow[] {
  const cut = notices.some(n => n.code === CUT)
  return services.map(({ service, held, found }) => {
    const open = notices.filter(n => !SETTLED.has(n.code) && (SERVICE[n.code] ?? WORK.find(w => w.codes.includes(n.code))?.service) === service)
    return {
      service,
      found,
      lost: lostData(open).length,
      work: new Set(open.filter(n => !n.missing).map(n => workOf(n.code))).size,
      state: found ? (cut || open.length ? 'includedWithWork' : 'included')
        : open.length ? 'notIncluded'
          : held === 'unsaid' ? 'unknown' : 'none',
    }
  })
}

/** What a person reads under the number of a service: how much is left of it, else its state. */
export function serviceNote(locale: LocaleCode, { state, lost, work }: ServiceRow): { readonly tone: 'ok' | 'warn' | 'bad' | 'neutral'; readonly text: string } {
  const text = (key: string, count?: number) => translate(locale, `xwhmServer.transferServices.${key}`, count === undefined ? undefined : { count })
  if (lost) return { tone: 'bad', text: text('lostCount', lost) }
  if (state === 'includedWithWork' && work) return { tone: 'warn', text: text('workCount', work) }
  return { tone: SERVICE_TONE[state], text: text(`states.${state}`) }
}

export interface WorkItem {
  readonly id: string
  readonly page?: string
  readonly details: readonly ReportNote[]
}

/** What a person reads of a notice, with the commands or settings it gives to copy. */
export interface ReportNote {
  readonly text: string
  readonly snippet?: string
}

/** What an account leaves for a person, in the order of [WORK]. One that did not move is moved again first. */
export function manualWork({ state, notices, checks }: Pick<AccountReport, 'state' | 'notices' | 'checks'>): readonly WorkItem[] {
  if (state === 'failed') return []
  const open = notices.filter(n => !n.missing && !SETTLED.has(n.code))
  const stores = checks.flatMap(c => (c.store && c.state === 'passed' ? [c.store] : []))
  return [
    ...[...WORK, { id: OTHER, page: undefined }].flatMap(({ id, page }) => {
      const details = told(open.filter(n => workOf(n.code) === id))
      return details.length ? [{ id, page, details }] : []
    }),
    ...(stores.length ? [{ id: 'mailStores', page: 'file-manager', details: stores.map(text => ({ text })) }] : []),
  ]
}

const detail = ({ message, path, snippet }: ReportNotice): ReportNote =>
  ({ text: path ? `${message}: ${path.replace(/^[^/]+\/homedir\//, '')}` : message, snippet })

/** The notes of these notices, each once. */
const told = (notices: readonly ReportNotice[]): readonly ReportNote[] =>
  [...new Map(notices.map(detail).map(note => [`${note.text}\n${note.snippet ?? ''}`, note])).values()]
/** The data that does not come. */
export const lostData = (notices: readonly ReportNotice[]) => told(notices.filter(n => n.missing))
/** What changed on the way and leaves nothing to do. */
export const settledNotes = (notices: readonly ReportNotice[]) => told(notices.filter(n => SETTLED.has(n.code)))

const problems = (report: AccountReport) => report.checks.filter(c => c.state !== 'passed')
const missing = (report: AccountReport) => lostData(report.notices)

/** What did not arrive or arrived with another count, a line for each. */
export function notArrived(locale: LocaleCode, report: AccountReport): readonly string[] {
  const text = (key: string) => translate(locale, `xwhmServer.transferReport.${key}`)
  return [
    ...missing(report).map(({ text }) => text),
    ...problems(report).filter(c => c.state === 'failed').map(c => [
      [text(`checks.${c.kind}`), c.subject && isolate(c.subject, locale)].filter(Boolean).join(' '),
      ...(typeof c.source === 'number' ? [`${text('counted')} ${isolate(`${c.here ?? '?'}/${c.source}`, locale)}`] : []),
      ...(c.detail ? [c.detail] : []),
    ].join(' · ')),
  ]
}

type Child = Node | string

/**
 * What an Arabic line shows out of order: a path or command after its last colon, and a word that
 * begins with a digit or a sign, such as `404.shtml` or `*.example.com`.
 */
const TECHNICAL = /((?<=: )[^\p{Script=Arabic}]+$|(?<=\s)[*/.~@[\d][^\s()\u061B\u060C:;,]*[A-Za-z][^\s()\u061B\u060C:;,]*)/u

/**
 * The report as one page that opens in any browser, prints, and needs no server. Names and messages
 * come from a foreign archive: each is set as text, never as markup. `mailClosed` says why mail
 * programs outside cannot send to this server, when they cannot.
 */
export function transferReport(locale: LocaleCode, reports: readonly AccountReport[], mailClosed: string | null, server: string, now: Date): string {
  const text = (key: string, params?: Record<string, string>) => translate(locale, `xwhmServer.transferReport.${key}`, params)
  const doc = document.implementation.createHTMLDocument(text('title'))
  doc.documentElement.lang = locale
  doc.documentElement.dir = locale === 'ar' ? 'rtl' : 'ltr'
  const el = (tag: string, className: string, ...children: readonly Child[]) => {
    const node = doc.createElement(tag)
    if (className) node.className = className
    node.append(...children)
    return node
  }
  const isolated = (dir: 'ltr' | 'rtl', ...children: readonly Child[]) => {
    const node = el('bdi', '', ...children)
    node.dir = dir
    return node
  }
  const technical = (value: string) => isolated('ltr', value)
  // An Arabic sentence that begins with a database or domain name still reads from the right.
  const words = (value: string) => locale === 'ar' && /\p{Script=Arabic}/u.test(value)
    // split() with one capture group puts the technical parts at the odd indexes.
    ? isolated('rtl', ...value.split(TECHNICAL).map((part, index) => (index % 2 ? technical(part) : part)))
    : technical(value)
  // Commands and settings stand by themselves: one click marks the whole block for copying.
  const block = (code: string) => {
    const pre = el('pre', '', code)
    pre.dir = 'ltr'
    const copy = el('button', '', translate(locale, 'apiAccess.copy'))
    copy.setAttribute('type', 'button')
    copy.dataset.copied = translate(locale, 'apiAccess.copied')
    return el('div', 'code', copy, pre)
  }
  const said = (message: string) => {
    const { text: sentence, command } = splitCommand(message)
    return [words(sentence), ...(command ? [block(command)] : [])]
  }
  const noted = (className: string, notes: readonly ReportNote[]) =>
    el('ul', className, ...notes.map(n => el('li', '', words(n.text), ...(n.snippet ? [block(n.snippet)] : []))))
  const charset = doc.createElement('meta')
  charset.setAttribute('charset', 'utf-8')
  const viewport = doc.createElement('meta')
  viewport.name = 'viewport'
  viewport.content = 'width=device-width, initial-scale=1'
  doc.head.prepend(charset, viewport)
  doc.head.append(el('style', '', STYLE), el('script', '', COPY))

  const count = (kind: ArrivalCheck['kind'], report: AccountReport) => {
    const all = report.checks.filter(c => c.kind === kind)
    if (!all.length) return '—'
    // One check counts every file of the home; the other parts have a check each.
    const [home] = all
    if (kind === 'files' && typeof home?.source === 'number') {
      return technical(`${typeof home.here === 'number' ? formatCount(home.here, locale) : '?'}/${formatCount(home.source, locale)}`)
    }
    return technical(`${formatCount(all.filter(c => c.state === 'passed').length, locale)}/${formatCount(all.length, locale)}`)
  }
  const verdict = (report: AccountReport) => {
    if (report.state !== 'imported') return el('span', report.state === 'failed' ? 'bad' : 'warn', text(report.state === 'failed' ? 'notMoved' : 'notFinished'))
    if (missing(report).length) return el('span', 'bad', text('checkNow'))
    if (!report.checks.length) return el('span', 'warn', text('notChecked'))
    if (problems(report).some(c => c.state === 'failed')) return el('span', 'bad', text('checkNow'))
    return problems(report).length ? el('span', 'warn', text('arrivedToCheck')) : el('span', 'ok', text('arrived'))
  }
  const name = (report: AccountReport) => technical(report.username ?? report.filename)
  const row = (cell: string, cells: readonly Child[]) => el('tr', '', ...cells.map(c => el(cell, '', c)))

  doc.body.append(
    el('h1', '', text('title')),
    el('p', '', text('made'), ' ', technical(formatDateTime(now.toISOString(), locale)), ' · ', technical(server)),
    el('p', '', text('intro')),
    ...(mailClosed ? [el('div', 'bad', ...said(mailClosed))] : []),
    el('div', 'wide', el('table', '',
      el('thead', '', row('th', ['account', 'result', 'files', 'databases', 'mailboxes', 'sites', 'toDo'].map(k => text(`columns.${k}`)))),
      el('tbody', '', ...reports.map(r => row('td', [
        name(r), verdict(r), count('files', r), count('database', r), count('mailbox', r), count('site', r),
        technical(formatCount(manualWork(r).length, locale)),
      ]))),
    )),
  )
  for (const report of reports) {
    const section = el('section', '', el('h2', '', name(report), ' ', verdict(report)))
    if (report.services?.length && report.state !== 'failed') {
      const service = (key: string) => translate(locale, `xwhmServer.transferServices.${key}`)
      const states = serviceStates(report.services, report.notices)
      section.append(
        el('h3', '', service('title')),
        el('dl', '', ...states.map(s => el('div', '',
          el('dt', '', service(`services.${s.service}`)),
          el('dd', '', ...(s.found ? [el('strong', '', technical(formatCount(s.found, locale))), ' · '] : []), el('span', serviceNote(locale, s).tone, serviceNote(locale, s).text)),
        ))),
        ...(states.some(s => s.state === 'unknown') ? [el('p', '', service('unknownHint'))] : []),
      )
    }
    if (report.applications?.length) {
      section.append(
        el('h3', '', text('applications')),
        el('dl', '', ...report.applications.map(app => el('div', '',
          el('dt', '', technical(app.site)),
          app.here ? el('dd', '', technical(app.here)) : el('dd', 'bad', text('applicationNotHere')),
        ))),
      )
    }
    if (report.error) section.append(el('div', 'bad', text('stopped'), ' ', ...said(report.error)))
    const lost = missing(report)
    if (lost.length) section.append(el('h3', 'bad', text('missing')), noted('', lost))
    const open = problems(report)
    if (open.length) {
      section.append(el('h3', 'bad', text('unproven')), el('ul', '', ...open.map(c => el('li', '',
        text(`checks.${c.kind}`), ' ', technical(c.subject ?? ''), ': ', stateLabel(locale, c.state),
        ...(typeof c.source === 'number' ? [' · ', text('counted'), ' ', technical(`${c.here ?? '?'}/${c.source}`)] : []),
        ...(c.detail ? [' · ', words(c.detail)] : []),
      ))))
    } else if (report.checks.length) {
      section.append(el('p', 'ok', text('allProven')))
    }
    const work = manualWork(report)
    if (work.length) {
      section.append(el('h3', '', text('byHand')), el('ol', '', ...work.map(w => el('li', '',
        el('span', 'box'), text(`work.${w.id}`),
        ...(w.page ? [' ', el('strong', '', `${text('page')} ${translate(locale, `nav.pages.xpanel.${w.page}`)}`)] : []),
        noted('details', w.details),
      ))))
    } else if (report.state === 'imported') {
      section.append(el('p', '', text('nothingByHand')))
    }
    const settled = settledNotes(report.notices)
    if (settled.length && report.state !== 'failed') {
      section.append(el('details', '', el('summary', '', text('settled')), noted('details', settled)))
    }
    doc.body.append(section)
  }
  return `<!doctype html>\n${doc.documentElement.outerHTML}\n`
}

/** The page carries its colours with it: it is read without the panel's styles. */
const { light, dark } = colors
const either = (role: 'bg' | 'text' | 'line' | 'ok' | 'warn' | 'bad' | 'code' | 'codeText') => `light-dark(${light[role]},${dark[role]})`
/** Copies the block beside the pressed button; where the browser forbids that, it selects the block. */
const COPY = `addEventListener('click',async({target:b})=>{
if(b.tagName!=='BUTTON'||b.disabled)return
const code=b.nextElementSibling,name=b.textContent
try{await navigator.clipboard.writeText(code.textContent)}catch{return getSelection().selectAllChildren(code)}
b.textContent=b.dataset.copied;b.disabled=true
setTimeout(()=>{b.textContent=name;b.disabled=false},2000)
})`
const STYLE = `
:root{color-scheme:light dark}
body{font:14px/24px system-ui,"Segoe UI",Tahoma,sans-serif;max-width:70rem;margin:0 auto;padding:24px 16px;background:${either('bg')};color:${either('text')}}
h1{font-size:26px;line-height:36px;margin:0}h2{font-size:20px;line-height:28px;margin:0 0 8px}h3{font-size:16px;margin:16px 0 8px}
section{border-top:1px solid ${either('line')};margin-top:32px;padding-top:24px}
.wide{overflow-x:auto}table{border-collapse:collapse;width:100%}
th,td{border-bottom:1px solid ${either('line')};padding:8px;text-align:start;vertical-align:top}
h2 span{font-size:14px}.ok{color:${either('ok')}}.warn{color:${either('warn')}}.bad{color:${either('bad')}}
.code{position:relative;direction:ltr;margin:8px 0;border-radius:6px;background:${either('code')};color:${either('codeText')}}
.code button{position:absolute;inset-block-start:7px;inset-inline-end:8px;min-block-size:32px;padding:0 12px;border:1px solid color-mix(in srgb,currentColor 25%,transparent);border-radius:6px;background:none;color:inherit;font:13px/20px system-ui,Tahoma,sans-serif;cursor:pointer}
pre{margin:0;padding:12px 88px 12px 16px;min-block-size:22px;font:13px/22px ui-monospace,Consolas,monospace;white-space:pre-wrap;overflow-wrap:anywhere;user-select:all}
ol>li{margin-block-end:12px}.details{font-size:13px;overflow-wrap:anywhere}
dl{display:grid;grid-template-columns:repeat(auto-fill,minmax(11rem,1fr));gap:16px;margin:8px 0}dd{margin:0}
.box{display:inline-block;inline-size:12px;block-size:12px;border:1px solid;margin-inline-end:8px}
@media print{.code{background:none;color:inherit;border:1px solid}.code button{display:none}:root{color-scheme:light}body{background:none}section{break-inside:avoid-page}}
`

/** Downloads the report of one import, or of those among all of them that `chosen` names. */
export async function downloadReport(locale: LocaleCode, id: string | null, chosen?: ReadonlySet<string>): Promise<void> {
  const { imports, mailClosed } = await apiGet<{ imports: readonly AccountReport[]; mailClosed: string | null }>(`/api/transfers/cpanel-imports/report${id ? `?id=${id}` : ''}`)
  const reports = chosen ? imports.filter(report => chosen.has(report.id)) : imports
  downloadTextFile(
    transferReport(locale, reports, mailClosed, window.location.hostname, new Date()),
    `transfer-report${id && reports[0]?.username ? `-${reports[0].username}` : ''}.html`,
    'text/html;charset=utf-8',
  )
}
