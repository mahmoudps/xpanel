// Fills a read's reply from the declared schema (rust/crates/xpanel-contract/src/reply_bodies.json), so
// every page of the audit can be measured with a full, a short or an empty server. The same call always
// gives the same data for one `now`.
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { records } from './reply-records.mjs'

const replies = Object.entries(JSON.parse(readFileSync(
  new URL('../../../rust/crates/xpanel-contract/src/reply_bodies.json', import.meta.url), 'utf8')))
  .map(([key, schema]) => {
    const words = key.split(' ')
    const [pattern, view = ''] = words.at(-1).split('?')
    return { surface: words.length === 3 ? words[0] : null, method: words.at(-2), parts: pattern.split('/'), view, schema }
  })
const SURFACES = { xpanel: 'account', xwhm: 'server', xmail: 'mailbox' }

/** The reply declared for one read, chosen as `declared` in reply.rs chooses it. */
function declared(surface, url) {
  const [path, query = ''] = url.split('?')
  const parts = path.split('/')
  const named = replies.filter(r => r.method === 'GET' && (!r.surface || r.surface === SURFACES[surface])
    && (!r.view || query.split('&').includes(r.view)) && r.parts.length === parts.length
    && r.parts.every((part, i) => part === '{param}' || part === parts[i]))
  const open = r => r.parts.filter(part => part === '{param}').length * 2 + (r.view ? 0 : 1)
  return named.sort((a, b) => open(a) - open(b))[0]
}

// Values of fields whose own schema names none: the words the interface has a label for, by the area of the call
// (`/api/alerting/…`), then what other replies name for the same field.
const labelsOfShell = JSON.parse(readFileSync(new URL('../../../apps/ui/src/lib/locales/en.json', import.meta.url), 'utf8'))
const SHARED = {
  severity: ['warning', 'info', 'critical'], category: ['monitoring', 'security'], outcome: ['ok', 'denied'], trigger: ['scheduled', 'manual'],
  scope: ['account', 'domain'], provider: ['cloudflare', 'local'], origin: ['upload', 'account'], comparator: ['over', 'under'],
  engine: ['mariadb', 'postgresql'], role: ['administrator', 'operator'], result: ['sent'], phase: ['verify'], runtime: ['php'],
  surface: ['xpanel', 'xwhm', 'xmail'], frequency: ['daily', 'weekly'], source: ['account', 'server'], kind: ['full'], mode: ['automatic'],
  specialties: ['server', 'security', 'web', 'mail'],
}
function valuesOf(name, call) {
  const area = call.split('/').find(part => typeof labelsOfShell[part] === 'object')
  const labels = area && labelsOfShell[area][name]
  if (labels && typeof labels === 'object') return Object.keys(labels)
  // The rules of the alert catalog are known by their own names.
  if (area === 'alerting' && name === 'id' && /rules$/.test(call)) return Object.keys(labelsOfShell.alerting.rule)
  return SHARED[name.replace(/\[\]$/, '')]
}

