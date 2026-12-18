import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync } from 'node:fs'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
process.env.PLAYWRIGHT_BROWSERS_PATH ??= join(root, '.tools', 'playwright-browsers')
const report = value => process.stdout.write(`XPANEL_TEST_LAYER=${JSON.stringify(value)}\n`)

function walkFiles(dir, predicate) {
  if (!existsSync(dir)) return []
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'dist' || entry.name === 'target' || entry.name.startsWith('.')) {
      continue
    }
    const full = join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walkFiles(full, predicate))
    else if (predicate(full, entry.name)) out.push(full)
  }
  return out
}

function collectSourceFingerprints(baseDir) {
  const tracked = new Set()
  for (const rel of [
    'apps/ui/package.json',
    'apps/ui/index.html',
    'apps/ui/vite.config.ts',
    'rust/crates/xpanel-api/Cargo.toml',
    'rust/crates/xpanel-agent/Cargo.toml',
    'tests/ui/playwright-spa-smoke.mjs',
    'scripts/test-browser.mjs',
    'apps/ui/dist/index.html',
    'rust/bin/xpanel-api',
    'rust/bin/xpanel-agent',
  ]) {
    const abs = join(baseDir, rel)
    if (existsSync(abs)) tracked.add(abs)
  }
  for (const dir of ['apps/ui/src', 'rust/crates/xpanel-api/src', 'rust/crates/xpanel-agent/src']) {
    for (const file of walkFiles(join(baseDir, dir), () => true)) tracked.add(file)
  }
  for (const file of walkFiles(join(baseDir, 'tests/browser'), (_p, name) => name.endsWith('.mjs'))) {
    tracked.add(file)
  }
  const relPaths = [...tracked].map(abs => relative(baseDir, abs).replaceAll('\\', '/')).sort()
  return relPaths.map(path => ({
    path,
    sha256: createHash('sha256').update(readFileSync(join(baseDir, path))).digest('hex'),
  }))
}

function hasCargo() {
  const res = spawnSync('cargo', ['--version'], { stdio: 'ignore', windowsHide: true })
  return res.status === 0
}

function ensureBuiltArtifacts(baseDir) {
  const distIndex = join(baseDir, 'apps/ui/dist/index.html')
  if (!existsSync(distIndex)) {
    throw new Error(`Built SPA bundle missing at ${distIndex}; build @xpanel/ui first.`)
  }
  const binDir = join(baseDir, 'rust/bin')
  const apiBin = join(binDir, 'xpanel-api')
  const agentBin = join(binDir, 'xpanel-agent')
  if (existsSync(apiBin) && existsSync(agentBin)) return

  mkdirSync(binDir, { recursive: true })
  const relApi = join(baseDir, 'target/release/xpanel-api')
  const relAgent = join(baseDir, 'target/release/xpanel-agent')
  if (!existsSync(relApi) || !existsSync(relAgent)) {
    const build = spawnSync('cargo', ['build', '--release', '-p', 'xpanel-api', '-p', 'xpanel-agent'], {
      cwd: baseDir,
      env: { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? '2' },
      stdio: 'inherit',
      windowsHide: true,
    })
    if (build.status !== 0) {
      throw new Error('Failed compiling Rust xpanel-api and xpanel-agent binaries.')
    }
  }
  if (!existsSync(apiBin) && existsSync(relApi)) copyFileSync(relApi, apiBin)
  if (!existsSync(agentBin) && existsSync(relAgent)) copyFileSync(relAgent, agentBin)
  if (!existsSync(apiBin) || !existsSync(agentBin)) {
    throw new Error('Compiled Rust binaries missing in rust/bin/xpanel-{api,agent}.')
  }
}

