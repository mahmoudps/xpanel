import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { KEYS, PAGES, messagesOf, renderPage, writtenFiles } from './site.mjs'
import { flattenLocaleMessages } from './i18n-catalog.mjs'
import { CONVERSIONS, PICTURES, SYSTEMS } from './site/pages.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))
const read = (path) => readFileSync(`${root}${path}`, 'utf8')
const pages = PAGES.map(({ locale, name, path }) => ({ locale, name, path, html: renderPage(locale, name) }))

test('the committed website is what the generator writes', () => {
  for (const [path, content] of writtenFiles()) assert.ok(existsSync(`${root}${path}`) && readFileSync(`${root}${path}`).equals(Buffer.from(content)), `${path}: run node scripts/site.mjs page`)
})

test('every file and page the website leads to is in the repository', () => {
  for (const { path, html } of [...pages, { path: 'docs/404.html', html: renderPage('en', '404') }]) {
    const found = [...html.matchAll(/(?:href|src|srcset)="(?!https?:|#)([^"]+)"/g)].map(([, link]) => link.replace(/[?#].*$/, ''))
    for (const link of new Set(found)) {
      const target = new URL(link, `http://site/${path.slice(5)}`).pathname
      assert.ok(existsSync(`${root}docs${target}${target.endsWith('/') ? 'index.html' : ''}`), `${path}: ${link}`)
    }
  }
})

test('both comparison pages count the panels in the migration table', () => {
  const count = Object.keys(CONVERSIONS).length
  const sources = `<bdi dir="ltr">${count}</bdi>`
  assert.ok(renderPage('en', 'compare').includes(`Moves from ${sources} panels`))
  assert.ok(renderPage('ar', 'compare').includes(`نقل من ${sources} لوحات`))
  const enOthers = { 4: 'four', 5: 'five', 6: 'six', 7: 'seven', 8: 'eight' }[count - 2]
  const arOthers = { 4: 'وأربع', 5: 'وخمس', 6: 'وست', 7: 'وسبع', 8: 'وثماني' }[count - 2]
  assert.ok(messagesOf('en').home.description.includes(`cPanel, Plesk and ${enOthers} others`), 'en home.description must match CONVERSIONS count')
  assert.ok(messagesOf('ar').home.description.includes(`cPanel وPlesk ${arOthers} لوحات أخرى`), 'ar home.description must match CONVERSIONS count')
})

test('a panel address can wrap at each path segment without changing its text', () => {
  const paths = Object.values(PICTURES).map(({ address }) => address).filter(Boolean)
  for (const locale of ['en', 'ar']) {
    const html = pages.filter((page) => page.locale === locale).map((page) => page.html).join('\n')
    for (const path of paths) {
      const shown = path.split('/').join('<wbr>/')
      assert.ok(html.includes(`<p class="address" dir="ltr">https://panel.example.com:${shown}</p>`), path)
    }
  }
})

test('every picture is shown, and the size it is given is its own', () => {
  const shown = pages.map(({ html }) => html).join('\n')
  for (const [name, { wide, phone }] of Object.entries(PICTURES)) {
    for (const [form, [width, height]] of Object.entries({ wide, phone })) {
      for (const language of ['en', 'ar']) {
        for (const theme of ['light', 'dark']) {
          const file = `site/${name}-${language}-${theme}-${form}.webp`
          assert.ok(shown.includes(file), `${file} is not on a page`)
          const bytes = readFileSync(`${root}docs/${file}`)
          // A lossy WebP holds its size in 14 bits each, 26 bytes in.
          const size = [bytes.readUInt16LE(26) & 0x3fff, bytes.readUInt16LE(28) & 0x3fff]
          assert.ok(Math.abs(size[0] / size[1] - width / height) < 0.01 && size[0] >= width, `${file} is ${size.join('×')}`)
        }
      }
    }
  }
})

test('every repository file a page links to exists', () => {
  for (const { path, html } of pages) {
    const linked = [...html.matchAll(/\/xpanel\/blob\/main\/([\w./-]+)/g)].map(([, name]) => name)
    assert.ok(linked.includes('TRADEMARKS.md'), `${path}: the policy on the name and logo is not linked`)
    for (const name of linked) assert.ok(existsSync(`${root}${name}`), `${path}: ${name}`)
  }
})

test('each page has one main heading, a title and a description of a length search results show', () => {
  for (const { locale, name, path, html } of pages) {
    assert.equal(html.match(/<h1>/g).length, 1, path)
    const { title, description } = messagesOf(locale)[KEYS[name] ?? name]
    assert.ok(title.length <= 60, `${path}: a title of ${title.length} characters`)
    assert.ok(description.length <= 200, `${path}: a description of ${description.length} characters`)
  }
})

test('every text of the catalogues is on a page', () => {
  const plain = (text) => text.replace(/<[^>]+>/g, '').replaceAll('&quot;', '"').replaceAll('&lt;', '<').replaceAll('&gt;', '>').replaceAll('&amp;', '&')
  for (const language of ['en', 'ar']) {
    const shown = plain([...pages.filter(({ locale }) => locale === language).map(({ html }) => html.replace(/(?:content|aria-label|alt|title|data-[a-z-]+)="([^"]*)"/g, '> $1 <')), renderPage('en', '404')].join('\n'))
    // The page for a wrong address is one file in both languages, so its head is in English.
    const { title, description, ...notFound } = messagesOf(language).notFound
    for (const [key, text] of Object.entries(flattenLocaleMessages({ ...messagesOf(language), notFound }))) {
      const missing = text.split(/\{\w+\}/).map((part) => part.trim()).filter((part) => part && !shown.includes(part))
      assert.deepEqual(missing, [], `${language} ${key} is not used`)
    }
  }
})

test('the questions a page shows are the questions its structured data gives', () => {
  for (const { path, html } of pages.filter(({ name }) => name === 'questions')) {
    const facts = JSON.parse(html.match(/<script type="application\/ld\+json">(.*?)<\/script>/s)[1])['@graph'][0]
    const text = html.replace(/<script[\s\S]*?<\/script>/g, '').replace(/<[^>]+>/g, '').replaceAll('&quot;', '"').replaceAll('&amp;', '&')
    assert.equal(facts['@type'], 'FAQPage')
    assert.equal(facts.mainEntity.length, html.match(/<article/g).length, path)
    for (const { name, acceptedAnswer } of facts.mainEntity) assert.ok(text.includes(name) && text.includes(acceptedAnswer.text), `${path}: ${name}`)
  }
})

test('the sitemap and llms.txt lead to every page, and robots.txt keeps no reader out', () => {
  const files = writtenFiles()
  for (const { path } of PAGES) {
    const address = `https://xpanel.atyaf.co/${path.slice(5, -'index.html'.length)}`
    assert.ok(files.get('docs/sitemap.xml').includes(`<loc>${address}</loc>`), address)
    assert.ok(files.get('docs/llms.txt').includes(`(${address})`), address)
  }
  assert.doesNotMatch(files.get('docs/robots.txt'), /Disallow: \S/)
})

test('the releases the website calls new are in the release notes', () => {
  const notes = JSON.parse(read('rust/crates/xpanel-agent/src/release_notes.json'))
  const known = JSON.stringify(notes)
  for (const name of ['later', 'earlier']) {
    const { version } = messagesOf('en').news[name]
    assert.equal(messagesOf('ar').news[name].version, version)
    assert.ok(known.includes(version), `${version} has no release notes`)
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
  assert.deepEqual(open, Object.fromEntries(Object.entries(CONVERSIONS).filter(([, systems]) => Object.keys(systems ?? {}).length)))
})