const LISTS = { long: 40, short: 2, empty: 0 }
// A list inside a record, and the lists a server never holds forty of.
const NESTED = { long: 3, short: 1, empty: 0 }
const EXCEPTIONS = { long: 3, short: 1, empty: 0 }
const BOUNDED = {
  phpVersions: 5, availablePhpVersions: 5, versions: 4, plans: 8, nameservers: 2, nameServers: 2, services: 12,
  engines: 2, steps: 6, checks: 10, phases: 6, channels: 5, roles: 4, profiles: 4, locales: 2, languages: 2,
  offeredLocales: 2, networks: 4, interfaces: 3, listeners: 3, mounts: 4, disks: 4, filesystems: 4, scopes: 6,
  sections: 5, folders: 8, extensions: 24, agents: 3, protocols: 3, providers: 4, resolvers: 2, sources: 3,
  plugins: 5, ports: 5, cache: 2, runtimes: 3, excluded: 3, python: 5, writers: 1, options: 5, variables: 12, nodes: 4, stacks: 4, categories: 6, templates: 6, identities: 4,
}
// Lists the server itself keeps short, or that are short on every server: the call, how many, and which list if not all.
const SHORT_LISTS = [
  [/plugin/, 5], [/\/server\/support$/, 10], [/\/mail-log\/monitor/, 10], [/\/change-log$/, 10, 'entries'], [/\/isolation\/policy$/, 5], [/\/intrusion$/, 16, 'jails'],
  [/\/(?:antivirus|virus-scan)$/, 10, 'scans'], [/\/web-stack$/, 3, 'profiles'], [/\/backups\/workspace/, 4, 'destinations'], [/\/host-tools\/swap$/, 2], [/\/account\/website-backups/, 10, 'backups'], [/\/account\/home$/, 8, 'recentAudit'], [/\/server\/assistant$/, 1, 'allowList'],
  [/\/transfers\/credentials$/, 3], [/\/backups\/workspace/, 3, 'profiles'],
]
// Real answers that name what else runs on this machine and change from run to run: the audit uses generated ones.
const OF_THIS_MACHINE = /^\/api\/server\/(?:software\/|software-center$|updates\/|application-projects$|applications$|composer$|php\/|info$|support$|services|service-manager$|monitoring\/|server-observation\/|server-limits$|host-tools\/|tuning$)/
const EXCEPTIONAL_LIST = /^(problems|issues|conflicts|warnings|errors|failures|missing|refus|blockers|gaps|duplicates|orphan|unsecured|unmapped|pending|locked|expected|removed|removals|announcements|skipped|disabledFeatures|disabledPages)/
const EXCEPTIONAL = /^(error|failure|failed|refus|reason|expiryReason|delayReason|problem|conflict$|issue$|warning|suspend|trash|purge|delet|revok|cancel|locked|blocked|lastError|syncError|stop|rollback|impersonation|handoff|movingTo|migration|brokenAt|nextCursor|recovery)/
const FALSE = /(suspend|truncat|pending|stale|dirty|locked?$|invalid|verificationRequired|stateChanged|cancelRequested|recoveryRequired|held|skip|offline|required|trashed|blocked|paused|broken|partial|unread|flagged|expired|exceeded|over[A-Z]|failing|critical|readOnly|anonymous|wildcard|gated|refuse|drift|replaceInvalid|matchesSent|receiptCandidate|readReceipt|development|dryRun|limited|possible|remove|needs|deny|disable)/i
const HEALTHY = ['active', 'ok', 'read', 'ready', 'applied', 'saved', 'available', 'running', 'enabled', 'enforced', 'valid',
  'connected', 'healthy', 'match', 'clean', 'complete', 'configured', 'wired', 'linked', 'succeeded', 'sent', 'executed',
  'verified', 'parsed', 'current', 'published', 'signed', 'subscribed', 'set', 'enrolled', 'qualified', 'live', 'updated',
  'On', 'on', 'info', 'monitoring', 'automatic', 'account', 'primary', 'fpm', 'mariadb', 'manual']
const UNHEALTHY = /unavail|missing|fail|error|drift|not[-_ ]|unknown|unverified|absent|invalid|disabled|denied|refused|reject|down|expired|critical|damaged|suspended|cancel|unconfigured|incomplete|attention|reset|other-/i
const PROGRESS = /^(running|queued|pending|terminating)$/

const WORDS = ['northwind', 'olive-press', 'blue-harbor', 'cedar-clinic', 'summit-travel', 'lumen-studio', 'granite-works',
  'coral-books', 'atlas-legal', 'meadow-school', 'copper-kettle', 'signal-news', 'juniper-foods', 'harvest-market', 'orbit-labs',
  'maple-dental', 'riverside-hotel', 'quartz-design', 'falcon-logistics', 'amber-bakery', 'pioneer-tools', 'violet-events',
  'stonebridge', 'horizon-energy', 'willow-care', 'delta-motors', 'crescent-media', 'evergreen-homes', 'lantern-press',
  'mosaic-tiles', 'nimbus-hosting', 'opal-jewelry', 'pine-valley', 'quill-writers', 'redwood-bank', 'silver-cinema',
  'terrace-cafe', 'urban-cycles', 'velvet-salon', 'windmill-farm']