export async function browserPreflight() {
  try {
    const expectedNode = (await readFile(join(root, '.node-version'), 'utf8')).trim()
    if (process.versions.node !== expectedNode) {
      return { layer: 'browser', status: 'blocked', reasons: ['The pinned workspace Node runtime (.node-version) is required.'], exit_code: 2 }
    }
    if (!existsSync(join(root, 'apps/ui/dist/index.html'))) {
      return { layer: 'browser', status: 'blocked', reasons: ['Built SPA bundle apps/ui/dist/index.html is required.'], exit_code: 2 }
    }
    const hasRustBins = existsSync(join(root, 'rust/bin/xpanel-api')) && existsSync(join(root, 'rust/bin/xpanel-agent'))
    const hasReleaseBins = existsSync(join(root, 'target/release/xpanel-api')) && existsSync(join(root, 'target/release/xpanel-agent'))
    if (!hasRustBins && !hasReleaseBins && !hasCargo()) {
      return { layer: 'browser', status: 'blocked', reasons: ['Compiled rust/bin/xpanel-{api,agent} binaries or cargo toolchain are required.'], exit_code: 2 }
    }
    const { chromium } = await import('@playwright/test')
    import.meta.resolve('axe-core/axe.min.js')
    const executable = chromium.executablePath()
    if (!existsSync(executable)) return { layer: 'browser', status: 'blocked', reasons: ['Matching Chromium is not installed in the configured browser cache.'], exit_code: 2 }
    const probe = await chromium.launch({ headless: true, executablePath: executable, timeout: 20000 })
    const version = probe.version()
    await probe.close()
    return { layer: 'browser', status: 'ready', browser: 'chromium', browser_version: version, proof_executed: false, reasons: ['Preflight checks availability only; run the suite to obtain browser evidence.'] }
  } catch {
    return { layer: 'browser', status: 'blocked', reasons: ['Pinned browser dependencies, built SPA, Rust binaries, and a launchable Chromium are required.'], exit_code: 2 }
  }
}

const state = await browserPreflight()
if (state.status === 'blocked' || process.argv.includes('--preflight')) {
  report(state)
  process.exitCode = state.status === 'blocked' ? 2 : 0
} else {
  report({ layer: 'browser', status: 'running', proof: 'real Chromium + compiled Rust xpanel-api & xpanel-agent + built SPA' })
  const output = resolve(process.env.XPANEL_BROWSER_OUTPUT ?? join(root, 'test-results', 'browser'))
  try {
    ensureBuiltArtifacts(root)
    const { chromium, expect } = await import('@playwright/test')
    const { runBrowserAcceptance } = await import('../tests/browser/acceptance.mjs')
    const result = await runBrowserAcceptance({ chromium, expect })
    const fingerprints = collectSourceFingerprints(root)
    const passed = result.outcomes.filter(item => item.status === 'passed').length
    const failedCases = result.outcomes.filter(item => item.status === 'failed')
    const failed = failedCases.length
    const summary = { schema_version: 1, captured_at: new Date().toISOString(), layer: 'browser', status: failed ? 'failed' : 'passed', runtime: process.version, tests: { total: result.outcomes.length, passed, failed, skipped: 0 }, ...result, files: fingerprints }
    await mkdir(output, { recursive: true })
    await writeFile(join(output, 'browser-results.json'), `${JSON.stringify(summary, null, 2)}\n`)
    report({ layer: 'browser', status: summary.status, tests: summary.tests, evidence: join(output, 'browser-results.json') })
    // Emit only source-defined case and step labels and validated matcher names to CI logs.
    for (const { id, failure } of failedCases) {
      const caseId = /^[A-Z0-9-]{1,64}$/.test(id) ? id : 'unknown'
      const step = /^(?:[a-z0-9_]{1,64}|\/api\/auth\/[a-z0-9/-]{1,48})$/.test(failure?.step ?? '') ? failure.step : null
      const assertion = /^to[A-Za-z0-9]{1,62}$/.test(failure?.assertion ?? '') ? failure.assertion : null
      // An error class name (`TimeoutError`) tells a wait from an exception; never its message.
      const errorKind = /^[A-Z][A-Za-z]{0,63}$/.test(failure?.error_kind ?? '') ? failure.error_kind : null
      process.stdout.write(`XPANEL_BROWSER_FAILURE=${JSON.stringify({ id: caseId, step, assertion, error_kind: errorKind })}\n`)
    }
    process.exitCode = failed ? 1 : 0
  } catch (error) {
    // Never print raw browser errors: they may include form credentials or enrollment secrets.
    report({ layer: 'browser', status: 'failed', reasons: ['Browser harness or Rust fixture failed before completing its scenarios.'], error_kind: error?.name ?? 'Error' })
    process.exitCode = 1
  }
}
