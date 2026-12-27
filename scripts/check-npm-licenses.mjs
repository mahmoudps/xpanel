#!/usr/bin/env node
// License guard for npm dependencies. Reads `pnpm -r licenses list --json` from stdin and fails
// if any package uses a license outside the allow-list below.
// MPL-2.0 is allowed because the MPL-2.0 npm packages here (lightningcss, axe-core) are build and test tools only.
import { readFileSync } from 'node:fs'

const allowed = new Set([
  'MIT', 'MIT-0', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', 'ISC', '0BSD', 'BlueOak-1.0.0',
  'CC0-1.0', 'Unlicense', 'Zlib', 'Python-2.0', 'MPL-2.0',
])

const input = readFileSync(0, 'utf8').trim()
if (!input) {
  console.error('No license data received from pnpm.')
  process.exit(1)
}
const data = JSON.parse(input)
const problems = []
let count = 0
for (const [expression, packages] of Object.entries(data)) {
  count += packages.length
  // Accept SPDX expressions whose alternatives are all allowed, e.g. "MIT OR Apache-2.0".
  const terms = expression.replace(/[()]/g, '').split(/\s+(?:OR|AND)\s+/i).map(t => t.trim())
  const isAnd = /\sAND\s/i.test(expression)
  const ok = isAnd ? terms.every(t => allowed.has(t)) : terms.some(t => allowed.has(t))
  if (!ok) problems.push(`${expression}: ${packages.map(p => p.name).join(', ')}`)
}
if (problems.length) {
  console.error('npm packages with a license that is not allowed:')
  for (const p of problems) console.error(`  ${p}`)
  process.exit(1)
}
console.log(`npm licenses ok (${count} packages)`) 
