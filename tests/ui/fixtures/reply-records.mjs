// The parts of a reply that reply_bodies.json cannot describe: a field it leaves open, and the server of the pictures,
// which is never the machine under the fixture. Each value has the shape the server sends (rust/crates/xpanel-api, xpanel-agent).
const HOUR = 3600_000
const time = (now, hours) => new Date(now - hours * HOUR).toISOString()
const amount = { long: 40, short: 2, empty: 0 }
const some = (mode, make) => Array.from({ length: amount[mode] }, (_, i) => make(i))
const pick = (list, i) => list[i % list.length]

const service = (id, label, unit, state = 'active') => ({ id, label, unit, state })
// One service has failed and one is not installed; the health report below says the same.
const SERVICES = [
  service('nginx', 'nginx', 'nginx.service'), service('apache', 'Apache', 'apache2.service'), service('php-fpm', 'PHP-FPM', 'php8.4-fpm.service'),
  service('mariadb', 'MariaDB', 'mariadb.service'), service('postgresql', 'PostgreSQL', null, 'not-installed'), service('redis', 'Redis', 'redis-server.service'),
  service('postfix', 'Postfix', 'postfix.service'), service('dovecot', 'Dovecot', 'dovecot.service'), service('ftp', 'pure-ftpd', 'pure-ftpd.service', 'failed'),
  service('pdns', 'PowerDNS', 'pdns.service'), service('opendkim', 'OpenDKIM', 'opendkim.service'), service('xpanel-api', 'xpanel-api', 'xpanel-api.service'),
  service('xpanel-agent', 'xpanel-agent', 'xpanel-agent.service'), service('cron', 'cron', 'cron.service'), service('ssh', 'ssh', 'ssh.service'),
]
const GIB = 2 ** 30
const LOAD = { load1: 2.41, load5: 2.18, load15: 1.96 }
const HOST = { hostname: 'server1.example.com', panelDomain: 'server1.example.com', system: 'Ubuntu 26.04 LTS', kernel: '7.0.0-31-generic', cores: 8, uptimeSeconds: 1_468_000 }
const PROCESSOR = 'AMD EPYC 4344P 8-Core Processor'
const MEMORY = { totalBytes: 32 * GIB, availableBytes: 18.6 * GIB }
const disk = (filesystem, mount, total, used) => ({
  filesystem, mount, type: 'ext4', totalBytes: total * GIB, usedBytes: used * GIB, availableBytes: (total - used) * 0.95 * GIB,
  inodes: { total: total * 65_536, used: used * 11_000, free: total * 65_536 - used * 11_000 },
})
const DISKS = [disk('/dev/md2', '/', 440, 196), disk('/dev/md3', '/backup', 880, 512), disk('/dev/md1', '/boot', 1, 0.3)]
const [ROOT] = DISKS
const INODES = { filesystem: ROOT.filesystem, mount: '/', total: ROOT.inodes.total, used: ROOT.inodes.used }
// A day of processor and memory use, one value an hour.
const USE = Array.from({ length: 24 }, (_, i) => (i * 7) % 24)
const share = (used, total) => Math.round(used / total * 1000) / 10
const HEALTH = {
  memory: { state: 'ok', reason: 'memory_ok', facts: { availableBytes: MEMORY.availableBytes, totalBytes: MEMORY.totalBytes, availablePercent: share(MEMORY.availableBytes, MEMORY.totalBytes) } },
  'disk-space': {
    state: 'ok', reason: 'filesystems_ok', facts: { graded: DISKS.length, skipped: 4 },
    items: DISKS.map(item => ({ name: item.mount, state: 'ok', reason: 'space_ok', facts: { device: item.filesystem, type: item.type, usedBytes: item.usedBytes, availableBytes: item.availableBytes, usedPercent: share(item.usedBytes, item.usedBytes + item.availableBytes) } })),
  },
  'disk-inodes': {
    state: 'ok', reason: 'filesystems_ok', facts: { graded: DISKS.length, dynamic: 0 },
    items: DISKS.map(item => ({ name: item.mount, state: 'ok', reason: 'inodes_ok', facts: { device: item.filesystem, used: item.inodes.used, total: item.inodes.total, usedPercent: share(item.inodes.used, item.inodes.total) } })),
  },
  load: { state: 'ok', reason: 'load_ok', facts: { ...LOAD, processors: 8, perProcessor: 0.27 } },
  swap: { state: 'ok', reason: 'swap_ok', facts: { usedBytes: GIB / 4, totalBytes: 4 * GIB, usedPercent: 6.3 } },
  services: {
    state: 'problem', reason: 'services_failed', facts: { total: 15, active: 13, failed: 1, inactive: 0, unused: 0, notInstalled: 1, unchecked: 0 },
    items: [{ name: 'pure-ftpd', state: 'problem', reason: 'service_failed', facts: { unit: 'pure-ftpd.service' } }],
  },
  reboot: { state: 'warning', reason: 'reboot_required', facts: {} },
}
function serverHealth(reply) {
  const checks = reply.checks.map(({ items, ...check }) => ({ ...check, ...(HEALTH[check.id] ?? { items }) }))
  const counts = Object.fromEntries(['ok', 'warning', 'problem', 'unavailable'].map(state => [state, checks.filter(check => check.state === state).length]))
  return { checks, counts, host: 'read' }
}

