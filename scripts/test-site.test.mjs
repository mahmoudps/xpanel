import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { CONVERSIONS, PAGES, PICTURES, SYSTEMS, renderPage } from './site.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))
const read = (path) => readFileSync(`${root}${path}`, 'utf8')

test('the committed pages are what the generator writes', () => {
  for (const [locale, path] of Object.entries(PAGES)) assert.equal(read(path), renderPage(locale), `${path}: run node scripts/site.mjs page`)
})

test('every file a page of the website asks for is in the repository', () => {
  for (const [locale, path] of Object.entries(PAGES)) {
    const files = [...renderPage(locale).matchAll(/site\/[\w./-]+\.(?:webp|png|svg|woff2)/g)].map(([name]) => name)
    assert.ok(files.length >= Object.keys(PICTURES).length * 4, `${path}: pictures are missing`)
    for (const name of new Set(files)) assert.ok(existsSync(`${root}docs/${name}`), `${path}: docs/${name}`)
  }
})

test('every repository file a page links to exists', () => {
  for (const [locale, path] of Object.entries(PAGES)) {
    const linked = [...renderPage(locale).matchAll(/\/xpanel\/blob\/main\/([\w./-]+)/g)].map(([, name]) => name)
    assert.ok(linked.includes('TRADEMARKS.md'), `${path}: the policy on the name and logo is not linked`)
    for (const name of linked) assert.ok(existsSync(`${root}${name}`), `${path}: ${name}`)
  }
})

test('the website names the systems of the README and no other', () => {
  const line = read('README.md').match(/\*\*Supported systems:\*\* (.+)/)[1]
  const named = Object.fromEntries(Object.keys(SYSTEMS).map((name) => [name, []]))
  for (const part of line.split(';')) {
    const names = Object.keys(SYSTEMS).filter((name) => part.includes(name.replace(' Linux', '')))
    assert.ok(names.length, `the website does not name: ${part}`)
    for (const name of names) named[name] = part.match(/\d+(?:\.\d+)?/g)
  }
  assert.deepEqual(named, SYSTEMS)
})

test('the website offers a conversion in place only where docs/CONVERT.md opens it', () => {
  const rows = [...read('docs/CONVERT.md').split('## 1. What is open')[1].split('\n## ')[0].matchAll(/^\| (\w+) \| (.+) \|$/gm)].filter(([, panel]) => panel !== 'Panel')
  const open = Object.fromEntries(rows.map(([, panel, cell]) => {
    const systems = {}
    const versions = cell.replace(/\([^)]*\)/g, '')
    for (const name of Object.keys(SYSTEMS)) {
      const found = [...versions.matchAll(new RegExp(`${name} (\\d+(?:\\.\\d+)?)`, 'g'))].map(([, version]) => version)
      if (found.length) systems[name] = found
    }
    return [panel, systems]
  }))
  assert.deepEqual(open, Object.fromEntries(Object.entries(CONVERSIONS).filter(([, systems]) => Object.keys(systems).length)))
})
