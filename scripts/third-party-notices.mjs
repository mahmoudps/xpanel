#!/usr/bin/env node
// Writes the lists and license texts of THIRD-PARTY-NOTICES.md.
//   node scripts/third-party-notices.mjs write    after a dependency changed: reads the crates cargo fetched and one build of the interface
//   node scripts/third-party-notices.mjs check    the lists name what the lock files hold
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
const FILE = join(ROOT, 'THIRD-PARTY-NOTICES.md')
/** The workspace, and the program that is built apart from it. */
const CARGO = ['.', 'rust/file-rules']
const ROLES = ['runtime', 'build only', 'tests only', 'not built on Linux']
const LINUX = 'x86_64-unknown-linux-gnu'
const TEXT_NAME = /^(li[cs]en[cs]e|copying|copyright|notice|unlicen[cs]e)/i
const byName = (a, b) => a.name.localeCompare(b.name, 'en') || a.version.localeCompare(b.version, 'en', { numeric: true })

/** The packages Cargo.lock takes from a registry, as `name version`. */
export function lockedCrates(lock) {
  return lock.split('[[package]]').slice(1).filter((entry) => /^source = /m.test(entry))
    .map((entry) => `${entry.match(/^name = "(.+)"/m)[1]} ${entry.match(/^version = "(.+)"/m)[1]}`).sort()
}