const NOTICES = [
  ['warning', 'Scheduled maintenance on Friday night', 'The server restarts on Friday at 02:00 UTC. Sites and mail are away for about ten minutes.',
    'صيانة مجدولة ليلة الجمعة', 'يُعاد تشغيل الخادم يوم الجمعة الساعة 02:00 بتوقيت UTC، وتتوقف المواقع والبريد نحو عشر دقائق.'],
  ['info', 'PHP 8.5 is available', 'Choose it per domain under Software, PHP.', 'أصبح PHP 8.5 متاحًا', 'اختره لكل نطاق من البرمجيات ثم PHP.'],
]
// Each plugin brings an icon of its own: its id, name, colour and drawing.
const PLUGINS = [
  ['builder', 'Site builder', '#6d28d9', '<rect width="18" height="7" x="3" y="3" rx="1"/><rect width="9" height="7" x="3" y="14" rx="1"/><rect width="5" height="7" x="16" y="14" rx="1"/>'],
  ['images', 'Image optimizer', '#047857', '<rect width="18" height="18" x="3" y="3" rx="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3-3a2 2 0 0 0-3 0l-9 9"/>'],
  ['cookies', 'Cookie banner', '#b45309', '<path d="M12 2a10 10 0 1 0 10 10 4 4 0 0 1-5-5 4 4 0 0 1-5-5"/><path d="M8.5 8.5v.01M16 15.5v.01M12 12v.01M11 17v.01M7 14v.01"/>'],
  ['uptime', 'Uptime monitor', '#b91c1c', '<path d="M22 12h-4l-3 9L9 3l-3 9H2"/>'],
  ['seo', 'SEO checker', '#1d4ed8', '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>'],
]
/** The icon a plugin link asks for, or null for any other picture. */
export function pluginIcon(path) {
  const plugin = PLUGINS.find(([id]) => path.endsWith(`/${id}/icon`))
  return plugin && `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="${plugin[2]}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${plugin[3]}</svg>`
}

// A plan has room for what its account holds; one meter is close to its limit.
function accountHome(reply, { mode }) {
  const room = name => Math.max(Number(reply.plan.caps[name]) || 0, 2 * amount[mode])
  return {
    announcements: NOTICES.slice(0, { long: 2, short: 1, empty: 0 }[mode]).map(([severity, title, body, titleAr, bodyAr], i) => ({
      ...reply.announcements[i], severity, title: { en: title, ar: titleAr }, body: { en: body, ar: bodyAr },
    })),
    plan: { ...reply.plan, name: 'Business 10 GB', caps: { ...reply.plan.caps, mailboxes: room('mailboxes'), ftpAccounts: room('ftpAccounts'), databases: room('databases') } },
    usage: reply.usage && { ...reply.usage, diskBytes: 4.3 * GIB, processCount: 14, bandwidthMonth: { ...reply.usage.bandwidthMonth, totalBytes: 131 * GIB, limitBytes: 480 * GIB, limited: false, usedPercent: 27.3 } },
  }
}

// Most sites run PHP; one answers with a redirect and one is suspended.
const siteDomains = reply => ({
  domains: reply.domains.map((item, i) => ({
    ...item, siteType: pick(['php', 'php', 'static', 'php', 'node'], i), suspended: i === 7,
    ...(item.redirect === undefined ? {} : { redirect: i === 5 ? item.redirect : null, upstream: null }),
  })),
})

const DIRECTIVES = {
  'indexes': () => ({ listing: 'disabled' }),
  'error-pages': () => ({ entries: [{ code: 404, path: '/errors/not-found.html' }, { code: 500, path: '/errors/server.html' }] }),
  'handlers': () => ({ entries: [{ handler: 'cgi-script', extensions: ['.cgi', '.pl'] }, { handler: 'server-parsed', extensions: ['.shtml'] }] }),
  'mime-types': () => ({ entries: [{ type: 'image/avif', extensions: ['.avif'] }, { type: 'application/wasm', extensions: ['.wasm'] }, { type: 'font/woff2', extensions: ['.woff2'] }] }),
}
const PATHS = ['/', '/shop/', '/shop/cart', '/blog/how-we-roast-our-coffee', '/contact', '/wp-login.php', '/assets/app.css', '/images/products/colombia-250g.webp']
const AGENTS = ['Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36', 'Mozilla/5.0 (iPhone; CPU iPhone OS 19_2 like Mac OS X) AppleWebKit/605.1.15', 'curl/8.17.0']
const access = (now, host) => i => ({
  time: time(now, i / 6), host, ip: `203.0.113.${i % 250 + 1}`, method: i % 9 === 4 ? 'POST' : 'GET', uri: pick(PATHS, i), status: i % 11 === 6 ? 404 : 200,
  bytes: 1800 + (i * 7919) % 90_000, referer: i % 3 ? '-' : 'https://www.example.org/', agent: pick(AGENTS, i),
})
const FAULTS = [['error', 'PHP Warning: Undefined array key "size" in /home/browserowner/public_html/shop/cart.php on line 88'], ['notice', 'client denied by server configuration: /home/browserowner/public_html/.env'], ['error', 'File does not exist: /home/browserowner/public_html/favicon.ico']]
function siteLog(reply, { mode, now, path }) {
  const line = path.endsWith('/error') ? i => ({ time: time(now, i), level: pick(FAULTS, i)[0], message: pick(FAULTS, i)[1] }) : access(now, reply.context.domainName)
  return { entries: some(mode, line), file: { ...reply.file, exists: true, truncated: false }, unparsedLines: 0 }
}
function webStats(reply, { mode }) {
  if (!reply.report) return {}
  return {
    report: {
      ...reply.report,
      days: some(mode, i => [`2026-12-${String(i % 22 + 1).padStart(2, '0')}`, 90 + i, 210 + i * 3, 640 + i * 5, 5_400_000 + i * 9000]).slice(0, 22),
      urls: some(mode, i => [i < PATHS.length ? PATHS[i] : `/blog/article-${i}`, 4100 - i * 90, 62_000_000 - i * 900_000, 900 - i * 20, 400 - i * 9]),
      status: [['200', 18_240, 1_900_000_000], ['304', 5210, 1_200_000], ['404', 312, 940_000]].slice(0, amount[mode]),
      countries: [['de', 5200, 9400, 700_000_000], ['ps', 3100, 5200, 410_000_000], ['jo', 1200, 2100, 160_000_000]].slice(0, amount[mode]),
      browsers: [['Chrome', 12_400], ['Safari', 6300], ['Firefox', 2100]].slice(0, amount[mode]),
    },
  }
}

