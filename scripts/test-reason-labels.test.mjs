// A reply names why something is missing with a code (`"reason": "nfs_server_unavailable"`). The page shows words
// for it, so every code the server can send needs them in both languages.
import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const crate = (name, ...path) => join(ROOT, 'rust/crates', name, 'src', ...path)
const catalog = (namespace, locale) =>
  JSON.parse(readFileSync(join(ROOT, 'apps/ui/src/lib/locales', namespace, `${locale}.json`), 'utf8'))
const production = file => readFileSync(file, 'utf8').split(/\n#\[cfg\(test\)\]\s*\nmod \w*tests/)[0]

function rustSources(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name)
    if (entry.isDirectory()) return entry.name === 'tests' ? [] : rustSources(path)
    return entry.name.endsWith('.rs') && entry.name !== 'tests.rs' ? [path] : []
  })
}

/** The codes written in a `reason` field, and those the `unavailable`, `unread` and `blocked` helpers put there. */
function reasonCodes(source) {
  const field = /"reason":\s*(?:(?:serde_json::)?json!\()?"([a-z0-9]+(?:[_-][a-z0-9]+)+)"/g
  const assigned = /\["reason"\]\s*=\s*(?:serde_json::)?json!\("([a-z0-9]+(?:[_-][a-z0-9]+)+)"\)/g
  const typed = /\breason:\s*Some\(\s*"([a-z0-9]+(?:[_-][a-z0-9]+)+)"/g
  const helper = /\b(?:unavailable|unread)\((?:[^()"]*,\s*)?"([a-z0-9]+(?:[_-][a-z0-9]+)+)"\)/g
  const refusal = /(?<!\.)\bblocked\(\s*"([a-z0-9]+(?:[_-][a-z0-9]+)+)"\s*\)/g
  return [field, assigned, typed, helper, refusal].flatMap(re => [...source.matchAll(re)].map(match => match[1]))
}

/** The codes of `codes` that have no words in the locale. */
function withoutWords(codes, locale) {
  const words = { ...catalog('stateLabels', locale), ...catalog('containerReasons', locale) }
  return [...new Set(codes)].filter(code => !words[code] && !words[code.replaceAll('-', '_')]).sort()
}

test('every reason code a reply carries has words in both languages', () => {
  const codes = new Set(['xpanel-agent', 'xpanel-api', 'xpanel-os']
    .flatMap(name => rustSources(crate(name)))
    // Its reasons belong to the health checks, below.
    .filter(file => !file.endsWith('server_health.rs'))
    .flatMap(file => reasonCodes(production(file))))
  assert.ok(codes.size > 40, `only ${codes.size} codes found: the pattern no longer reads the sources`)
  for (const locale of ['en', 'ar']) {
    assert.deepEqual(withoutWords(codes, locale), [], `add these to lib/locales/stateLabels/${locale}.json`)
  }
})

test('every PHP function an administrator can free says what it allows in both languages', () => {
  const names = (file, list) => [...readFileSync(file, 'utf8').split(list)[1].split(']')[0].matchAll(/["']([a-z_]+)["']/g)].map(m => m[1])
  const server = names(crate('xpanel-os', 'validate.rs'), 'PHP_EXCEPTION_FUNCTIONS: &[&str] = &[')
  assert.deepEqual(names(join(ROOT, 'apps/ui/src/lib/php-functions.ts'), 'FREEABLE_PHP_FUNCTIONS = ['), server)
  for (const locale of ['en', 'ar']) assert.deepEqual(Object.keys(catalog('phpFunctions', locale)), server)
})

test('every state and outcome a reply carries has words in both languages', () => {
  const written = /"(?:outcome|state)"(?:\]\s*=\s*(?:serde_json::)?json!\(|:\s*)"([a-z0-9_-]+)"/g
  const codes = ['xpanel-agent', 'xpanel-api', 'xpanel-os', 'xpanel-state']
    .flatMap(name => rustSources(crate(name)))
    .flatMap(file => [...production(file).matchAll(written)].map(match => match[1]))
  assert.ok(codes.length > 200, `only ${codes.length} found: the pattern no longer reads the sources`)
  for (const locale of ['en', 'ar']) {
    assert.deepEqual(withoutWords(codes, locale), [], `add these to lib/locales/stateLabels/${locale}.json`)
  }
})

test('every state of a generation has words in both languages', () => {
  const body = /pub enum GenerationStatus \{([^}]*)\}/.exec(readFileSync(crate('xpanel-state', 'lib.rs'), 'utf8'))?.[1] ?? ''
  const states = [...body.matchAll(/(?:rename = "([a-z_]+)"\)\]\s*)?\b([A-Z][A-Za-z]+),/g)].map(([, renamed, name]) => renamed ?? name.toLowerCase())
  assert.ok(states.includes('superseded') && states.includes('rolled_back'), states.join())
  for (const locale of ['en', 'ar']) assert.deepEqual(withoutWords(states, locale), [])
})

// Modules that pass their codes on in other ways: each code they can send, by the form it is written in.
const CODE = '"([a-z0-9]+(?:[_-][a-z0-9]+)+)"'
const PASSED_ON = {
  'mail_trace.rs': [CODE],
  'host_packages.rs': [`Some\\(${CODE}\\.to_owned\\(\\)\\)`, `then\\(\\|\\| ${CODE}\\.to_owned\\(\\)\\)`],
  'release_channel.rs': [`Refusal = ${CODE}`, `"reason", json!\\(${CODE}\\)`],
  'site_software.rs': [`bad\\(${CODE}\\)`, `Some\\(\\s*${CODE},?\\s*\\)`, `=> ${CODE}\\.to_owned\\(\\)`, `"reason", json!\\(${CODE}\\)`],
  'dns_host.rs': [`drift\\.push\\(${CODE}\\)`, `"result": ${CODE}`],
  'dns_cluster.rs': [`Conflict\\(${CODE}\\)`, `failed\\(m, state, ${CODE}\\)`, `=> Some\\(${CODE}\\)`, `Some\\(${CODE}\\)$`, `^ +state: ${CODE}\\.into\\(\\)`, `state\\.state = if [^{]*\\{\\s*${CODE}`, `^ +${CODE} \\|`],
  'db_tuning.rs': [`^ {12}${CODE},$`, `else \\{ ${CODE} \\}`],
}

test('every code a report passes on has words in both languages', () => {
  for (const [file, forms] of Object.entries(PASSED_ON)) {
    const source = production(crate('xpanel-agent', file))
    const codes = forms.flatMap((form) => {
      const found = [...source.matchAll(new RegExp(form, 'gm'))].map(match => match[1])
      assert.ok(found.length, `${file} no longer writes ${form}`)
      return found
    })
    for (const locale of ['en', 'ar']) assert.deepEqual(withoutWords(codes, locale), [], `${file}: add these to lib/locales/stateLabels/${locale}.json`)
  }
})

test('every reason of an account health check has words in both languages', () => {
  const literals = ['xpanel-agent', 'xpanel-api'].flatMap(name =>
    [...production(crate(name, 'account_health.rs')).matchAll(/"([a-z]+(?:_[a-z]+)+)"/g)].map(match => match[1]))
  const listed = ['mailboxes', 'php', 'services', 'certificates', 'dns'].flatMap(id => [`${id}_ok`, `${id}_problem`, `${id}_unread`])
  const reasons = [...new Set([...literals, ...listed, 'active', 'suspended', 'terminating'])].sort()
  for (const locale of ['en', 'ar']) {
    assert.deepEqual(Object.keys(catalog('xwhmAccounts', locale).accountHealth.reasons).sort(), reasons)
  }
})

test('every reason of a server health check has words in both languages', () => {
  const list = /pub const REASONS[^=]*= \[([^\]]*)\]/.exec(production(crate('xpanel-agent', 'server_health.rs')))?.[1] ?? ''
  const reasons = [...list.matchAll(/"([a-z_]+)"/g)].map(match => match[1]).sort()
  assert.ok(reasons.length > 50)
  for (const locale of ['en', 'ar']) {
    assert.deepEqual(Object.keys(catalog('monitoringLabels', locale).healthReasons).sort(), reasons)
  }
})
