import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { describe, it } from 'node:test'
import { completeReply } from '../tests/ui/fixtures/reply-data.mjs'
import { HOST_READINGS, records } from '../tests/ui/fixtures/reply-records.mjs'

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
    const jobs = Array.from({ length: 8 }, (_, i) => ({ id: `job-${i}` }))
    assert.equal(complete('xwhm', '/api/jobs', { jobs, total: 2 }, 'short').total, 8)
    assert.equal(complete('xwhm', '/api/jobs', undefined, 'long').total, 40)
    const page = complete('xwhm', '/api/jobs?limit=25', undefined, 'long')
    assert.deepEqual([page.jobs.length, page.total], [25, 40])
    assert.equal(complete('xwhm', '/api/jobs', undefined, 'empty').total, 0)
    // The health check `drift` is a name, not a bad state to be healed.
    const { checks } = complete('xwhm', '/api/server/server-health', { checks: [{ id: 'drift', state: 'ok' }, { id: 'bandwidth', state: 'ok' }] }, 'short')
    assert.deepEqual(checks.slice(0, 2).map(check => check.id), ['drift', 'bandwidth'])
    assert.equal(new Set(checks.map(check => check.id)).size, checks.length)
  })

  it('looks like a system in use: a fault here and there, and room in the plan', () => {
    const { services } = complete('xwhm', '/api/server/overview', undefined, 'short')
    assert.deepEqual(services.filter(item => item.state !== 'active').map(item => item.state), ['not-installed', 'failed'])
    const { accounts } = complete('xwhm', '/api/accounts', undefined, 'long')
    assert.ok(accounts.filter(account => account.status !== 'active').length <= 2)
    const caps = { addonDomains: 10, mailboxes: 25, databases: 10 }
    const { plan, databases } = complete('xpanel', '/api/account/home', { plan: { caps } }, 'long')
    assert.ok(databases.length < plan.caps.databases)
    const { cache, host } = complete('xpanel', '/api/account/runtime', undefined, 'long')
    assert.deepEqual([cache.map(item => item.service), host.runtimes.length], [['memcached', 'redis'], 3])
  })

  it('fills what the declaration leaves open, and the readings a page asks for with a POST', () => {
    const { model } = complete('xpanel', '/api/domains/one/web-directives/error-pages', undefined, 'long')
    assert.equal(model.entries[0].code, 404)
    const { report } = complete('xpanel', '/api/account/web-stats', undefined, 'long')
    assert.ok(report.urls.every(row => row.slice(1).every(Number.isFinite)))
    assert.equal(complete('xpanel', '/api/account/alerting/channels', undefined, 'long').channels.length, 3)
    const machine = { engines: [{ engine: 'docker', containers: [{ id: '1', name: 'another-project', image: 'x', ports: [], state: 'running', status: 'Up' }] }] }
    assert.doesNotMatch(JSON.stringify(complete('xwhm', '/api/server/software/containers', machine, 'long')), /another-project/)
    const real = { identity: { hostname: 'real-machine', kernel: '1.2.3' }, disks: [{ mount: '/srv/other-project' }] }
    assert.doesNotMatch(JSON.stringify(['/api/server/info', '/api/server/services', '/api/server/monitoring/processes'].map(url => complete('xwhm', url, real, 'long'))), /real-machine|other-project/)
    assert.doesNotMatch(JSON.stringify(complete('xpanel', '/api/account/server-information', { hostname: 'real-machine', os: { id: 'ubuntu', version: '26.04', arch: 'x86_64', kernel: '1.2.3' } }, 'long')), /real-machine|1\.2\.3/)
    assert.equal(complete('xwhm', '/api/server/mail-server/outbound', undefined, 'long').settings.length, 13)
    const { staged } = complete('xwhm', '/api/firewall', undefined, 'long')
    assert.ok(staged.diff.changed.every(id => staged.rules.some(rule => rule.id === id)))
    assert.equal(complete('xwhm', '/api/server/host-tools/watchdog', undefined, 'long').services.length, 6)
    const { manifest, summary } = complete('xwhm', '/api/server/support', undefined, 'long')
    assert.deepEqual([manifest.sections.length, manifest.excluded.length, summary.failedJobs.items.length], [6, 3, 10])
    const network = { hostname: { state: 'read', value: 'real-machine' }, pool: [{ address: '1.2.3.4', interfaceName: 'br-other' }] }
    assert.doesNotMatch(JSON.stringify(complete('xwhm', '/api/server/server-observation/network', network, 'long')), /real-machine|1\.2\.3\.4|br-other/)
    const cleanup = complete('xwhm', '/api/server/host-tools/log-cleanup', undefined, 'short').categories
    assert.deepEqual(cleanup.map(item => item.id), ['web', 'mail', 'system', 'site', 'journal'])
    const { definitions } = complete('xwhm', '/api/server/account-enhancements', undefined, 'long').document
    assert.equal(new Set(definitions.map(item => item.id)).size, 40)
    assert.ok(definitions.every(item => /^[a-z][a-z0-9-]{0,47}$/.test(item.id) && (item.kind === 'flag') === (item.min === null)))
    const { items } = complete('xwhm', '/api/server/monitoring/processes', undefined, 'long')
    assert.ok(items.some(item => item.protection === null) && items.every(item => [null, 'panel', 'root'].includes(item.protection)))
    assert.equal(complete('xwhm', '/api/server/ops-assistant', undefined, 'long').history[0].at, Math.floor(now / 1000))
    const list = op => records('POST', '/api/accounts/browserowner/files', { op, path: '/' }, { mode: 'long', now })
    assert.equal(list('list').entries.length, 40)
    assert.deepEqual([list('browse').entries.length, list('browse').total, list('browse').paged], [40, 40, false])
    assert.equal(list('list-trash').items.length, 40)
    assert.equal(list('delete'), undefined)
  })

  it('reports one server, whatever the machine under the audit is short of', () => {
    const machine = full => ({
      '/api/server/server-health': { checks: ['memory', 'swap', 'disk-space', 'reboot', 'drift'].map(id => ({ id, state: full && id !== 'drift' ? 'problem' : 'ok', reason: full && id !== 'drift' ? 'space_low' : 'ok', facts: {}, ...(id === 'disk-space' && { items: [{ name: full ? '/srv' : '/' }] }) })) },
      '/api/server/overview': { services: full ? [] : [{ id: 'nginx' }], hostSample: { load1: full ? 90 : 0, disk: { usedBytes: full ? 99 : 1 } }, performanceHistory: { cpuPercent: full ? [100] : [], memoryMb: [], samples: full ? [{ load1: 90 }] : [] } },
      '/api/server/monitoring/disk': { filesystems: { state: 'read', items: full ? [{ mount: '/srv' }] : [] } },
      '/api/server/ops-assistant': { history: [], summary: { diskPercent: full ? 99 : 5, memoryPercent: full ? 97 : 5 }, checks: { api: 'ok', disk: full ? 'high' : 'ok', memory: full ? 'high' : 'ok', backup: 'unknown' }, overall: full ? 'critical' : 'incomplete',
        explanation: full ? 'Low free space can interrupt writes and backups.' : 'There is no recent confirmed backup run. Check the schedule and last run before starting another.' },
    })
    const [busy, idle] = [true, false].map(machine)
    for (const path of Object.keys(busy)) {
      assert.match(path, HOST_READINGS)
      const answer = body => ({ ...body, ...records('GET', path, body, { mode: 'server', now }) })
      assert.deepEqual(answer(busy[path]), answer(idle[path]), path)
    }
  })

  it('answers a detail with the record that was asked for, and nothing for an undeclared read', () => {
    assert.equal(complete('xwhm', '/api/jobs/job-7', undefined, 'short').job.id, 'job-7')
    assert.equal(complete('xwhm', '/api/no/such/read', undefined, 'short'), undefined)
    assert.throws(() => complete('xwhm', '/api/accounts', undefined, 'full'))
  })
})
