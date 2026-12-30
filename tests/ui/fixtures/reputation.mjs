// What the page of the mail quality shows: three sending addresses, one of them listed, and the domains with a known end.
const day = days => new Date(Date.now() + days * 86_400_000).toISOString().slice(0, 19) + 'Z'

export const reputation = {
  checkedAt: '2026-12-30T02:14:00Z',
  addresses: [
    { address: '192.0.2.10', listed: [], unread: [] },
    { address: '192.0.2.25', listed: ['zen.spamhaus.org', 'bl.spamcop.net'], unread: [] },
    { address: '2001:db8:21:4::10', listed: [], unread: ['zen.spamhaus.org'] },
  ],
  domains: [
    { domain: 'bakery.example', account: 'bakery', ends: day(5) },
    { domain: 'shop.example', account: 'shopco', ends: day(21) },
    ...['clinic', 'docs', 'garage', 'hotel', 'library', 'news', 'school', 'studio', 'a-very-long-website-name-for-a-small-company', 'garden'].map((name, i) => ({ domain: `${name}.example`, account: name.slice(0, 16), ends: day(90 + i * 31) })),
  ],
  withoutDate: 4,
}

export const mailQuality = {
  hostname: 'server.example', helo: 'server.example', truncated: false, maxCheck: 50,
  addresses: [{ address: '192.0.2.10', version: 4, public: true }, { address: '2001:db8:21:4::10', version: 6, public: true }],
  domains: reputation.domains.map(row => ({ domain: row.domain, account: row.account, mailboxes: 3, zone: true })),
}