const PEOPLE = ['Lina Haddad', 'Omar Nasser', 'Sara Klein', 'Daniel Ortiz', 'Maya Suleiman', 'Jonas Weber', 'Rana Khalil',
  'Peter Novak', 'Huda Saleh', 'Emma Fischer']
const UNITS = ['nginx.service', 'php8.4-fpm.service', 'mariadb.service', 'postfix.service', 'dovecot.service',
  'pdns.service', 'pure-ftpd.service', 'redis-server.service', 'rspamd.service', 'crowdsec.service', 'apache2.service',
  'xpanel-api.service', 'xpanel-agent.service', 'postgresql.service']
const PACKAGES = ['php8.4-mbstring', 'openssl', 'nginx', 'mariadb-server', 'imagick', 'curl', 'git', 'redis-server', 'zlib1g',
  'libxml2', 'python3', 'composer']
const SENTENCES = ['The last check finished without a problem.', 'Applied to the sites of this account.',
  'Mail that matches this rule is moved to the archive folder and kept for thirty days.', 'Added during the first setup.',
  'Copied from the previous server together with its settings, its certificates and its scheduled tasks.']
const ARABIC = ['انتهى آخر فحص بدون مشاكل.', 'تنتقل المواقع إلى الخادم الجديد ليلة الجمعة، وقد يتوقف البريد بضع دقائق.', 'أضيفت أثناء الإعداد الأول.']
const SUBJECTS = ['Invoice 2044 for March', 'Your booking is confirmed', 'Weekly report', 'Re: contract renewal and the new price list for the coming year',
  'Password changed']
const PHP = ['8.4', '8.3', '8.2', '8.1', '8.5']
const GIB = 1024 ** 3

const hash = text => createHash('sha256').update(text).digest('hex')
const pick = (list, i) => list[i % list.length]
const words = name => name.replace(/([a-z])([A-Z])/g, '$1 $2').replace(/^./, c => c.toUpperCase())
const slug = i => pick(WORDS, i) + (i >= WORDS.length ? `-${i}` : '')
// One name in the list is as long as a real host name gets.
const domain = i => (i === 4 ? 'customer-portal.staging.summit-travel-agency.example.com' : `${slug(i)}.example`)
const mailbox = i => `${pick(PEOPLE, i).toLowerCase().replace(' ', '.')}@${domain(i)}`
const user = i => slug(i).replace(/\W/g, '').slice(0, 12)
const entity = list => list.replace(/ies$/, 'y').replace(/(s|x|ch|sh)es$/, '$1').replace(/s$/, '')
const uuid = text => hash(text).replace(/^(.{8})(.{4})(.{4})(.{4})(.{12}).*$/, '$1-$2-$3-$4-$5')
const schemaTypes = schema => [schema.type ?? []].flat()

function named(ctx) {
  const { list, i } = ctx
  if (/domain|zone|site|vhost|host|certificate|csr/i.test(list)) return domain(i)
  if (/mailbox|recipient|sender|suppress|subscriber|identit/i.test(list)) return mailbox(i)
  if (/user|account|login|owner|reseller/i.test(list)) return user(i)
  if (/member|contact|person|people|device/i.test(list)) return pick(PEOPLE, i) + (i >= PEOPLE.length ? ` ${i}` : '')
  if (/database|schema/i.test(list)) return `${user(i)}_shop`
  if (/table/i.test(list)) return `wp_${user(i)}`
  if (/service|unit|process/i.test(list)) return i < UNITS.length ? UNITS[i].replace('.service', '') : `worker-${i}`
  if (/package|module|extension|component|vendor/i.test(list)) return i < PACKAGES.length ? PACKAGES[i] : `php8.4-${user(i)}`
  if (/nameserver/i.test(list)) return `ns${i + 1}.example.com`
  if (/file|archive|backup|attachment|cop(y|ies)|log/i.test(list)) return `${slug(i)}-2026-12-${String(i % 28 + 1).padStart(2, '0')}.tar.gz`
  if (/folder|director|calendar|book|group|list/i.test(list)) return words(slug(i).replace('-', ' '))
  if (/plan/i.test(list)) return `${words(pick(['starter', 'business', 'professional', 'agency'], i))} ${(i + 1) * 10} GB`
  if (/network|interface/i.test(list)) return `eth${i}`
  return slug(i)
}