const SUBJECTS = ['Your parcel is waiting', 'Invoice overdue: act now', 'You have won a voucher', 'Reset your password today']
const quarantine = (reply, { mode, now }) => ({
  quarantine: {
    state: 'available', revision: 'b2c4', totalMessages: amount[mode], nextBeforeUid: null, policy: { retentionDays: 30 },
    source: { kind: 'dovecot', folder: 'Junk', observedAt: time(now, 0) },
    messages: some(mode, i => ({
      locator: { mailboxGuid: 'a1', uidValidity: 1, uid: 400 - i, messageGuid: `m${i}` }, revision: `r${i}`, from: `offers${i}@deals.example`,
      to: reply.context.mailboxes[0] ?? 'lina.haddad@northwind.example', subject: pick(SUBJECTS, i), receivedAt: time(now, i * 3), heldAt: time(now, i * 3),
      sizeBytes: 4200 + i * 310, score: 8.4 + (i % 7), reason: 'Spam score', headers: 'X-Spam-Status: Yes', releaseEligible: true,
    })),
  },
})

const TEMPLATES = Object.fromEntries(['verify', 'released', 'failed', 'deny'].map(name => [name, { subject: 'Please confirm your message', body: 'Reply to this message once and it is delivered.' }]))
const senderVerification = (_, { path, mode }) => ({
  context: { mailbox: path.startsWith('/api/mail/') ? decodeURIComponent(path.split('/').at(-1)) : 'lina.haddad@northwind.example' }, revision: 'c3d5',
  config: {
    enabled: true, extraAddresses: [], displayName: 'Lina Haddad', retentionDays: 15, spamBypass: -2.5, autoAllowSent: true, allowByAssociation: true, forward: [],
    templates: { verify: null, released: null, failed: null, deny: null },
  },
  defaults: TEMPLATES, host: { state: 'connected', ready: true, active: true }, listsRevision: 'd4e6',
  lists: { allow: some(mode, i => `partner${i}@example.org`), ignore: some(mode, i => `news${i}@example.net`), deny: some(mode, i => `offers${i}@deals.example`) },
})
const heldQueue = (_, { mode, now }) => ({
  days: some(mode, i => ({ day: time(now, i * 24).slice(0, 10), count: 3 + i % 4 })).slice(0, 7), day: mode === 'empty' ? null : time(now, 0).slice(0, 10),
  rows: some(mode, i => ({ id: `h${i}`, at: time(now, i / 2), from: `sender${i}@example.org`, subject: pick(SUBJECTS, i), size: 5100 + i * 90 })),
})

const channel = (i, name, type, settings, secret) => ({
  id: `channel-${i}`, name, type, settings, enabled: true, minSeverity: i ? 'critical' : 'warning', categories: ['security', 'monitoring'], escalation: i === 1,
  accounts: false, updatedBy: 'root', configured: true, secret: secret && { field: secret, set: true, fingerprint: '9f31', updatedAt: null },
})
const channels = (_, { mode, now }) => ({
  channels: [
    channel(0, 'Operations mail', 'email', { addresses: ['ops@example.com', 'lina.haddad@northwind.example'] }, null),
    channel(1, 'On-call Telegram', 'telegram', { chatId: '-1002003004005' }, 'botToken'),
    channel(2, 'Incident webhook', 'webhook', { url: 'https://hooks.example.com/xpanel' }, 'signingKey'),
  ].slice(0, { long: 3, short: 1, empty: 0 }[mode]).map(item => ({ ...item, updatedAt: time(now, 30) })),
})

const FOLDERS = ['public_html', 'mail', 'logs', 'ssl', 'tmp', 'backups', 'northwind.example', 'staging.northwind.example']
const FILES = ['index.php', '.htaccess', 'wp-config.php', 'robots.txt', 'favicon.ico', 'composer.json', 'style.css', 'app.js', 'catalogue-2026.pdf', 'logo.svg', 'staging.northwind.example-backup-2026-12-20.tar.gz']
/** The two readings of the account's files, which the pages ask for with a POST. */
function accountFiles(body, { mode, now }) {
  if (body.op === 'list-trash') {
    return { items: some(mode, i => ({ id: `trash-${i}`, name: pick(FILES, i), originalPath: `/public_html/old/${i}/${pick(FILES, i)}`, sizeBytes: 900 + i * 4211, deletedAt: time(now, i * 5) })) }
  }
  if (body.op !== 'list' && body.op !== 'browse') return undefined
  const base = body.path === '/' || !body.path ? '' : body.path
  const top = base === ''
  const entries = some(mode, i => {
    const directory = top ? i < FOLDERS.length : i < 3
    const n = top ? i - FOLDERS.length : i
    const name = directory ? (top ? FOLDERS[i] : ['assets', 'images', 'uploads'][i]) : n < FILES.length ? pick(FILES, n) : `photo-${n}.webp`
    return { name, path: `${base}/${name}`, kind: directory ? 'directory' : 'file', sizeBytes: directory ? 4096 : 700 + i * 5381, mode: directory ? 493 : 420, mtime: time(now, i * 7) }
  })
  return body.op === 'list' ? { entries } : { entries, total: entries.length, paged: false, unlisted: 0 }
}

