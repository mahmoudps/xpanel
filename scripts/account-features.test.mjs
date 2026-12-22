import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { test } from 'node:test'

const crates = new URL('../rust/crates/', import.meta.url)
const read = path => readFileSync(new URL(path, crates), 'utf8')
const features = JSON.parse(read('xpanel-core/src/account_features.json'))
const catalogs = new URL('../apps/ui/src/lib/locales/xwhmAccounts/', import.meta.url)
const labels = Object.fromEntries(['en', 'ar'].map(locale =>
  [locale, JSON.parse(readFileSync(new URL(`${locale}.json`, catalogs), 'utf8')).features.items]))
const manifest = JSON.parse(read('xpanel-core/src/catalog_manifest.json'))

test('every selectable feature is enforced and every checked feature is selectable', () => {
  const keys = new Set(features.map(f => f.key))
  assert.equal(keys.size, features.length)
  const checked = new Set()
  const collect = text => {
    for (const [, id] of text.matchAll(/"([a-z0-9._-]+)"/g)) checked.add(id)
  }
  // Inspect the actual calls, including the account, DNS and mailbox authorization helpers.
  const calls = /\b(?:assert_account_features|assert_domain_access|resolve_scoped_account_for_body|assert_database_item_access|assert_service_user_access|assert_mail_panel_caller|authorize_dns_zone_access|authorize_mailbox|require_mailbox|mailx_owner)\(([^;]{0,600}?)\)\s*\.await/g
  for (const file of readdirSync(new URL('xpanel-api/src/', crates), { recursive: true })) {
    if (!file.endsWith('.rs')) continue
    const source = read('xpanel-api/src/' + file)
    for (const [, args] of source.matchAll(calls)) {
      for (const [, ids] of args.matchAll(/&\[([^\]]*)\]/g)) collect(ids)
    }
  }

  // Some guards take their ids from the selected operation, client, or host capability.
  const routes = read('xpanel-api/src/routes/xpanel.rs')
  for (const [, ids] of routes.matchAll(/const \w+_TOOLS: &\[&str\] = &\[([^\]]*)\]/g)) collect(ids)
  collect(routes.match(/fn web_directive_tools\([^]*?\n\}/)[0].match(/=> "[^"]+"|Ok\(\[.+/g).join(' '))
  collect(routes.match(/fn validate_ssl_kind\([^]*?\n\}/)[0].match(/Ok\("[^"]+"\)/g).join(' '))
  collect(routes.match(/\bweb_client_(?:view|sign_on)\(&state[^\n]+\.await/g).join(' '))
  collect(routes.match(/let mut features = vec!\[[^;]+;/g).join(' '))
  collect(read('xpanel-api/src/lib.rs').match(/fn service_user_allowed\([^]*?\n\}/)[0])
  collect(read('xpanel-api/src/account_git.rs').match(/const FEATURE: &str = [^;]+;/)[0])
  collect(read('xpanel-agent/src/account_runtime.rs').match(/const \w+_FEATURE: &str = [^;]+;/g).join(' '))
  collect(read('xpanel-os/src/web_stats.rs').match(/fn feature_of\([^]*?\n\}/)[0].match(/=> "[^"]+"/g).join(' '))
  assert.deepEqual([...keys].sort(), [...checked].sort())
})

test('tool keys and page gates resolve to known ids on the account surface', () => {
  const keys = new Set(features.map(f => f.key))
  const pages = manifest.navigation.find(s => s.surface === 'xpanel').sections.flatMap(s => s.pages.map(p => p.id))
  for (const tool of manifest.tools.filter(t => t.surface === 'xpanel' && t.featureKey !== null)) {
    assert.ok(keys.has(tool.featureKey), tool.id)
  }
  for (const feature of features) {
    assert.match(feature.key, /^[a-z0-9-]+$/)
    for (const locale of ['en', 'ar']) assert.ok(labels[locale][feature.key]?.trim(), `${locale} ${feature.key}`)
    for (const page of feature.pages ?? []) assert.ok(pages.includes(page), page)
    assert.equal(new Set(feature.cpanel).size, feature.cpanel?.length ?? 0)
  }
  for (const locale of ['en', 'ar']) assert.deepEqual(Object.keys(labels[locale]).sort(), [...keys].sort())
})