function time(name, ctx) {
  const step = (ctx.i + 1) * 5 * 3600_000
  const future = /next|expire|notAfter|until|ends|deadline|dtend|scheduledAt|availableAt/i.test(name)
  return new Date(ctx.now + (future ? 24 : -1) * step).toISOString()
}

/** Text for a field, by its name. The first rule that matches decides. */
const TEXT = [
  [/(Id|^id)$/, (n, c) => (n === 'id' && !c.depth ? c.param : null)
    ?? uuid(n === 'id' ? `${entity(c.list) || 'record'}:${c.path}` : `${n.slice(0, -2).replace(/^.*(?=(Domain|Account|Plan)$)/, '').toLowerCase()}:${1 + c.i % (c.mode === 'long' ? 20 : 1)}`)],
  [/^(day|bandwidthReliefDate|reliefThrough)$/, (n, c) => new Date(c.now - c.i * 86400_000).toISOString().slice(0, 10)],
  [/(At|Date|^at|^since|^until|^mtime|^time|^date|^created|^dtstart|^dtend|^expires|^notAfter|^notBefore|deadline|Seen|^lastUpdate|^oldest|^from[A-Z].*Time)$/, time],
  [/^(en|ar)$/, (n, c) => pick(n === 'en' ? SENTENCES : ARABIC, c.i)],
  [/^siteType$/, (n, c) => pick(['php', 'static', 'node'], c.i)],
  [/^handler$/, () => 'fpm'],
  [/shell$/i, () => 'jailed'],
  [/^(action|op|operation)$/, (n, c) => pick(['auth.login', 'handoff.issued', 'team.login', 'server.web_stack.applied', 'team.password_set'], c.i)],
  [/^target$/, (n, c) => domain(c.i)],
  [/month$/i, (n, c) => new Date(c.now - c.i * 30 * 86400_000).toISOString().slice(0, 7)],
  [/revision|checksum|sha256|digest|entryHash|prevHash|^hash|commit|^rev$|^head$/i, (n, c) => hash(`${n}:${c.path}`).slice(0, /commit|rev$|head/.test(n) ? 12 : 64)],
  [/fingerprint|^pin$/i, (n, c) => hash(c.path).slice(0, 40).toUpperCase().match(/../g).join(':')],
  [/publicKey|^key$/i, (n, c) => (n === 'key' && c.depth ? `${pick(['memory_limit', 'max_connections', 'upload_max_filesize', 'query_cache_size'], c.i)}${c.i > 3 ? `_${c.i}` : ''}` : `ssh-ed25519 ${hash(c.path)} admin@example.com`)],
  [/phpVersion|^php$/i, (n, c) => pick(PHP, c.i)],
  [/version|^release$|^kernel$|^installed$|^candidate$|^mariadb$|^postgresql$/i, (n, c) => (/php/i.test(c.list + c.parent) || n.endsWith('[]') ? pick(PHP, c.i) : `${8 + c.i % 4}.${c.i % 10}.${(c.i * 7) % 20}`)],
  [/ipv6/i, (n, c) => `2001:db8::${(c.i + 16).toString(16)}`],
  [/cidr|subnet/i, (n, c) => `203.0.${100 + c.i}.0/24`],
  [/^(ip|ips\[\]|lastUsedIp|client|clientIp|gateway|bindAddress|bind_address|publicAddress|extraIps|allowedIps.*|denyIps.*|ipAllow.*|ipDeny.*|allow\[\]|allowList\[\]|delegatedIps.*|resolvers\[\])|ipv4|^sharedIp/i, (n, c) => `203.0.113.${c.i % 250 + 1}`],
  [/^address$/, (n, c) => (/ip|unallocated|ban|pool|nameserver|interface|address|peer|client$/i.test(c.list + c.parent) ? `203.0.113.${c.i % 250 + 1}` : mailbox(c.i))],
  [/url|link$|origin|href|^uri$|endpoint$|remote$/i, (n, c) => `https://${domain(c.i)}/${pick(WORDS, c.i + 5)}`],
  [/email|mailbox|^(to|from|cc|sender|recipient|replyTo|copyTo|forwardTo|login|saslUsername|alwaysBcc|fromAddress|moderator|moderators\[\]|members\[\]|organizer)$/i, (n, c) => mailbox(c.i)],
  [/^(domains?|domainName|zones?|zoneName|hosts?|hostname|site|primaryDomain|panelDomain|mailDomain|sourceDomain|targetDomain|ptrHostname|heloHostname|helo|upstream|commonName|server|virtualHost|.*Hostname|.*[dD]omains|names|unsecuredDomains|accountsWithoutRole|allowedHosts)(\[\])?$/, (n, c) => domain(c.i)],
  [/^(users?|username|owner|ownerUsername|actor|account|accounts|createdBy|updatedBy|acknowledgedBy|resolvedBy|installedBy|grantedBy|linuxUser|principal|admin|caller|.*Username|member|group|groups|logins|issuer|subject_user)(\[\])?$/, (n, c) => (n === 'issuer' ? "Let's Encrypt R11" : user(c.i))],
  [/database|^db$/i, (n, c) => `${user(c.i)}_shop`],
  [/^repositor(y|ies)(\[\])?$/, (n, c) => `/home/browserowner/${slug(c.i)}`],
  [/path|directory|^dir$|docRoot|^home$|^root$|folder|^mount$|ftpDir|confDir|zoneDir|^executable$|^binary$|script|dropIn|location|^filesystem$|^device$|^file$|^clientFile$/i, (n, c) => (/^(folder)$/.test(n) ? pick(['INBOX', 'Archive', 'Sent', 'Junk'], c.i) : /^(mount|filesystem|device)$/.test(n) ? pick(['/', '/home', '/var', '/backup'], c.i) + (c.i > 3 ? c.i : '') : `/home/browserowner/${slug(c.i)}/public_html`)],
  [/filename/i, (n, c) => `${slug(c.i)}.pdf`],
  [/^(schedule|cron|onCalendar|expression)/i, (n, c) => `${c.i % 60} 3 * * *`],
  [/time_?zone/i, () => 'Europe/Berlin'],
  [/locale|^language$|^tag$|inheritedLocale/i, (n, c) => pick(['en', 'ar'], c.i)],
  [/nativeName/i, (n, c) => pick(['English', 'Deutsch'], c.i)],
  [/color/i, () => '#1a51c2'],
  [/^country/i, (n, c) => pick(['DE', 'PS', 'JO', 'US', 'FR'], c.i)],
  [/^(command|comm$|args|sql|query|request|useLine)/i, (n, c) => (n === 'comm' ? pick(['php-fpm8.4', 'nginx', 'mariadbd'], c.i) : `/usr/bin/php8.4 /home/browserowner/${slug(c.i)}/artisan schedule:run`)],
  [/userAgent/i, (n, c) => pick(['Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/143.0', 'curl/8.17.0'], c.i)],
  [/^subject$|previewText|^question$/i, (n, c) => pick(SUBJECTS, c.i)],
  [/lines\[\]|^line$|^lastLine$/, (n, c) => `2026-12-21T08:${String(c.i % 60).padStart(2, '0')}:12Z host xpanel[${800 + c.i}]: request finished in ${c.i * 3 + 12} ms`],
  [/^(text|content|body|html|output|preview|yaml|before|after|data|log|evidence|compiledSieve|signature|reconcile|spam|modsecurity|template)$/i, (n, c) => (c.depth > 1 ? pick(SENTENCES, c.i) : Array.from({ length: c.mode === 'long' ? 40 : 2 }, (_, k) => `${pick(['server', 'location', 'limit', 'allow'], k)} ${slug(k)};`).join('\n'))],
  [/message|description|summary|detail|note|comment|hint|explanation|advice|purpose|help|warning|problem|reason|error|refus|footer|welcome|notice/i, (n, c) => pick(SENTENCES, c.i)],
  [/^(unit)$/, (n, c) => (c.parent === 'meter' ? 'items' : /metric|item|fact/i.test(c.list + c.parent) ? '%' : pick(UNITS, c.i))],
  [/^(units\[\])$/, (n, c) => pick(UNITS, c.i)],
  [/^(kinds?|type|contentType)(\[\])?$/i, (n, c) => (n === 'contentType' ? 'application/pdf' : pick(['A', 'CNAME', 'MX', 'TXT'], c.i))],
  [/^(state|status|active|enabled|mode|live|observed|desired|savedState|currentState)$/, n => (n === 'enabled' ? 'enabled' : n === 'mode' ? 'automatic' : 'active')],
  [/^code$/, (n, c) => `NOTICE_${c.i + 1}`],
  [/currency/i, () => 'USD'],
  [/^size$/, (n, c) => `${c.i + 1}.4 GB`],
  [/(^|[a-z])ports?(\[\])?$/i, (n, c) => String(8000 + c.i)],
  [/^(name|title|label|displayName|fullName|fn|companyName|productName|prettyName|summaryValues\[\]|plan|item|model|agent|channelName|component|application|app|appId|module|package|service|image|repository|branch|project)/i, (n, c) => (n === 'fn' || n === 'fullName' ? pick(PEOPLE, c.i) : named({ ...c, list: /^(name|title|label|displayName|item)$/.test(n) ? c.list || c.parent : n }))],
  [/^(packages|modules|extensions|available|phpExtensions|installable|requires|requiredBy|extraPackages|deps)\[\]$/i, (n, c) => (c.i < PACKAGES.length ? PACKAGES[c.i] : `php8.4-${user(c.i)}`)],
]