const AUDIENCES = [{ kind: 'all' }, { kind: 'accounts', usernames: ['northwind', 'olivepress'] }]
const announcements = reply => ({ announcements: reply.announcements.map((item, i) => ({ ...item, audience: pick(AUDIENCES, i) })) })
const ENHANCEMENTS = [['priority-support', 'Priority support', 'flag'], ['staging-sites', 'Staging sites', 'limit'], ['image-optimizer', 'Image optimizer', 'flag'], ['extra-snapshots', 'Extra snapshots', 'limit']]
function enhancements(reply) {
  // An id is a short name (is_id in account_enhancements.rs); a flag has no range.
  const definitions = reply.document.definitions.map((item, i) => {
    const [id, label, kind] = pick(ENHANCEMENTS, i), round = i < ENHANCEMENTS.length ? '' : Math.floor(i / ENHANCEMENTS.length) + 1
    return { ...item, id: round ? `${id}-${round}` : id, label: `${label} ${round}`.trim(), kind, min: kind === 'limit' ? 1 : null, max: kind === 'limit' ? 50 : null }
  })
  const values = i => Object.fromEntries(definitions.slice(0, 2).map(item => [item.id, item.kind === 'flag' ? true : 5 + i]))
  const by = (list, value) => Object.fromEntries(list.slice(0, 3).map((item, i) => [item.id, value(i)]))
  const { plans, accounts, resellers } = reply.directory
  return { document: { ...reply.document, definitions, planAssignments: by(plans, values), accountAssignments: by(accounts, values), resellerLimits: by(resellers, i => ({ [definitions[1]?.id ?? 'staging-sites']: 10 + i })) } }
}
// The five categories of log_cleanup.rs: always all of them, and the journal without a count of files.
const LOG_CATEGORIES = [['web', '/var/log/nginx/access.log.2.gz', 41, 612], ['mail', '/var/log/mail.log.1', 12, 88], ['system', '/var/log/syslog.2.gz', 27, 240], ['site', '/var/log/xpanel/accounts/northwind/nginx/northwind.example.error.log', 64, 1490]]
const logCleanup = (_, { mode }) => {
  const share = { long: 1, short: 0.1, empty: 0 }[mode]
  return {
    categories: [
      ...LOG_CATEGORIES.map(([id, path, files, mib]) => {
        const bytes = Math.round(mib * share) * 2 ** 20
        return { id, files: Math.round(files * share), bytes, largest: bytes ? [{ path, bytes: bytes / 4 }] : [] }
      }),
      { id: 'journal', files: null, bytes: 512 * 2 ** 20, largest: [] },
    ],
  }
}
// Who runs a process, and what classify_protection in host_monitoring.rs says about it.
const PROCESSES = [
  { comm: 'php-fpm8.4', stat: 'S', protection: null }, { comm: 'nginx', stat: 'S', user: 'www-data', uid: 33, account: null, protection: 'panel' },
  { comm: 'mariadbd', stat: 'Ssl', user: 'mysql', uid: 112, account: null, protection: null }, { comm: 'node', stat: 'Rl', protection: null },
  { comm: 'sshd', stat: 'Ss', user: 'root', uid: 0, account: null, protection: 'root' },
]
const processes = reply => ({ items: reply.items.map((item, i) => ({ ...item, ppid: 1, ...pick(PROCESSES, i) })) })
// The times of the assistant are seconds, and its actions are those of ops_assistant/native.rs.
const RUNS = [['mail-check', 'completed'], ['tls-check', 'completed'], ['backup-check', 'unavailable'], ['cache-purge', 'completed'], ['log-rotation-check', 'completed']]
// The fixture never has a confirmed backup run, so this is what the report says next once disk and memory have room.
const NO_BACKUP = {
  en: 'There is no recent confirmed backup run. Check the schedule and last run before starting another.',
  ar: 'لا يوجد تشغيل ناجح مؤكّد للنسخ الاحتياطي خلال آخر 24 ساعة. راجع الجدول وآخر تشغيل قبل بدء نسخة جديدة.',
}
const assistantReport = (reply, { now }) => ({
  summary: reply.summary && { ...reply.summary, diskPercent: Math.round(share(ROOT.usedBytes, ROOT.totalBytes)), memoryPercent: Math.round(100 - share(MEMORY.availableBytes, MEMORY.totalBytes)) },
  checks: { ...reply.checks, disk: 'ok', memory: 'ok' },
  ...([reply.checks?.disk, reply.checks?.memory].includes('high') && { overall: 'incomplete', explanation: NO_BACKUP[/[\u0600-\u06ff]/.test(reply.explanation) ? 'ar' : 'en'] }),
  history: reply.history.map((item, i) => {
    const [action, status] = pick(RUNS, i)
    return { ...item, action, status, at: Math.floor((now - i * 5 * HOUR) / 1000), previousMode: null, rollback: null, advice: null }
  }),
})
// The variables and counters of rust/crates/xpanel-agent/src/db_tuning.rs, and the Postfix parameters of mail_server.rs.
const VARIABLES = {
  innodb_buffer_pool_size: 4 * GIB, max_connections: 300, tmp_table_size: 2 ** 26, max_heap_table_size: 2 ** 26, table_open_cache: 4000,
  thread_cache_size: 64, slow_query_log: 'ON', long_query_time: 2,
}
const COUNTERS = {
  Uptime: 1_468_000, Uptime_since_flush_status: 1_468_000, Threads_connected: 18, Threads_running: 2, Max_used_connections: 74, Connections: 981_204,
  Aborted_connects: 12, Connection_errors_max_connections: 0, Slow_queries: 41, Questions: 38_204_118, Innodb_buffer_pool_reads: 90_412,
  Innodb_buffer_pool_read_requests: 812_004_331, Created_tmp_disk_tables: 1204, Created_tmp_tables: 88_120, Open_tables: 2210, Opened_tables: 2904, Threads_created: 81,
}
const databaseTuning = reply => ({
  variables: VARIABLES, status: COUNTERS,
  plan: { ...reply.plan, checks: reply.plan.checks.slice(0, 6).map((check, i) => ({ ...check, evidence: Object.entries({ ...VARIABLES, ...COUNTERS }).slice(i * 3, i * 3 + 2 + i % 3).map(([name, value]) => ({ name, value })) })) },
})
const OUTBOUND = {
  message_size_limit: '52428800', smtpd_recipient_limit: '500', smtpd_client_message_rate_limit: '200', smtpd_client_recipient_rate_limit: '400',
  smtpd_client_connection_rate_limit: '60', smtpd_client_connection_count_limit: '30', smtpd_client_event_limit_exceptions: '$mynetworks', anvil_rate_time_unit: '60s',
  default_destination_concurrency_limit: '20', default_destination_recipient_limit: '50', default_destination_rate_delay: '0s', smtp_destination_concurrency_limit: '20',
  default_process_limit: '100',
}
const outbound = () => ({ settings: Object.entries(OUTBOUND).map(([key, value], i) => ({ key, desired: i < 6 ? value : null, observed: value, state: i < 6 ? 'match' : 'not-managed' })) })