/** The rows of the table under a heading, as `name version`. */
export function listed(notices, heading) {
  const start = notices.indexOf(`\n${heading}`)
  const section = notices.slice(start, notices.indexOf('\n## ', start + 1))
  return [...section.matchAll(/^\| `([^`]+)` \| ([^ |]+) \|/gm)].map(([, name, version]) => `${name} ${version}`).sort()
}

/** What the lists of the notices leave out, or name although it is gone. */
export function staleEntries(notices, cargoLocks, pnpmLock) {
  const crates = [...new Set(cargoLocks.flatMap(lockedCrates))]
  const named = listed(notices, '## 2. Rust crates')
  const packages = listed(notices, '## 3. npm packages')
  return [
    ...crates.filter((crate) => !named.includes(crate)).map((crate) => `${crate} is not listed`),
    ...named.filter((crate) => !crates.includes(crate)).map((crate) => `${crate} is not in Cargo.lock`),
    ...packages.filter((entry) => !pnpmLock.includes(`${entry.replace(/ (?=[^ ]*$)/, '@')}`)).map((entry) => `${entry} is not in pnpm-lock.yaml`),
  ]
}

function licenseTexts(folder, depth = 3) {
  return readdirSync(folder, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name, 'en')).flatMap((entry) => {
    const path = join(folder, entry.name)
    if (entry.isDirectory()) {
      if (TEXT_NAME.test(entry.name)) return readdirSync(path).sort().map((name) => join(path, name)).filter((file) => statSync(file).isFile())
      return depth > 0 && !['node_modules', 'tests', 'target'].includes(entry.name) ? licenseTexts(path, depth - 1) : []
    }
    return TEXT_NAME.test(entry.name) && !/\.(rs|js|mjs|ts|toml|json|c|h|py)$/i.test(entry.name) ? [path] : []
  })
}

function cratesOf(folder) {
  const read = (...more) => JSON.parse(execFileSync('cargo', ['metadata', '--locked', '--format-version', '1', ...more], { cwd: join(ROOT, folder), maxBuffer: 1 << 28 }))
  const all = read()
  const linux = read('--filter-platform', LINUX)
  const nodes = new Map(linux.resolve.nodes.map((node) => [node.id, node]))
  const reach = (kinds) => {
    const seen = new Set()
    const open = [...linux.workspace_members]
    while (open.length > 0) {
      const id = open.pop()
      if (seen.has(id)) continue
      seen.add(id)
      for (const next of nodes.get(id).deps) if (next.dep_kinds.some(({ kind }) => kinds.includes(kind))) open.push(next.pkg)
    }
    return seen
  }
  const runtime = reach([null])
  const built = reach([null, 'build'])
  const members = new Set(all.workspace_members)
  const list = all.packages.filter(({ id }) => !members.has(id)).map((crate) => ({
    name: crate.name, version: crate.version, license: crate.license ?? 'see the text', repository: crate.repository,
    role: runtime.has(crate.id) ? 'runtime' : built.has(crate.id) ? 'build only' : nodes.has(crate.id) ? 'tests only' : 'not built on Linux',
    texts: licenseTexts(dirname(crate.manifest_path)),
  }))
  return { members: members.size, list }
}

function crates() {
  const parts = CARGO.map(cratesOf)
  const named = new Map()
  for (const crate of parts.flatMap(({ list }) => list)) {
    const known = named.get(`${crate.name} ${crate.version}`)
    if (!known || ROLES.indexOf(crate.role) < ROLES.indexOf(known.role)) named.set(`${crate.name} ${crate.version}`, crate)
  }
  const list = [...named.values()].sort(byName)
  // A package published without its text takes the one of a package from the same repository.
  for (const crate of list.filter(({ texts, repository }) => texts.length === 0 && repository)) {
    crate.texts = list.find(({ texts, repository }) => texts.length > 0 && repository === crate.repository)?.texts ?? []
  }
  return { members: parts.reduce((sum, { members }) => sum + members, 0), list }
}

function npmPackages() {
  const out = mkdtempSync(join(tmpdir(), 'xpanel-notices-'))
  try {
    execFileSync('pnpm', ['exec', 'vite', 'build', '--sourcemap', '--outDir', out, '--emptyOutDir', '--logLevel', 'error'], { cwd: join(ROOT, 'apps/ui'), stdio: ['ignore', 'ignore', 'inherit'] })
    const folders = new Set()
    for (const map of readdirSync(out, { recursive: true }).filter((name) => name.endsWith('.map'))) {
      for (const source of JSON.parse(readFileSync(join(out, map), 'utf8')).sources) {
        const found = source.match(/node_modules\/\.pnpm\/[^/]+\/node_modules\/(?:@[^/]+\/)?[^/]+/)
        if (found) folders.add(join(ROOT, found[0]))
      }
    }
    const list = new Map()
    for (const folder of folders) {
      const { name, version, license } = JSON.parse(readFileSync(join(folder, 'package.json'), 'utf8'))
      list.set(`${name} ${version}`, { name, version, license, texts: licenseTexts(folder, 0) })
    }
    return [...list.values()].sort(byName)
  } finally {
    rmSync(out, { recursive: true, force: true })
  }
}

function write() {
  const old = readFileSync(FILE, 'utf8')
  const { members, list } = crates()
  const npm = npmPackages()
  const texts = new Map()
  const number = (text, user) => {
    const key = text.replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').trim()
    if (!texts.has(key)) texts.set(key, { number: texts.size + 1, users: new Set() })
    texts.get(key).users.add(user)
    return texts.get(key).number
  }
  const notices = ({ name, version, texts: files }) => {
    const numbers = [...new Set(files.map((file) => number(readFileSync(file, 'utf8'), `${name} ${version}`)))]
    return numbers.length > 0 ? numbers.map((n) => `[${n}](#text-${n})`).join(', ') : 'the package holds no text'
  }
  const count = (role) => list.filter((crate) => crate.role === role).length
  const crateRows = list.map((crate) => `| \`${crate.name}\` | ${crate.version} | ${crate.license} | ${crate.role} | ${notices(crate)} |`)
  const npmRows = npm.map((entry) => `| \`${entry.name}\` | ${entry.version} | ${entry.license} | ${notices(entry)} |`)
  const mpl = list.filter(({ license, role }) => role === 'runtime' && /^MPL-2\.0$/.test(license))
    .map(({ name, version, license, repository }) => `| \`${name}\` | ${version} | ${license} | <https://crates.io/crates/${name}/${version}> · ${repository} |`)
  const fonts = join(ROOT, 'apps/ui/public/fonts/plex')
  const fontTexts = readdirSync(fonts).filter((name) => !name.endsWith('.woff2')).sort()
  const fontNumbers = Object.fromEntries(fontTexts.map((name) => [name, number(readFileSync(join(fonts, name), 'utf8'), 'IBM Plex fonts')]))
  const part = (from, to) => old.slice(old.indexOf(`\n## ${from}. `) + 1, old.indexOf(`\n## ${to}. `) + 1)
  const table = (section, rows) => section.replace(/(\n\|[-|]+\|\n)(?:\|.*\n)+/, (_, rule) => `${rule}${rows.join('\n')}\n`)
  const [notice, license] = ['NOTICE', 'LICENSE'].map((word) => {
    const name = fontTexts.find((entry) => entry.toUpperCase().includes(word))
    if (!name) throw new Error(`no ${word} text beside the fonts`)
    return fontNumbers[name]
  })
  const escape = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
  const out = [
    old.slice(0, old.indexOf('\n## 1. ') + 1).replace(/^Generated from .*$/m, 'Generated from `Cargo.lock`, `rust/file-rules/Cargo.lock` and `pnpm-lock.yaml` with `node scripts/third-party-notices.mjs write`. Run it again whenever dependencies change; a test compares the lists.'),
    table(part(1, 2), mpl),
    table(part(2, 3), crateRows).replace(/^(?:`Cargo\.lock` lists|The two `Cargo\.lock` files list) .*$/m, `The two \`Cargo.lock\` files list ${list.length} external crates besides the ${members} xPanel crates. On Linux, ${count('runtime')} are runtime dependencies (compiled into the binaries or used by them), ${count('build only')} are used only when building, ${count('tests only')} only by tests, and ${count('not built on Linux')} are only for other operating systems or WebAssembly and are not built for Linux. All are listed below.`),
    table(part(3, 4), npmRows).replace(/list \d+ npm packages/, `list ${npm.length} npm packages`),
    part(4, 5).replace(/\[text \d+\]\(#text-\d+\)/, `[text ${notice}](#text-${notice})`).replace(/(SIL Open Font License 1\.1: )\[text \d+\]\(#text-\d+\)/, `$1[text ${license}](#text-${license})`),
    part(5, 7),
    '## 7. License texts\n\nIdentical texts are stored once and referenced by number from the tables above.\n',
    ...[...texts].map(([text, { number: n, users }]) => `\n<a id="text-${n}"></a>\n\n### Text ${n}\n\nUsed by: ${[...users].map((user) => (user === 'IBM Plex fonts' ? user : `\`${user}\``)).join(', ')}\n\n<pre>\n${escape(text)}\n</pre>\n`),
  ].join('')
  writeFileSync(FILE, out)
  const silent = [...list, ...npm].filter(({ texts: files }) => files.length === 0)
  console.log(`${list.length} crates, ${npm.length} npm packages, ${texts.size} texts; without a text of their own: ${silent.map(({ name }) => name).join(', ') || 'none'}`)
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const command = process.argv[2]
  if (command === 'write') write()
  else if (command === 'check') {
    const read = (...path) => readFileSync(join(ROOT, ...path), 'utf8')
    const stale = staleEntries(readFileSync(FILE, 'utf8'), CARGO.map((folder) => read(folder, 'Cargo.lock')), read('pnpm-lock.yaml'))
    for (const entry of stale) console.error(entry)
    if (stale.length > 0) process.exitCode = 1
    else console.log('the third-party notices name every locked crate and package')
  } else {
    console.error('usage: node scripts/third-party-notices.mjs write | check')
    process.exitCode = 2
  }
}
