import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { describe, it } from 'node:test'
import { completeReply } from '../tests/ui/fixtures/reply-data.mjs'

const now = Date.UTC(2026, 11, 22, 8)
const complete = (surface, url, real, mode) => completeReply(surface, url, real, { mode, now })
const replies = JSON.parse(readFileSync(new URL('../rust/crates/xpanel-contract/src/reply_bodies.json', import.meta.url), 'utf8'))

// The check of rust/crates/xpanel-contract/src/reply.rs, for what the generator can answer.
function mismatch(schema, value, path = 'reply') {
  const types = [schema.type ?? []].flat()
  const type = value === null ? 'null' : Array.isArray(value) ? 'array' : typeof value
  if (types.length && !types.includes(type)) return `${path}: ${type}, the schema says ${types}`
  if (type === 'array') return value.map((item, i) => mismatch(schema.items ?? {}, item, `${path}[${i}]`)).find(Boolean)
  if (type !== 'object') return undefined
  const absent = (schema.required ?? []).find(name => value[name] === undefined)
  if (absent) return `${path}.${absent}: absent`
  return Object.entries(schema.properties ?? {}).filter(([name]) => value[name] !== undefined)
    .map(([name, field]) => mismatch(field, value[name], `${path}.${name}`)).find(Boolean)
}

describe('generated replies of the interface audit', () => {
  it('fits every declared read, with long lists in every tenth', () => {
    let reads = 0
    for (const [key, schema] of Object.entries(replies)) {
      const words = key.split(' ')
      if (words.at(-2) !== 'GET') continue
      const surface = { account: 'xpanel', server: 'xwhm', mailbox: 'xmail' }[words.length === 3 ? words[0] : 'server']
      for (const mode of reads % 10 ? ['short', 'empty'] : ['long', 'short', 'empty']) {
        const reply = complete(surface, words.at(-1).replaceAll('{param}', 'one'), undefined, mode)
        assert.equal(mismatch(schema, reply), undefined, `${key} ${mode}`)
      }
      reads++
    }
    assert.ok(reads > 400)
  })

  it('holds many, two or no records and gives the same data again', () => {
    const count = mode => complete('xwhm', '/api/accounts', undefined, mode).accounts.length
    assert.deepEqual(['long', 'short', 'empty'].map(count), [40, 2, 0])
    assert.deepEqual(complete('xwhm', '/api/accounts', undefined, 'long'), complete('xwhm', '/api/accounts', undefined, 'long'))
    const ids = complete('xwhm', '/api/accounts', undefined, 'long').accounts.map(account => account.id)
    assert.equal(new Set(ids).size, 40)
  })

  it('keeps what the server answered and completes the rest', () => {
    const real = { accounts: [{ username: 'browserowner', status: 'active' }] }
    const { accounts } = complete('xwhm', '/api/accounts', real, 'long')
    assert.equal(accounts.length, 40)
    assert.equal(accounts[0].username, 'browserowner')
    assert.match(accounts[0].createdAt, /^2026-12-/)
    assert.equal(complete('xwhm', '/api/accounts', real, 'empty').accounts.length, 1)
    // The health check `drift` is a name, not a bad state to be healed.
    const { checks } = complete('xwhm', '/api/server/server-health', { checks: [{ id: 'drift', state: 'ok' }, { id: 'bandwidth', state: 'ok' }] }, 'short')
    assert.deepEqual(checks.slice(0, 2).map(check => check.id), ['drift', 'bandwidth'])
    assert.equal(new Set(checks.map(check => check.id)).size, checks.length)
  })

  it('answers a detail with the record that was asked for, and nothing for an undeclared read', () => {
    assert.equal(complete('xwhm', '/api/jobs/job-7', undefined, 'short').job.id, 'job-7')
    assert.equal(complete('xwhm', '/api/no/such/read', undefined, 'short'), undefined)
    assert.throws(() => complete('xwhm', '/api/accounts', undefined, 'full'))
  })
})