const network = (_, { now }) => ({
  observedAt: time(now, 0), hostname: { state: 'read', value: HOST.hostname }, hostnameComparison: 'match', resolvers: { state: 'read', value: ['192.0.2.53', '2001:db8::53'] },
  interfaces: {
    state: 'read',
    items: [
      { name: 'lo', operstate: 'UP', mtu: 65_536, loopback: true, addresses: [{ family: 4, address: '127.0.0.1', prefixLength: 8, scope: 'host' }, { family: 6, address: '::1', prefixLength: 128, scope: 'host' }] },
      { name: 'eth0', operstate: 'UP', mtu: 1500, loopback: false, addresses: [{ family: 4, address: '203.0.113.10', prefixLength: 24, scope: 'global' }, { family: 6, address: '2001:db8::10', prefixLength: 64, scope: 'global' }] },
      { name: 'eth1', operstate: 'UP', mtu: 1500, loopback: false, addresses: [{ family: 4, address: '10.0.0.4', prefixLength: 24, scope: 'global' }] },
    ],
  },
  routes4: { items: [{ destination: 'default', gateway: '203.0.113.1', device: 'eth0', metric: null }, { destination: '203.0.113.0/24', gateway: null, device: 'eth0', metric: 100 }, { destination: '10.0.0.0/24', gateway: null, device: 'eth1', metric: 100 }] },
  routes6: { items: [{ destination: 'default', gateway: 'fe80::1', device: 'eth0', metric: 1024 }, { destination: '2001:db8::/64', gateway: null, device: 'eth0', metric: 256 }] },
  pool: [{ address: '203.0.113.10', interfaceName: 'eth0', status: 'assigned' }],
})
const TIMERS = ['apt-daily', 'certbot', 'fstrim', 'logrotate', 'man-db', 'systemd-tmpfiles-clean', 'xpanel-autossl', 'xpanel-backup']
const timers = (_, { now }) => ({
  observedAt: time(now, 0), cronDirectory: { state: 'read', items: ['e2scrub_all', 'php', 'sysstat'].map(name => ({ name, kind: 'file' })) },
  timers: { state: 'read', items: TIMERS.map((name, i) => ({ unit: `${name}.timer`, activates: `${name}.service`, next: time(now, -(i + 1) * 3), last: time(now, 21 - i * 2) })) },
})
// The six services rust/crates/xpanel-agent/src/host_watch.rs knows.
const WATCHED = [['nginx', 80], ['postfix', 25], ['dovecot', 143], ['mariadb', 3306], ['pdns', 53], ['pure-ftpd', 21]]
const watchdog = () => ({ services: WATCHED.map(([id, port]) => ({ id, port, enabled: id !== 'pdns', autoRestart: true, intervalSec: 60, installed: true, failing: id === 'pure-ftpd', restartsLastHour: id === 'pure-ftpd' ? 2 : 0 })) })
const daemons = (_, { mode, now }) => ({
  revision: 'e5f7', users: ['www-data', 'northwind', 'olivepress'],
  rows: [['queue-worker', 'northwind', 'artisan queue:work', 'active'], ['chat-server', 'olivepress', 'server.js', 'active'], ['report-builder', 'northwind', 'build.py', 'inactive']].slice(0, { long: 3, short: 1, empty: 0 }[mode])
    .map(([name, user, command, activeState]) => ({
      id: name, name, user, command: `/home/${user}/bin/${command}`, directory: `/home/${user}`, restart: 'on-failure', enabled: activeState === 'active', remark: '',
      observed: { unit: `xpanel-daemon-${name}.service`, loadState: 'loaded', activeState, restarts: 0, startedAt: activeState === 'active' ? time(now, 80) : null },
    })),
})
// The file of rust/crates/xpanel-agent/src/support_summary.rs, and the kinds of jobs that can fail.
const parts = rows => rows.map(([id, text]) => ({ id, text }))
const SUPPORT_FILE = {
  id: '7d1f0c5a9b3e2468',
  sections: parts([
    ['release', 'Installed panel release, operating system and uptime'], ['services', 'System services and their state'], ['resources', 'Load, memory and disk use'],
    ['generation', 'Active configuration generation'], ['drift', 'Number of managed files that differ from it, by reason'], ['failedJobs', 'Last failed jobs with their redacted error'],
  ]),
  excluded: parts([
    ['secrets', 'Tokens, private keys, password hashes'], ['accounts', 'Account, domain, mailbox and database records'], ['configuration', 'Configuration files and their paths'],
  ]),
}
const FAILED_JOBS = [
  ['backup.account', 'The destination refused the connection'], ['ssl.issue', 'The domain does not point to this server'], ['restore.cpanel-import', 'The archive ends early'],
  ['system.updates.apply', 'Another package manager is running'], ['web_stack.apply', 'The new configuration did not pass its test'], ['ssl.autossl.run', 'The certificate authority did not answer in time'],
  ['packages.install', 'The package is not in any enabled source'], ['mail.maintenance.resync', 'The mailbox is locked by another task'], ['php.pear', 'The extension needs a compiler'], ['server.swap', 'The disk has too little room'],
]

