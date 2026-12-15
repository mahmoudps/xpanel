import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve, sep } from 'node:path'
import { afterEach, before, describe, it } from 'node:test'
import { BROWSER_ACCEPTANCE, REQUIRED_IDS, SHARD_COUNT, validateManifest } from './browser-acceptance-manifest.mjs'
import { aggregateReceipts, buildPlan, manifestHash, parseOptions, readSourceBytes, runShard, sourceIdentity } from './browser-acceptance-runner.mjs'

const identity = { commit: 'a'.repeat(40), source_sha256: 'b'.repeat(64), source_files: 19 }
let cachedActualIdentity
before(() => { cachedActualIdentity = sourceIdentity() })
const fixtures = []
const clone = value => JSON.parse(JSON.stringify(value))
const assertMatchObject = (actual, expected) => {
  for (const [key, value] of Object.entries(expected)) {
    assert.deepEqual(actual[key], value, `Mismatch at key ${key}`)
  }
}

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), 'xpanel-browser-runner-test-'))
  fixtures.push(root)
  await writeFile(join(root, '.node-version'), process.versions.node)
  return root
}

afterEach(async () => {
  for (const path of fixtures.splice(0)) {
    if (!resolve(path).startsWith(resolve(tmpdir()) + sep) || !path.split(sep).at(-1).startsWith('xpanel-browser-runner-test-')) {
      throw Error('Unsafe test fixture cleanup')
    }
    await rm(path, { recursive: true, force: false })
  }
})

const receipts = () => [1, 2, 3].map(shard => ({
  schema_version: 1, scope: 'browser-command-partition', execution_kind: 'process', run_id: 'ci-1', shard, shard_count: SHARD_COUNT,
  ...identity, manifest_sha256: manifestHash(), node: process.version, platform: process.platform, arch: process.arch, source_unchanged: true, status: 'passed', duration_ms: 123,
  steps: BROWSER_ACCEPTANCE.filter(entry => entry.shard === shard).map(entry => ({ id: entry.id, status: 'passed', exit_code: 0, signal: null, error_kind: null, duration_ms: 10 })),
}))