/** A number for a field, by its name. */
const NUMBERS = [
  [/^(timestamp|bootTime|modifiedAt|sourceFetchedAt|expiresAt|eligibleAt|at)$/, (n, c) => c.now - (c.i + 1) * 3600_000],
  [/percent|util|share|progress/i, (n, c) => 12 + (c.i * 13) % 70],
  [/(total|limit|max|capacity)\w*bytes|bytesTotal/i, () => 480 * GIB],
  [/(avail|free|remain)\w*(bytes|kb)/i, () => 210 * GIB],
  [/bytes|size$/i, (n, c) => Math.round((c.i % 9 + 1) * 0.37 * GIB)],
  [/(bps|PerSec|PerSecond)$/i, (n, c) => (c.i % 9 + 1) * 48_000],
  [/(total|limit|max)\w*mb|^limitMb|^maxMb/i, () => 10_240],
  [/(mb|mib)$/i, (n, c) => (c.i % 9 + 1) * 320],
  [/^load|psi/i, (n, c) => (c.i % 9) * 0.21 + 0.34],
  [/^(uid|gid)$/, (n, c) => 1001 + c.i],
  [/^p?pid$/, (n, c) => 2100 + c.i],
  [/port(s\[\])?$/i, (n, c) => pick([443, 80, 25, 993, 22, 3306, 5432, 8080], c.i) + (c.i > 7 ? c.i : 0)],
  [/^(httpStatus|statusCode|status)$/, () => 200],
  [/^decimals$/, () => 1],
  [/^(id|keyId|newKeyId|uids\[\]|slot|tag|position|line|seq|sequence|number|step|generationId|currentGeneration)$/, (n, c) => c.i + 1],
  [/ttl$/i, () => 3600],
  [/uptime/i, () => 1_468_000],
  [/seconds|sec$/i, (n, c) => 30 * (c.i % 9 + 1)],
  [/ms$/i, (n, c) => 140 * (c.i % 9 + 1)],
  [/(minutes|min|hours|days|months|weekly|monthly|weekday)$/i, () => 6],
  [/^(value|current|avg|input|output)/, (n, c) => 20 + (c.i * 17) % 60],
]
const SETTING = /max|min|limit|score|threshold|burst|rate|per[A-Z]|daily|hourly|workers|servers|children|version|cores|bits|width|height|decimals|priority|serial/i
const ABNORMAL = /fail|error|problem|warning|critical|unavailable|omitted|skipped|dropped|unmanaged|unparsed|conflict|expired|deferred|bounced|rejected|drift|lost|infected|unmeasured|untrusted|unsupported|notProbed|unmapped|pending|trashed/i