const RULES = [
  { kind: 'port', protocol: 'tcp', port: '22', source: '203.0.113.0/24', action: 'allow', comment: 'SSH from the office' }, { kind: 'port', protocol: 'tcp', port: '80,443', source: null, action: 'allow', comment: 'Web' },
  { kind: 'port', protocol: 'tcp', port: '25,465,587', source: null, action: 'allow', comment: 'Mail' }, { kind: 'ip', protocol: null, port: null, source: '198.51.100.24', action: 'deny', comment: 'Repeated scans' },
  { kind: 'port', protocol: 'udp', port: '53', source: null, action: 'allow', comment: 'DNS' }, { kind: 'port', protocol: 'tcp', port: '3306', source: '10.0.0.0/24', action: 'reject', comment: 'Database only from the inner network' },
]
// A change waits for its confirmation: the staged list names one of its own rules as changed and one as added.
function firewall(reply) {
  const rules = reply.staged?.rules.map((rule, i) => ({ ...rule, ...pick(RULES, i), list: null })) ?? []
  return { pending: reply.pending && { ...reply.pending, canConfirm: true, kind: 'rules' }, rules: reply.rules.map((rule, i) => ({ ...rule, ...pick(RULES, i), list: null, forwardTo: null })), staged: reply.staged && { ...reply.staged, rules, stale: false, diff: { added: rules.slice(0, 1).map(rule => rule.id), changed: rules.slice(1, 2).map(rule => rule.id), removed: reply.rules.slice(-1).map(rule => rule.id) } } }
}
const certificateWarnings = reply => ({ endpoints: reply.endpoints.map((item, i) => ({ ...item, warnings: [[], ['expiring'], ['self-signed', 'hostname-not-covered'], []][i % 4] })) })
const THEMES = [['tools-grid', true], ['standard', true], ['harbour-blue', false], ['clinic-green', false], ['night-shift', false]]
const themes = (reply, { now, mode }) => ({
  themes: THEMES.slice(0, { long: 5, short: 3, empty: 2 }[mode]).map(([id, builtIn], i) => (builtIn
    ? { id, builtIn, base: null, name: null, version: null, sha256: null, state: 'installed', installedAt: null, installedBy: null }
    : { id, builtIn, base: 'standard', name: id.split('-').map(word => word[0].toUpperCase() + word.slice(1)).join(' '), version: `1.${i}.0`, sha256: 'c4'.repeat(32), state: 'installed', installedAt: time(now, i * 40), installedBy: 'root' })),
})

const MAILBOX = 'lina.haddad@northwind.example'
const MAIL_FOLDERS = [['INBOX', 1284, 37], ['Drafts', 3, 0], ['Sent', 912, 0], ['Junk', 46, 12], ['Trash', 88, 0], ['Archive', 5210, 0], ['Clients', 210, 4], ['Clients/Olive Press', 64, 0], ['Invoices 2026', 148, 1]]
const mailFolders = mode => MAIL_FOLDERS.slice(0, { long: 9, short: 6, empty: 1 }[mode])
const SYSTEM_FOLDERS = 6
const folderList = (_, { mode, now }) => ({
  mailbox: MAILBOX, observedAt: time(now, 0), subscriptionsObserved: true, statusComplete: true,
  folders: mailFolders(mode).map(([folder, messages, unseen], i) => ({
    folder, name: folder, nameDecoded: true, leaf: folder.split('/').at(-1), parent: folder.includes('/') ? folder.split('/')[0] : null, depth: folder.split('/').length - 1, delimiter: '/', specialUse: null,
    system: i < SYSTEM_FOLDERS, selectable: true, subscribed: i !== 8, children: folder === 'Clients' ? 1 : 0, messages, unseen,
  })),
})
const mailUsage = (_, { mode, now }) => ({
  mailbox: MAILBOX, observedAt: time(now, 0), omittedFolders: 0, trash: 'Trash', capabilities: { move: true, quota: true, statusSize: true, uidPlus: true },
  quota: { state: 'read', root: 'User quota', usedBytes: 1.26 * GIB, limitBytes: 2 * GIB, messages: null },
  folders: mailFolders(mode).map(([folder, messages, unseen]) => ({
    folder, name: folder, specialUse: ['Drafts', 'Sent', 'Junk', 'Trash', 'Archive'].includes(folder) ? `\\${folder}` : null, messages, unseen, size: { state: 'measured', bytes: messages * 62_000, method: 'status-size' },
  })),
})
const mailServers = () => ({
  incoming: [{ protocol: 'IMAP', port: 993, security: 'implicit-tls' }, { protocol: 'IMAP', port: 143, security: 'starttls' }],
  outgoing: [{ protocol: 'SMTP', port: 465, security: 'implicit-tls' }, { protocol: 'SMTP', port: 587, security: 'starttls' }],
})