describe('canonical browser acceptance partitions', () => {
  it('covers application acceptance and built SPA surfaces across three shards', () => {
    assert.equal(validateManifest().entries, 4)
    assert.equal(REQUIRED_IDS.length, 4)
    const plans = [1, 2, 3].map(shard => buildPlan(shard, 'ci-1'))
    assert.deepEqual(plans.flatMap(plan => plan.steps.map(step => step.id)).sort(), [...REQUIRED_IDS].sort())
    assert.equal(new Set(plans.flatMap(plan => plan.steps.map(step => step.output))).size, 4)
    assert.deepEqual(plans[0].steps.map(step => step.id), ['application', 'spa-xpanel'])
    const entries = Object.fromEntries(BROWSER_ACCEPTANCE.map(entry => [entry.id, entry]))
    assert.deepEqual(entries.application.command, ['node', 'scripts/test-browser.mjs'])
    assert.deepEqual(entries['spa-xpanel'].command, ['node', 'tests/ui/playwright-spa-smoke.mjs', '--surface=xpanel', '--dist=apps/ui/dist'])
    assert.deepEqual(entries['spa-xwhm'].command, ['node', 'tests/ui/playwright-spa-smoke.mjs', '--surface=xwhm', '--dist=apps/ui/dist'])
    assert.deepEqual(entries['spa-xmail'].command, ['node', 'tests/ui/playwright-spa-smoke.mjs', '--surface=xmail', '--dist=apps/ui/dist'])
    for (const entry of BROWSER_ACCEPTANCE) assert.deepEqual(entry.env, {})
    const steps = plans.flatMap(plan => plan.steps)
    assert.match(steps.find(step => step.id === 'spa-xpanel').command.at(-1), /^--output=test-results\//)
    assert.match(steps.find(step => step.id === 'spa-xwhm').command.at(-1), /^--output=test-results\//)
    assert.match(steps.find(step => step.id === 'spa-xmail').command.at(-1), /^--output=test-results\//)
    assert.ok(steps.find(step => step.id === 'application').env.XPANEL_BROWSER_OUTPUT.includes('shard-1'))
  })

  for (const [index, mutate] of [
    entries => entries.slice(1),
    entries => { entries[1] = entries[0]; return entries },
    entries => { entries[0].id = 'unknown'; return entries },
    entries => { entries[0].shard = 4; return entries },
    entries => { entries[1].output.prefix = entries[0].output.prefix; return entries },
  ].entries()) {
    it(`rejects omitted, duplicate and malformed inventory (${index + 1})`, () => {
      assert.throws(() => validateManifest(mutate(clone(BROWSER_ACCEPTANCE))))
    })
  }

  for (const runId of ['../escape', 'a/b', 'a\\b', '.', 'a b', '']) {
    it(`rejects unsafe output run IDs: ${JSON.stringify(runId)}`, () => {
      assert.throws(() => buildPlan(1, runId))
    })
  }

  for (const args of [['--shard=0/3'], ['--shard=1/4'], ['--shard=1/3', '--shard=2/3'], ['--run-id=../x'], ['--unknown'], ['--aggregate=x', '--list']]) {
    it(`rejects unsupported CLI selection: ${JSON.stringify(args)}`, () => {
      assert.throws(() => parseOptions(args))
    })
  }

  it('validates coverage in a dry CLI without starting browsers or creating output', () => {
    const child = spawnSync(process.execPath, [resolve(import.meta.dirname, 'browser-acceptance-runner.mjs'), '--validate'], { encoding: 'utf8', windowsHide: true })
    assert.equal(child.status, 0)
    assertMatchObject(JSON.parse(child.stdout), { status: 'coverage_validated', proof_executed: false, entries: 4, shards: 3 })
  })

  it('serializes commands, isolates fixture environments and refuses overwritten evidence', async () => {
    const root = await fixture(), plan = buildPlan(2, 'unit-serial', root)
    let active = 0, peak = 0
    const temporary = []
    const execute = async (step, env) => {
      active++; peak = Math.max(active, peak); temporary.push(env.TEMP)
      assert.equal(env.TMP, env.TEMP); assert.equal(env.TMPDIR, env.TEMP)
      await new Promise(done => setImmediate(done))
      await mkdir(step.output, { recursive: true })
      active--
      return { exit_code: 0, signal: null, error_kind: null }
    }
    const result = await runShard(plan, { root, execute, identityReader: () => identity })
    assert.equal(result.status, 'passed')
    assert.equal(result.execution_kind, 'test-double')
    assert.equal(peak, 1)
    assert.equal(new Set(temporary).size, plan.steps.length)
    assert.equal(result.steps.every(step => step.status === 'passed' && step.duration_ms >= 0), true)
    assert.equal(JSON.parse(await readFile(join(plan.directory, 'partition-receipt.json'), 'utf8')).steps.length, plan.steps.length)
    await assert.rejects(() => runShard(plan, { root, execute, identityReader: () => identity }))
  })

  for (const outcome of [{ exit_code: 1, signal: null }, { exit_code: null, signal: 'SIGTERM' }, { exit_code: 0, signal: null }]) {
    it(`fails on unsuccessful exit or absent evidence and records remaining not_run: ${JSON.stringify(outcome)}`, async () => {
      const root = await fixture(), plan = buildPlan(3, 'unit-fail', root)
      let calls = 0
      const receipt = await runShard(plan, { root, identityReader: () => identity, execute: async () => { calls++; return outcome } })
      assert.equal(calls, 1)
      assert.equal(receipt.status, 'failed')
      assert.equal(receipt.steps[0].status, 'failed')
      assert.equal(receipt.steps.slice(1).every(step => step.status === 'not_run' && step.exit_code === null), true)
    })
  }

  it('hashes only regular source files contained inside the checkout', async () => {
    const root = await fixture()
    assert.equal(readSourceBytes(root, '.node-version').toString(), process.versions.node)
    assert.throws(() => readSourceBytes(root, '.'))
    assert.throws(() => readSourceBytes(root, '../outside'))
  })

  it('exercises real aggregate CLI file IO with explicitly synthetic structural receipts', async () => {
    // Metadata/parser fixture only: no browser command executes and these receipts are never uploaded.
    const directory = await fixture()
    const actual = cachedActualIdentity
    const items = receipts().map(receipt => ({ ...receipt, ...actual }))
    for (const item of items) {
      const output = join(directory, 'shard-' + item.shard)
      await mkdir(output)
      await writeFile(join(output, 'partition-receipt.json'), JSON.stringify(item))
    }
    const env = { ...process.env }
    delete env.GITHUB_STEP_SUMMARY
    const command = [resolve(import.meta.dirname, 'browser-acceptance-runner.mjs'), '--aggregate=' + directory, '--run-id=ci-1']
    const child = spawnSync(process.execPath, command, { encoding: 'utf8', windowsHide: true, env })
    assert.equal(child.status, 0, child.stderr)
    assertMatchObject(JSON.parse(child.stdout), { status: 'passed', commands: 4, ...actual })
    await rm(join(directory, 'shard-1', 'partition-receipt.json'))
    assert.equal(spawnSync(process.execPath, command, { encoding: 'utf8', windowsHide: true, env }).status, 1)
  })

  it('accepts only the complete same-source successful three-shard union', () => {
    assertMatchObject(aggregateReceipts(receipts(), { runId: 'ci-1', identity }), { status: 'passed', commands: 4, shards: 3 })
  })

  for (const [index, mutate] of [
    items => items.slice(1),
    items => { items[1] = items[0]; return items },
    items => { items[0].run_id = 'wrong'; return items },
    items => { items[0].source_sha256 = 'c'.repeat(64); return items },
    items => { items[0].commit = 'c'.repeat(40); return items },
    items => { items[0].manifest_sha256 = 'c'.repeat(64); return items },
    items => { items[0].node = 'v0.0.0'; return items },
    items => { items[0].platform = 'wrong-platform'; return items },
    items => { items[0].arch = 'wrong-arch'; return items },
    items => { items[0].source_unchanged = false; return items },
    items => { items[0].status = 'running'; return items },
    items => { items[0].execution_kind = 'test-double'; return items },
    items => { items[1].steps.pop(); return items },
    items => { items[1].steps[0] = items[0].steps[0]; return items },
    items => { items[0].steps[0].status = 'not_run'; return items },
    items => { items[0].steps[0].exit_code = null; return items },
    items => { items[0].steps[0].signal = 'SIGTERM'; return items },
    items => { items[0].steps[0].duration_ms = -1; return items },
  ].entries()) {
    it(`fails closed on incomplete, stale, duplicate, interrupted or fabricated receipt metadata (${index + 1})`, () => {
      assert.throws(() => aggregateReceipts(mutate(clone(receipts())), { runId: 'ci-1', identity }))
    })
  }
})
