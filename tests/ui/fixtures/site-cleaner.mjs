// What the site cleaner answers: 44 websites, one of them with four findings of every way to clean and one of the administrator's own rules.
const DAY = 86_400_000
const now = new Date('2026-12-30T10:00:00Z').getTime()
const at = (days, time = '02:14:00') => `${new Date(now - days * DAY).toISOString().slice(0, 10)}T${time}Z`

const named = [
  ['news.cedar.example', 'cedar', 'infected', 4], ['old.harbor.example', 'harbor', 'infected', 2], ['blog.maple.example', 'maple', 'look', 1],
  ['cedar.example', 'cedar', 'cleaned', 0], ['shop.maple.example', 'maple', 'cleaned', 0], ['harbor.example', 'harbor', 'cleaned', 0], ['new.lake.example', 'lake', 'unchecked', 0],
]
const site = ([domain, account, state, count]) => ({ domain, account, state, count, checkedAt: state === 'unchecked' ? null : at(0), failed: null })
const clean = Array.from({ length: 37 }, (_, n) => [`site-${String(n + 1).padStart(2, '0')}.example`, `user${n + 1}`, 'clean', 0])
const FOUND = [0, 1, 0, 0, 2, 0, 0, 0, 5, 3, 0, 0, 1, 0, 0, 0, 0, 9, 4, 0, 0, 2, 0, 0, 0, 1, 0, 0, 3, 6]

export const cleanerView = {
  revision: 'a'.repeat(64), policy: { nightly: true, clean: false, arrival: true }, work: null, checkedAt: at(0), nextAt: '2026-12-31T02:00:00Z',
  arrival: { state: 'watching', reason: null, since: at(4), files: 3120, missedAt: null },
  sites: [...clean, ...named].map(site),
  days: FOUND.map((found, n) => ({ day: at(29 - n).slice(0, 10), found, cleaned: Math.min(found, 3) })),
}

const found = (id, path, reason, way, certain = true) => ({ id, path, reason, certain, way, line: 3, bytes: 4096, changedAt: at(3), foundAt: at(2), rules: [], note: null })
export const cleanerSite = {
  domain: 'news.cedar.example', account: 'cedar', state: 'infected', checkedAt: at(0), fullAt: at(3), files: 12480, failed: null,
  found: [
    found('f1', 'wp-content/uploads/2026/12/image.php', 'picture-program', 'taken'), found('f2', 'wp-includes/load.php', 'core-changed', 'original'),
    found('f3', 'index.php', 'hidden-code', 'cut'), found('f4', 'wp_options', 'database-script', 'script', false),
    { ...found('f5', 'tools/mailer.txt', 'own-rule', 'taken', false), rules: ['bulk_mailer'], note: 'Sends mail to a list' },
  ],
  honest: [{ id: 'h1', path: 'tools/export.php', reason: 'hidden-code', at: at(9, '11:20:00'), actor: 'root' }],
  originals: [
    { id: 'o1', path: 'wp-content/themes/paper/footer.php', reason: 'hidden-code', way: 'cut', at: at(12), keepUntil: at(-18), actor: 'root', program: null, version: null },
    { id: 'o2', path: 'wp-content/plugins/contact', reason: 'old-version', way: 'updated', at: at(12, '09:40:00'), keepUntil: at(-18, '09:40:00'), actor: 'root', program: { name: 'Contact', version: '5.8' }, version: '6.1' },
  ],
  last: { domain: 'news.cedar.example', at: at(12), cleaned: 3, left: [], program: null },
}

const source = ['<?php', '/* Loads the first files of the website. */', '/* 1 line of hidden code (2,184 characters) */', "define( 'WPINC', 'wp-includes' );", "require ABSPATH . WPINC . '/version.php';", 'wp_check_php_mysql_versions();']
const lines = (texts, marked = []) => ({ first: 1, of: texts.length + 34, lines: texts.map((text, n) => ({ text, marked: marked.includes(n) })) })
export const cleanerFile = id => {
  const { path, reason, certain, way } = cleanerSite.found.find(file => file.id === id) ?? cleanerSite.found[0]
  return { id, path, reason, certain, way, now: lines(source, [2]), ...(way === 'taken' ? {} : { after: lines(source.filter((_, n) => n !== 2)) }) }
}

export const cleanerRules = {
  revision: 'r'.repeat(64), policy: { rules: 'rule bulk_mailer {\n  strings: $a = "BULK-LIST"\n  condition: $a\n}\n' }, names: ['bulk_mailer'], available: true,
}

export const cleanerTrace = {
  domain: 'news.cedar.example', logReaches: true,
  events: [
    { kind: 'request', at: at(3, '02:13:40'), method: 'POST', path: '/wp-content/plugins/contact/send.php', ip: '203.0.113.44', times: 1 },
    { kind: 'appeared', at: at(3, '02:14:00'), path: 'wp-content/uploads/2026/12/image.php', times: 1 },
    { kind: 'opened', at: at(3, '02:16:00'), path: '/wp-content/uploads/2026/12/image.php', times: 12, visitors: 2 },
    { kind: 'appeared', at: at(2, '19:40:00'), path: 'wp-includes/load.php', times: 3 },
  ],
  steps: [
    { step: 'update', install: '', slug: 'contact', name: 'Contact', version: '5.8', newest: '6.1' },
    { step: 'media', domainId: 'd1', accountId: 'a1', directory: '/wp-content/uploads', extensions: ['php', 'phtml', 'phar'], done: false },
    { step: 'keys', install: '', done: true },
  ],
}
