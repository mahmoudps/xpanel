// What the firewall answers about outgoing connections and known bad addresses, on a server that has watched for two days.
const at = hours => new Date(Date.UTC(2026, 0, 1) - hours * 3_600_000).toISOString()

const row = (account, username, address, port, country, hits, hours, refused = false, protocol = 'tcp') =>
  ({ account, username, address, port, protocol, country, hits, refused, first: at(hours + 20), last: at(hours) })

const account = (id, username, watched, refused = 0, ownMode = null) =>
  ({ id, username, mode: ownMode ?? 'watch', ownMode, readyAt: at(24), watched, refused })

export const outgoingView = {
  revision: 'o'.repeat(64),
  policy: {
    mode: 'watch', accounts: { a4: 'block' },
    allowed: [{ address: '203.0.113.40', port: 3306, account: 'a1' }, { address: '198.51.100.0/24' }, { port: 22, account: 'a3' }],
  },
  application: 'applied', readyAt: at(24), observedAt: at(0),
  accounts: [
    account('a1', 'alnoor', 214), account('a2', 'bookshop', 3), account('a3', 'clinic', 0), account('a4', 'dallah', 0, 1840, 'block'),
    account('a5', 'eventhall', 0), account('a6', 'farmers', 12),
  ],
  rows: [
    row('a4', 'dallah', '192.0.2.77', 6667, 'NL', 1840, 0.1, true), row('a1', 'alnoor', '203.0.113.9', 5432, 'DE', 201, 0.4),
    row('a1', 'alnoor', '203.0.113.115', 8443, 'US', 13, 3), row('a6', 'farmers', '198.51.100.201', 1883, 'FR', 12, 5),
    row('a2', 'bookshop', '2001:db8:20::15', 123, 'SE', 3, 9, false, 'udp'),
  ],
}

const source = (id, maker, mode, values = {}) => ({
  id, maker, terms: maker && 'https://example.com/', mode, entries: 0, fetchedAt: null, nextAt: null, made: null, note: null, error: null,
  readyAt: null, hits: 0, lastHit: null, ...values,
})

export const knownView = {
  revision: 'k'.repeat(64),
  policy: { sources: { spamhaus: 'block', blocklist_de: 'watch', linked: 'watch' }, signInPorts: false, crowdsecUrl: 'http://127.0.0.1:8080' },
  sources: [
    source('spamhaus', 'The Spamhaus Project', 'block', { entries: 1859, hits: 412, made: at(6), fetchedAt: at(5), readyAt: at(30), note: '(c) The Spamhaus Project SLU' }),
    source('blocklist_de', 'blocklist.de', 'watch', { entries: 26_724, hits: 3190, fetchedAt: at(0.4), readyAt: at(-14) }),
    source('cins', 'CINS Army', 'off'),
    source('linked', null, 'watch', { entries: 38, hits: 57, fetchedAt: at(0), readyAt: at(2) }),
    source('crowdsec', null, 'off'),
  ],
  linkedServers: [{ server: 'server-two', bans: 38 }], crowdsecKeySaved: false, observedAt: at(0),
}