function number(name, ctx) {
  const rule = NUMBERS.find(([test]) => test.test(name))
  if (rule) return rule[1](name, ctx)
  if (SETTING.test(name)) return 20
  // A count follows the lists: many, a few or none.
  if (ABNORMAL.test(name)) return ctx.mode === 'long' ? 2 : 0
  return /^total$/.test(name) && !ctx.depth ? LISTS[ctx.mode] : { long: 120 + ctx.i * 7, short: 2, empty: 0 }[ctx.mode]
}

function text(name, ctx) {
  const rule = TEXT.find(([test]) => test.test(name))
  return rule ? rule[1](name, ctx) : `${words(name.replace('[]', ''))} ${ctx.i + 1}`
}

// A long list holds one or two records in another state, as on a server in use.
const ODD = [3, 11]
/** One of the known values: a record keeps to the healthy ones, but for the odd one. */
function known(examples, ctx) {
  const healthy = HEALTHY.find(value => examples.includes(value)) ?? examples.find(value => !UNHEALTHY.test(value) && !PROGRESS.test(value))
  const stateful = examples.some(value => UNHEALTHY.test(value) || PROGRESS.test(value))
  if (!ctx.depth) return healthy ?? examples[0]
  if (stateful) return ODD.includes(ctx.i) ? pick(examples.filter(value => !PROGRESS.test(value)), ctx.i) : healthy ?? examples[0]
  return pick(examples, ctx.i)
}

