import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { staleEntries } from './third-party-notices.mjs'

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8')
const [notices, cargo, pnpm] = ['THIRD-PARTY-NOTICES.md', 'Cargo.lock', 'pnpm-lock.yaml'].map(read)

test('the third-party notices name every locked crate and package', () => {
  assert.deepEqual(staleEntries(notices, cargo, pnpm), [], 'run: node scripts/third-party-notices.mjs write')
})

test('a new version, a new crate and a package that is gone are found', () => {
  const crate = notices.match(/^\| `serde` \| ([^ ]+) \|/m)[1]
  const lock = `${cargo.replace(`name = "serde"\nversion = "${crate}"`, 'name = "serde"\nversion = "99.0.0"')}\n[[package]]\nname = "unknown"\nversion = "1.0.0"\nsource = "registry"\n`
  assert.deepEqual(staleEntries(notices, lock, pnpm.replaceAll('react-dom@', 'gone@')).map((entry) => entry.replace(/\d+\.\d+\.\d+/, 'N')),
    ['serde N is not listed', 'unknown N is not listed', 'serde N is not in Cargo.lock', '@floating-ui/react-dom N is not in pnpm-lock.yaml', 'react-dom N is not in pnpm-lock.yaml'])
})

test('every notice a table points to is there, once', () => {
  const texts = [...notices.matchAll(/^<a id="text-(\d+)"><\/a>$/gm)].map(([, n]) => Number(n))
  assert.deepEqual(texts, texts.map((_, index) => index + 1))
  for (const [, n] of notices.matchAll(/\(#text-(\d+)\)/g)) assert.ok(Number(n) <= texts.length, `text ${n}`)
})