const CONTACTS = [
  ['Procurement lead', '+1 202 555 0142', 'Northwind Trading', ['Clients']], ['Owner', '+44 7700 900188', 'Olive Press', ['Clients', 'Suppliers']], ['', '', 'Blue Harbor Hotel', []],
  ['Office manager', '+44 20 7946 0017', 'Cedar Clinic', ['Clients']], ['', '+1 202 555 0133', '', ['Family']], ['Lead designer', '+49 30 23125 014', 'Lumen Studio', ['Suppliers']],
]
const contacts = reply => ({ contacts: reply.contacts.map((item, i) => { const [title, phone, organization, groups] = pick(CONTACTS, i); return { ...item, title, phone, organization, groups, owner: i % 5 === 2 ? item.owner : reply.context.mailbox } }) })

const RECORDS = [
  ['GET', /^\/api\/webmail\/contacts$/, contacts],
  ['GET', /^\/api\/webmail\/folders$/, folderList],
  ['GET', /^\/api\/webmail\/disk-usage$/, mailUsage],
  ['GET', /^\/api\/webmail\/connect-devices$/, mailServers],
  ['GET', /^\/api\/server\/server-observation\/network$/, network],
  ['GET', /^\/api\/server\/server-observation\/timers$/, timers],
  ['GET', /^\/api\/server\/host-tools\/watchdog$/, watchdog],
  ['GET', /^\/api\/server\/host-tools\/swap$/, reply => ({ ...reply, areas: [{ path: '/var/swapfile', managed: true, usedMb: 256, sizeMb: 2048 }, { path: '/dev/sda2', managed: false, usedMb: 0, sizeMb: 2048 }] })],
  ['GET', /^\/api\/server\/host-tools\/daemons$/, daemons],
  ['GET', /^\/api\/server\/services\/certificates$/, certificateWarnings],
  ['GET', /^\/api\/server\/themes$/, themes],
  ['GET', /^\/api\/firewall$/, firewall],
  ['GET', /^\/api\/security\/ssh$/, reply => ({
    ssh: reply.ssh && { ...reply.ssh, failedLogins: { ...reply.ssh.failedLogins, items: reply.ssh.failedLogins.items.map((item, i) => ({ ...item, address: `198.51.100.${i % 250 + 1}`, username: pick(['root', 'admin', 'test', 'oracle'], i), method: 'password' })) } },
  })],
  ['GET', /^\/api\/transfers\/cpanel-imports\/inbox$/, reply => ({ files: reply.files.map((file, i) => ({ ...file, modifiedAt: 1_766_300_000 - i * 86_400 })) })],
  ['GET', /^\/api\/server\/web-stack$/, reply => ({ current: reply.current && { ...reply.current, profileId: reply.profiles[0]?.id ?? 'apache-itk-fpm' } })],
  ['GET', /^\/api\/server\/tuning$/, reply => ({ plan: { ...reply.plan, items: reply.plan.items.map((item, i) => ({ ...item, current: 128 * (i % 4 + 1), recommended: 192 * (i % 4 + 1), unit: 'MiB' })) } })],
  ['GET', /^\/api\/server\/announcements$/, announcements],
  ['GET', /^\/api\/server\/account-enhancements$/, enhancements],
  ['GET', /^\/api\/server\/host-tools\/log-cleanup$/, logCleanup],
  ['GET', /^\/api\/server\/monitoring\/processes$/, processes],
  ['GET', /^\/api\/server\/ops-assistant$/, assistantReport],
  ['GET', /^\/api\/server\/databases\/tuning$/, databaseTuning],
  ['GET', /^\/api\/server\/mail-server\/outbound$/, outbound],
  ['GET', /^\/api\/server\/info$/, reply => ({
    certificates: [], disk: ROOT, disks: DISKS, inodes: INODES, homeOnRoot: true, load: LOAD, memory: MEMORY,
    identity: { ...reply.identity, ...HOST, model: PROCESSOR, engine: 'nginx' },
  })],
  ['GET', /^\/api\/server\/support$/, (reply, { mode, now }) => ({
    contact: { state: 'configured', email: 'support@example.com', url: 'https://support.example.com' }, manifest: SUPPORT_FILE,
    summary: {
      ...reply.summary, release: '0.10.0', drift: { state: 'read', count: mode === 'empty' ? 0 : 2 }, generation: { state: 'read', id: 41, activatedAt: time(now, 30) },
      failedJobs: { state: 'read', items: FAILED_JOBS.slice(0, { long: 10, short: 2, empty: 0 }[mode]).map(([kind, error], i) => ({ id: `job-${i}`, kind, error, failedAt: time(now, 5 + i * 19), referenceCode: `XP-${4120 + i}` })) },
      os: { family: 'debian', id: 'ubuntu', prettyName: HOST.system, versionId: '26.04' }, uptimeSeconds: HOST.uptimeSeconds,
      services: { state: 'read', items: SERVICES },
    },
  })],
  ['GET', /^\/api\/server\/services$/, () => ({ services: SERVICES })],
  ['GET', /^\/api\/account\/server-information$/, reply => ({ hostname: HOST.hostname, os: { ...reply.os, kernel: HOST.kernel } })],
  ['GET', /^\/api\/server\/monitoring\/traffic$/, reply => ({
    interfaces: { ...reply.interfaces, skipped: 1, items: ['eth0', 'eth1', 'wg0'].map((name, i) => ({ name, state: 'read', receivedBps: 6_400_000 / 8 ** i, sentBps: 2_900_000 / 8 ** i })) },
  })],
  ['GET', /^\/api\/server\/monitoring\/disk$/, reply => ({ filesystems: { ...reply.filesystems, items: DISKS } })],
  ['GET', /^\/api\/server\/overview$/, reply => ({
    hostname: HOST.hostname, panelHostname: HOST.panelDomain, services: SERVICES,
    hostSample: reply.hostSample && { ...reply.hostSample, ...LOAD, ...HOST, cpuModel: PROCESSOR, engine: 'nginx', disk: ROOT, inodes: { ...INODES, homeOnRoot: true }, memory: MEMORY },
    performanceHistory: reply.performanceHistory && { ...reply.performanceHistory, cpuPercent: USE.map(value => 20 + value), memoryMb: USE.map(value => 13_000 + 40 * value), samples: [] },
  })],
  ['GET', /^\/api\/server\/server-health$/, serverHealth],
  ['GET', /^\/api\/account\/home$/, accountHome],
  ['GET', /^\/api\/account\/plugins$/, reply => ({ items: reply.items.map((item, i) => ({ ...item, id: pick(PLUGINS, i)[0], name: pick(PLUGINS, i)[1] })) })],
  ['GET', /^\/api\/domains\/[^/]+\/web-directives\/(?:indexes|error-pages|handlers|mime-types)$/, (_, { path }) => ({ model: DIRECTIVES[path.split('/').at(-1)]() })],
  ['GET', /^\/api\/account\/logs\/[^/]+\/(?:access|error)$/, siteLog],
  ['GET', /^\/api\/account\/web-stats$/, webStats],
  ['GET', /^\/api\/mail\/quarantine$/, quarantine],
  ['GET', /^\/api\/account\/terminal$/, () => ({ execution: { state: 'available' }, shell: 'jailed', audit: 'enabled' })],
  ['GET', /^\/api\/server\/databases\/services\/(?:mysql|postgresql|redis|mongodb)$/, (reply, { path }) => ({ files: { ...reply.files, data: `/var/lib/${path.split('/').at(-1)}` } })],
  ['GET', /^\/api\/server\/panel\/whmcs$/, (reply, { mode }) => ({
    token: reply.token && { ...reply.token, hint: 'xpw_Qm7T…v2Kd' },
    settings: { ...reply.settings, whmcsUrl: 'https://billing.example.com', allowedAddresses: some(mode, i => `203.0.113.${i + 20}`).slice(0, 3) },
  })],
  ['GET', /^\/api\/server\/assistant$/, reply => ({
    history: reply.history.map((item, i) => ({ ...item, run: { ...item.run, status: pick(['done', 'failed', 'stopped'], i) } })),
  })],
  ['GET', /^\/api\/server\/host-tools\/hosts-file$/, (reply, { mode }) => ({
    ...reply, application: 'applied',
    rows: some(mode, i => ({ id: `host-${i}`, domain: `app-${i + 1}.example.com`, ip: `203.0.113.${i + 10}`, remark: i % 3 ? '' : 'Staging copy', enabled: i % 4 !== 3 })),
    other: ['127.0.0.1 localhost', `127.0.1.1 ${HOST.hostname} server1`, '::1 localhost ip6-localhost ip6-loopback'],
  })],
  ['GET', /^\/api\/server\/terminal$/, () => ({ execution: { state: 'available', idleTimeoutSeconds: 900, absoluteTimeoutSeconds: 28_800, maxInputBytes: 65_536 } })],
  ['GET', /^\/api\/(?:account\/)?alerting\/channels$/, channels],
  // Saved times are always valid; a generated "Start 1" would show an error no account has.
  ['GET', /^\/api\/(?:account\/)?alerting\/policy$/, reply => ({ ...reply, policy: { ...reply.policy, quiet: reply.policy.quiet && { ...reply.policy.quiet, start: '22:00', end: '07:00' } } })],
  ['GET', /^\/api\/(?:mail\/boxtrapper\/[^/]+|webmail\/boxtrapper)$/, senderVerification],
  ['POST', /^\/api\/(?:mail\/boxtrapper\/[^/]+|webmail\/boxtrapper)\/queue$/, heldQueue],
  ['GET', /^\/api\/domains$/, siteDomains],
  // The publisher always answers with these three (INDEXES in site_publisher.rs).
  ['GET', /^\/api\/domains\/[^/]+\/site-publisher$/, (_, { mode }) => ({
    files: ['index.html', 'index.htm', 'index.php'].map((name, i) => {
      const exists = i < { long: 2, short: 1, empty: 0 }[mode]
      return { name, exists, hash: exists ? String(i).repeat(64) : null, sizeBytes: exists ? 18_432 : 0 }
    }),
  })],
  ['POST', /^\/api\/accounts\/[^/]+\/files$/, accountFiles],
]

/** The reads that report the load, memory, disks and services of the machine. Every run answers them from here, so what
 * runs beside the audit never changes a page. */
export const HOST_READINGS = /^\/api\/server\/(?:server-health|overview|monitoring\/disk|ops-assistant)$/

/** What replaces the open parts of `reply` (the body sent, for a reading by POST); undefined for a call without records. */
export function records(method, path, reply, options) {
  const found = RECORDS.find(([verb, pattern]) => verb === method && pattern.test(path))
  return found?.[2](reply, { ...options, path })
}
