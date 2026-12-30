/** What the database use page reads: one account at its limit, one with its own limits, and three slow queries. */
const at = '2026-12-30T10:20:00Z'
const everyone = { connections: 50, seconds: 300 }
const row = (account, users, connections, running, seconds, rest = {}) => ({
  account, users, connections, running, full: false, limits: everyone, own: false, seconds, rowsRead: seconds * 41_000, stopped: false, ...rest,
})

export const databaseUse = {
  revision: 'd'.repeat(64),
  state: 'read',
  observedAt: at,
  policy: { ...everyone, measure: true, accounts: { harbor: { connections: 120, seconds: null } } },
  server: { connections: 84, mostConnections: 300 },
  since: '2026-12-29T02:00:00Z',
  waiting: 0,
  rows: [
    row('cedar', 2, 50, 9, 5_130, { full: true, stopped: true }),
    row('harbor', 1, 17, 1, 1_904, { limits: { connections: 120, seconds: null }, own: true }),
    row('maple', 3, 6, 0, 642.4),
    row('willow', 1, 3, 0, 118),
    row('aspen', 1, 0, 0, 0),
  ],
}

const query = (account, database, text, times, totalSeconds, worstSeconds, rowsRead, rowsReturned, indexMissing) => ({
  account, database, query: text, times, totalSeconds, typicalSeconds: Math.round(totalSeconds / times * 10) / 10, worstSeconds, rowsRead, rowsReturned, indexMissing, lastAt: at,
})

export const slowQueries = {
  state: 'read',
  observedAt: at,
  seconds: 2,
  since: '2026-12-28T06:11:00Z',
  rows: [
    query('cedar', 'cedar_shop', 'SELECT p.ID, p.post_title, m.meta_value FROM wp_posts p JOIN wp_postmeta m ON m.post_id = p.ID WHERE m.meta_key = ? AND m.meta_value LIKE ? ORDER BY p.post_date DESC LIMIT ?', 412, 2_966.4, 31.2, 812_400, 12, true),
    query('maple', 'maple_blog', 'SELECT COUNT(*) FROM visits WHERE day BETWEEN ? AND ?', 96, 403.2, 6.1, 1_204_000, 1, true),
    query('harbor', 'harbor_news', 'SELECT * FROM articles', 14, 39.2, 3.4, 48_210, 48_210, false),
  ],
}
