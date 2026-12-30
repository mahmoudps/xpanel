/** What the repair center answers: one damaged table, updates, wrong owners and space to free. */
const at = '2026-12-30T02:04:00Z'
const GB = 1024 ** 3
const step = (kind, what, need, rest = {}) => ({
  id: `${kind}:${what}`, kind, what, need, chosen: need !== 'offer', can: true, undo: false, ...rest,
})
const area = (id, state, steps, facts) => ({ id, state, checkedAt: at, failed: null, steps, facts })

export const repairView = {
  areas: [
    area('databases', 'now', [
      step('table-repair', 'shop_main.orders', 'now', { bytes: 48 * 1024 ** 2, facts: { schema: 'shop_main', table: 'orders', engine: 'Aria' } }),
    ], { tables: 912, checked: 912, whole: true }),
    area('packages', 'soon', [
      step('updates-security', '', 'soon', { count: 3, names: ['openssl', 'libssl3', 'curl'] }),
      step('updates-other', '', 'offer', { count: 11, names: ['tzdata', 'php8.4-cli', 'php8.4-fpm', 'git'] }),
    ], { updatesRead: true, restart: false }),
    area('folders', 'soon', [
      step('files-owner', 'cedar', 'soon', { count: 306, names: ['public_html/uploads'], undo: true }),
      step('files-open', 'harbor', 'soon', { count: 12, names: ['public_html/config.php'], undo: true }),
    ], { accounts: 40, checked: 40, unread: 0, after: null }),
    area('dns', 'soon', [
      step('record-gone', 'old.cedar.example CNAME gone.example', 'soon', { undo: true, facts: { zone: 'cedar.example', record: {} } }),
      step('record-gone', 'harbor.example MX mail.gone.example', 'soon', { undo: true, chosen: false, facts: { zone: 'harbor.example', record: {} } }),
    ], { zones: 42, records: 611 }),
    area('space', 'offer', [
      step('logs', 'web', 'offer', { bytes: 1.4 * GB, count: 214, chosen: true }),
      step('logs', 'site', 'offer', { bytes: 0.6 * GB, count: 96 }),
      step('package-cache', '', 'offer', { bytes: 1.1 * GB, chosen: true }),
      step('kernels', '', 'offer', { bytes: 2.1 * GB, count: 4, names: ['linux-image-6.8.0-31-generic', 'linux-modules-6.8.0-31-generic'], chosen: true }),
      step('trash', 'cedar', 'offer', { bytes: 0.6 * GB, count: 31, chosen: true }),
      step('trash', 'harbor', 'offer', { bytes: 0.3 * GB, count: 8, chosen: true }),
      step('archive', 'maple/public_html/backup.zip', 'offer', { bytes: 0.3 * GB, undo: true, facts: { account: 'maple', path: 'public_html/backup.zip' } }),
    ], { total: 150 * GB, used: 106 * GB }),
    area('panel', 'good', [], { files: 1180, releaseChecked: at }),
    area('sites', 'good', [], { sites: 42, certificates: 42 }),
    area('mail', 'good', [], { waiting: 0 }),
  ],
  done: [
    { id: 'done3', at: '2026-12-29T02:06:00Z', actor: 'system', area: 'sites', kind: 'certificate', what: 'cedar.example', undo: false },
    { id: 'done2', at: '2026-12-29T02:05:00Z', actor: 'system', area: 'sites', kind: 'certificate', what: 'harbor.example', undo: false },
    { id: 'done1', at: '2026-12-24T02:03:00Z', actor: 'system', area: 'space', kind: 'logs', what: 'web', bytes: 3.8 * GB, undo: false },
    { id: 'done0', at: '2026-12-20T10:14:00Z', actor: 'root', area: 'folders', kind: 'files-owner', what: 'maple', count: 41, undo: true },
    { id: 'donex', at: '2026-12-19T09:02:00Z', actor: 'root', area: 'databases', kind: 'table-repair', what: 'maple_blog.posts', failed: 'no_room', undo: false },
  ],
  work: null,
  night: { check: true, updates: true, folders: false, space: false },
  nightRevision: 'a'.repeat(64),
  nextNight: '2026-12-31T02:00:00Z',
  keepDays: 30,
}
