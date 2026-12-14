/** One canonical command inventory. Shard numbers are stable, not calculated from case counts. */
export const SHARD_COUNT = 3
export const REQUIRED_IDS = Object.freeze(['application', 'spa-xpanel', 'spa-xwhm', 'spa-xmail'])
const spaSmoke = (id, shard, surface) => ({
  id,
  shard,
  command: ['node', 'tests/ui/playwright-spa-smoke.mjs', `--surface=${surface}`, '--dist=apps/ui/dist'],
  env: {},
  output: { kind: 'directory', prefix: id },
})
export const BROWSER_ACCEPTANCE = Object.freeze([
  { id: 'application', shard: 1, command: ['pnpm', 'test:browser'], env: {}, output: { kind: 'environment', key: 'XPANEL_BROWSER_OUTPUT', prefix: 'browser' } },
  spaSmoke('spa-xpanel', 1, 'xpanel'),
  spaSmoke('spa-xwhm', 2, 'xwhm'),
  spaSmoke('spa-xmail', 3, 'xmail'),
].map(entry => Object.freeze({ ...entry, command: Object.freeze(entry.command), env: Object.freeze(entry.env), output: Object.freeze(entry.output) })))

export function validateManifest(entries = BROWSER_ACCEPTANCE) {
  if (!Array.isArray(entries) || entries.length !== REQUIRED_IDS.length) throw new Error('Acceptance inventory is incomplete')
  const seen = new Set(), outputs = new Set()
  for (const entry of entries) {
    if (!REQUIRED_IDS.includes(entry.id) || seen.has(entry.id)) throw new Error('Unknown or duplicate acceptance ID')
    seen.add(entry.id)
    if (!Number.isInteger(entry.shard) || entry.shard < 1 || entry.shard > SHARD_COUNT) throw new Error('Invalid acceptance shard')
    if (!Array.isArray(entry.command) || !['node', 'pnpm'].includes(entry.command[0]) || !entry.command.every(arg => typeof arg === 'string' && arg.length > 0)) throw new Error('Invalid acceptance command')
    if (!entry.output || !['directory', 'file', 'vitest', 'environment'].includes(entry.output.kind) || !/^[a-z0-9-]+$/.test(entry.output.prefix) || outputs.has(entry.output.prefix)) throw new Error('Invalid or duplicate acceptance output')
    outputs.add(entry.output.prefix)
  }
  if (REQUIRED_IDS.some(id => !seen.has(id)) || Array.from({ length: SHARD_COUNT }, (_, i) => i + 1).some(shard => !entries.some(entry => entry.shard === shard))) throw new Error('Acceptance coverage is incomplete')
  return { entries: entries.length, shards: SHARD_COUNT, assignments: Array.from({ length: SHARD_COUNT }, (_, i) => entries.filter(entry => entry.shard === i + 1).map(entry => entry.id)) }
}