const IDENTITY = ['id', 'key', 'kind', 'name', 'type', 'metric']

function list(schema, real, name, ctx) {
  const items = schema.items ?? {}
  const record = schemaTypes(items).includes('object')
  const catalogue = record && IDENTITY.map(key => [key, items.properties?.[key]?.examples]).find(([, values]) => values?.length > 2)
  const kept = real?.map((value, i) => fill(items, value, name, { ...ctx, list: name, i, depth: ctx.depth + 1, path: `${ctx.path}.${i}` })) ?? []
  // A list whose records are named by known values is a fixed set: one record for each, whatever the mode.
  if (catalogue && /^(id|key|metric)$/.test(catalogue[0])) {
    const [key, values] = catalogue
    const missing = values.filter(value => !kept.some(item => item?.[key] === value))
    return [...kept, ...missing.map((value, i) => ({ ...fill(items, undefined, name, { ...ctx, list: name, i, depth: ctx.depth + 1, path: `${ctx.path}.${i}` }), [key]: value }))]
  }
  // Only the server knows the records of a list the schema leaves open.
  if (!schemaTypes(items).length || (record && !items.properties)) return kept
  if (items.examples) return ctx.mode === 'empty' ? kept : [...new Set([...kept, ...items.examples])]
  const few = SHORT_LISTS.find(([call, , only]) => call.test(ctx.call) && (!only || only === name))?.[1] ?? Infinity
  const values = record && items.properties?.id && valuesOf('id', ctx.call)
  // A record without a name is shown by its id: that one reads as a name.
  if (record && !Object.keys(items.properties ?? {}).some(key => /name|label|title|domain|address|email|path|subject|login|host|file/i.test(key))) ctx = { ...ctx, nameless: true }
  let length = (EXCEPTIONAL_LIST.test(name) ? EXCEPTIONS : ctx.depth ? NESTED : LISTS)[ctx.mode]
  if (!record && !/^lines|^logs/.test(name)) length = Math.min(length, 8)
  length = Math.min(length, BOUNDED[name] ?? few, ctx.limit, values ? values.length : Infinity)
  for (let i = kept.length; i < length; i++) {
    kept.push(fill(items, undefined, record ? name : `${name}[]`, {
      ...ctx, list: name, i, depth: ctx.depth + 1, path: `${ctx.path}.${i}` }))
  }
  return kept
}

