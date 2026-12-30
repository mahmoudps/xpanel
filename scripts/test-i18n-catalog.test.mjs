import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { checkI18nCatalog, extractNamespaceKeyReferences, extractStaticTranslationKeys, findArabicInCode, findLocaleTextBranches } from './i18n-catalog.mjs'

const json = (value) => `${JSON.stringify(value, null, 2)}\n`

// A small repository: the shell catalog, one namespace, and UI modules written by each test.
function withRepo(files, check) {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-i18n-catalog-test-'))
  try {
    const base = {
      'scripts/install-command/en.json': json({}),
      'scripts/install-command/ar.json': json({}),
      'scripts/site/en.json': json({}),
      'scripts/site/ar.json': json({}),
      'apps/ui/src/lib/locales/en.json': json({ common: { save: 'Save' } }),
      'apps/ui/src/lib/locales/ar.json': json({ common: { save: 'حفظ' } }),
      'apps/ui/src/lib/locales/demoPages/en.json': json({ list: { title: 'Items', count: '{count, plural, one {# item} other {# items}}' }, tweaks: { cache: { label: 'Cache' } } }),
      'apps/ui/src/lib/locales/demoPages/ar.json': json({ list: { title: 'العناصر', count: '{count} من العناصر' }, tweaks: { cache: { label: 'التخزين المؤقت' } } }),
      'apps/ui/src/surfaces/demo/messages.ts': "import { loadNamespace } from '../../lib/i18n.tsx'\nawait loadNamespace('demoPages')\n",
      'apps/ui/src/lib/i18n.tsx': "export async function loadNamespace(namespace: string) {}\n",
      'apps/ui/src/main.tsx': "import './lib/i18n.tsx'\n",
    }
    for (const [path, text] of Object.entries({ ...base, ...files })) {
      if (text === null) continue
      mkdirSync(dirname(join(root, path)), { recursive: true })
      writeFileSync(join(root, path), text)
    }
    check(checkI18nCatalog(root))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
}

test('reads the keys passed to t, translate and lookupMessage as written', () => {
  const keys = extractStaticTranslationKeys("t('common.save'); translate(locale, 'demoPages.list.title'); lookupMessage(i.locale, `stateLabels.active`); x.t('no.key')")
  assert.deepEqual([...keys].sort(), ['common.save', 'demoPages.list.title', 'stateLabels.active'])
})

test('reads whole namespace keys and template heads, and no other namespace', () => {
  const refs = extractNamespaceKeyReferences("const a = { label: 'demoPages.list.title' }; t(`demoPages.tweaks.${id}.label`); 'other.key'", new Set(['demoPages']))
  assert.deepEqual([...refs.keys], ['demoPages.list.title'])
  assert.deepEqual([...refs.prefixes], ['demoPages.tweaks.'])
})

test('refuses an Arabic text whose value would show its sign on the wrong side', () => {
  const shell = ar => ({
    'apps/ui/src/lib/locales/en.json': json({ common: { save: 'Save .po' } }),
    'apps/ui/src/lib/locales/ar.json': json({ common: { save: ar } }),
  })
  for (const turned of ['حفظ .po', 'مثل /checkout.', 'داخل ~/app', 'رقم مثل -100']) {
    withRepo(shell(turned), result => assert.match(result.errors.join(), /between U\+2066 and U\+2069/, turned))
  }
  for (const right of ['حفظ \u2066.po\u2069', 'النواة / المحتجزة', 'المنفذ 80/443', 'من 1-5']) {
    withRepo(shell(right), result => assert.doesNotMatch(result.errors.join(), /U\+2066/, right))
  }
})

test('finds Arabic in code but not in comments', () => {
  assert.deepEqual(findArabicInCode("// حفظ\nconst label = locale === 'ar' ? 'حفظ' : 'Save'").map(({ text, line }) => [text, line]), [['حفظ', 2]])
})

test('finds text a ternary picks by the language, but not a language setting', () => {
  const lines = source => findLocaleTextBranches(source).map(({ line }) => line)
  assert.deepEqual(lines("const a = 1\nconst label = locale === 'en' ? 'Plugins' : 'Add-ons'"), [2])
  assert.deepEqual(lines('const label = lang !== "ar" ? `Count ${n}` : `x`'), [1])
  assert.deepEqual(lines([
    "const next = locale === 'en' ? 'ar' : 'en'",
    "const dir = locale === 'ar' ? 'rtl' : 'ltr'",
    "const tag = locale === 'ar' ? 'ar-u-nu-latn' : 'en-US'",
    "const title = locale === 'ar' ? item.title.ar : item.title.en",
    "const label = locale === 'ar' ? t('demoPages.list.title') : t('common.save')",
    "const query = lang === 'en' || lang === 'ar' ? `?lang=${lang}` : ''",
  ].join('\n')), [])
})

test('passes a page that loads its namespace and names only keys that exist', () => {
  withRepo({
    'apps/ui/src/surfaces/demo/ListPage.tsx': "import './messages.ts'\nexport const title = (t) => [t('demoPages.list.title'), t('common.save'), t(`demoPages.tweaks.${'cache'}.label`)]\nconst TWEAKS = { cache: 'demoPages.tweaks.cache' }\n",
  }, (result) => {
    assert.deepEqual(result.errors, [])
    assert.equal(result.namespaceCount, 1)
  })
})

test('asks a counted noun for the plural forms of its language, and nothing of a neutral message', () => {
  const [plural, short] = ['zero {لا عناصر} one {عنصر} two {عنصران} few {# عناصر} many {# عنصرًا} other {# عنصر}', 'one {عنصر} other {# عنصر}']
    .map(forms => `{count, plural, ${forms}} في {folder}`)
  const list = (en, ar) => ({
    'apps/ui/src/lib/locales/demoPages/en.json': json({ list: { title: 'Items', count: en } }),
    'apps/ui/src/lib/locales/demoPages/ar.json': json({ list: { title: 'العناصر', count: ar } }),
  })
  const catalog = 'apps/ui/src/lib/locales/demoPages'
  const good = '{count, plural, one {# item} other {# items}} in {folder}'
  withRepo(list(good, plural), result => assert.deepEqual(result.errors, []))
  withRepo(list('Items in {folder}: {count}', 'العناصر في {folder}: {count}'), result => assert.deepEqual(result.errors, []))
  withRepo(list(good, short), result => assert.deepEqual(result.errors, [
    `${catalog}: ar demoPages.list.count: the plural of {count} needs the forms few, many, one, other, two, zero`,
  ]))
  for (const counted of ['{count} items in {folder}', '{count} item(s) in {folder}']) {
    withRepo(list(counted, plural), result => assert.deepEqual(result.errors, [`${catalog}: en demoPages.list.count: a counted noun without its singular`]))
  }
  withRepo(list('{count,plural, one {# item} other {# items}} in {folder}', plural), result =>
    assert.ok(result.errors.includes(`${catalog}: en demoPages.list.count: a plural that cannot be read`)))
})

test('fails an inline Arabic pair, outside the allowed endonym', () => {
  withRepo({
    'apps/ui/src/surfaces/demo/ListPage.tsx': "export const label = (locale) => (locale === 'ar' ? 'حفظ' : 'Save')\n",
    'apps/ui/src/lib/i18n.tsx': "export const NAME = 'العربية'\nexport async function loadNamespace(namespace: string) {}\n",
  }, (result) => {
    assert.deepEqual(result.errors, [
      'apps/ui/src/surfaces/demo/ListPage.tsx:1 holds Arabic text; it belongs in a catalog',
      'apps/ui/src/surfaces/demo/ListPage.tsx:1 picks text by the language; name a catalog key instead',
    ])
  })
})

test('fails a key, group or template head that no catalog holds', () => {
  withRepo({
    'apps/ui/src/surfaces/demo/ListPage.tsx': "import './messages.ts'\nt('demoPages.list.missing'); const a = 'demoPages.gone'; t(`demoPages.nothing.${x}`); t('demoPages.list')\n",
  }, (result) => {
    assert.deepEqual(result.errors, [
      'en missing static UI key "demoPages.list" (apps/ui/src/surfaces/demo/ListPage.tsx)',
      'ar missing static UI key "demoPages.list" (apps/ui/src/surfaces/demo/ListPage.tsx)',
      'en missing static UI key "demoPages.list.missing" (apps/ui/src/surfaces/demo/ListPage.tsx)',
      'ar missing static UI key "demoPages.list.missing" (apps/ui/src/surfaces/demo/ListPage.tsx)',
      'no message or group "demoPages.gone" (apps/ui/src/surfaces/demo/ListPage.tsx)',
      'no key starts with "demoPages.nothing." (apps/ui/src/surfaces/demo/ListPage.tsx)',
    ])
  })
})

test('fails a module that shows a namespace it does not load', () => {
  withRepo({
    'apps/ui/src/surfaces/demo/ListPage.tsx': "export const title = (t) => t('demoPages.list.title')\n",
  }, (result) => {
    assert.deepEqual(result.errors, ['apps/ui/src/surfaces/demo/ListPage.tsx shows demoPages messages but does not load the demoPages namespace'])
  })
})

test('fails a namespace the shell loads at boot', () => {
  withRepo({
    'apps/ui/src/main.tsx': "import './surfaces/demo/messages.ts'\n",
  }, (result) => {
    assert.deepEqual(result.errors, ['apps/ui/src/surfaces/demo/messages.ts loads the demoPages namespace at boot'])
  })
})

test('fails a namespace catalog out of parity or named as a shell group', () => {
  withRepo({
    'apps/ui/src/lib/locales/demoPages/ar.json': json({ list: { title: 'العناصر', count: '{n} عنصر' }, tweaks: { cache: { label: 'التخزين المؤقت' } } }),
    'apps/ui/src/lib/locales/common/en.json': json({ a: 'A' }),
    'apps/ui/src/lib/locales/common/ar.json': null,
  }, (result) => {
    assert.deepEqual(result.errors, [
      'apps/ui/src/lib/locales/common: the shell catalog already has a "common" group',
      'Missing namespace catalog: apps/ui/src/lib/locales/common/ar.json',
      'apps/ui/src/lib/locales/demoPages: placeholder mismatch for demoPages.list.count: en=[count] ar=[n]',
    ])
  })
})