function fill(schema, real, name, ctx) {
  const types = schemaTypes(schema)
  const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value)
  if (types.includes('object') || schema.properties) {
    if (!isObject(real) && real !== undefined && real !== null) return real
    // A failure, a refusal or a running recovery is not part of a healthy reply.
    if (!isObject(real) && types.includes('null') && (EXCEPTIONAL.test(name) || ctx.mode === 'empty')) return null
    const out = { ...real }
    for (const [key, field] of Object.entries(schema.properties ?? {})) {
      const absent = out[key] === undefined
      if (absent && EXCEPTIONAL.test(key) && !schema.required?.includes(key)) continue
      out[key] = fill(field, out[key], key, { ...ctx, parent: name })
    }
    // The total of a list counts its rows; a full page of a longer list counts the whole list.
    const rows = Math.max(-1, ...Object.values(out).filter(value => Array.isArray(value) && value.some(isObject)).map(value => value.length))
    if (!ctx.depth && !name && typeof out.total === 'number') out.total = rows < ctx.limit ? Math.max(rows, 0) : Math.max(rows, LISTS[ctx.mode])
    return out
  }
  if (types.includes('array')) {
    if (!Array.isArray(real) && types.includes('null') && ctx.mode === 'empty') return null
    return list(schema, Array.isArray(real) ? real : [], name, ctx)
  }
  const healthy = schema.examples && known(schema.examples, { ...ctx, depth: 0 })
  if (typeof real === 'string') {
    // The local server has no web, mail or database engine: every mode shows the page of a server that does.
    // A record's own name, such as the check `drift`, is not a state.
    if (schema.examples && !IDENTITY.includes(name) && UNHEALTHY.test(real) && healthy !== undefined) return healthy
    return EXCEPTIONAL.test(name) && !ctx.depth ? (types.includes('null') ? null : '') : real
  }
  if (typeof real === 'number') return real
  if (typeof real === 'boolean') return FALSE.test(name) || ctx.depth ? real : true
  if (!types.length) return real !== undefined ? real : /^bandwidthMbMonth$/.test(name) ? 'unlimited' : /mb$|limit|max|caps|domains|databases|users|mailboxes|aliases|accounts|iops|bps|percent|processes/i.test(name) ? number(`max${name}`, ctx) : null
  const nullable = types.includes('null')
  // The server names its own services: one without a unit has none.
  if (real === null && name === 'unit') return null
  if (nullable && (EXCEPTIONAL.test(name) || ctx.mode === 'empty' || (real === null && ctx.depth && ctx.i % 4 === 3))) return null
  if (types.includes('boolean')) return !FALSE.test(name) || (ctx.depth > 0 && ctx.i === 5)
  if (types.includes('number')) return number(name, ctx)
  if (schema.examples) return known(schema.examples, ctx)
  const values = valuesOf(name, ctx.call)
  if (values) return name === 'id' ? pick(values, ctx.i) : known(values, ctx)
  if (name === 'id' && ctx.depth && ctx.nameless) return `${entity(ctx.list)}-${slug(ctx.i)}`
  return EXCEPTIONAL.test(name) ? '' : text(name, ctx)
}

/**
 * The reply of a server with many (`long`), two (`short`) or no (`empty`) records; undefined for a read without
 * a declared reply. What the real reply holds stays; `now` is the moment the dates count from.
 */
export function completeReply(surface, url, real, { mode, now }) {
  if (!Object.hasOwn(LISTS, mode)) throw new Error('Use long, short or empty')
  const reply = declared(surface, url)
  const [path, query] = url.split('?')
  if (!reply) return records('GET', path, real, { mode, now })
  const asked = new URLSearchParams(query)
  const limit = Number(asked.get('limit') ?? asked.get('pageSize')) || Infinity
  const at = reply.parts.lastIndexOf('{param}')
  const param = at < 0 ? null : decodeURIComponent(path.split('/')[at])
  const filled = fill(reply.schema, OF_THIS_MACHINE.test(path) ? undefined : real, '', { mode, now, limit, param, call: path, list: '', parent: '', i: 0, depth: 0, path: '' })
  // A reply about one website names the website it was asked about.
  if (typeof filled?.domain === 'string') filled.domain = asked.get('domain') ?? filled.domain
  const known = records('GET', path, filled, { mode, now })
  // The fixture's own folder is not one an administrator knows.
  return JSON.parse(JSON.stringify(known ? { ...filled, ...known } : filled).replace(/\/tmp\/xp-pw-\w+/g, '/var/lib/xpanel'))
}
