#!/usr/bin/env node
// Locale catalog validator for the UI catalogs and scripts/install-command/{en,ar}.json. The UI has the shell
// catalog, apps/ui/src/lib/locales/{en,ar}.json, and one namespace catalog per folder,
// apps/ui/src/lib/locales/<namespace>/{en,ar}.json, whose keys read `<namespace>.<key>`.
//
//   node scripts/i18n-catalog.mjs check   verify EN/AR key parity, non-empty strings, ASCII 0-9 digits and
//                                         placeholder parity of every catalog; that a counted noun has the plural
//                                         forms of its language; that every key the UI names
//                                         exists; that a module naming a namespace's key loads that namespace;
//                                         that the shell loads no namespace at boot; and that no UI code holds
//                                         Arabic text outside the catalogs.
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { replacePlurals } from '../apps/ui/src/lib/plural-messages.ts'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
export const UI_LOCALES_DIR = join(ROOT, 'apps/ui/src/lib/locales')
export const UI_SOURCE_DIR = join(ROOT, 'apps/ui/src')

// Catalog pairs outside the SPA, checked the same way: the install command page.
const OTHER_CATALOG_DIRS = ['scripts/install-command', 'scripts/site']
const NON_ASCII_DIGIT_RE = /[\u0660-\u0669\u06F0-\u06F9]/
const PLACEHOLDER_RE = /\{([a-zA-Z0-9_]+)\}/g
// A count before an English plural, `{count} plans` or `{count} plan(s)`: one of them reads "1 plans".
const COUNTED_PLURAL_RE = /\{(?:n|count|\w*Count)\}(?: [a-z]+)*? [a-z]+(?:s|\(s\))(?![a-z])/i
const ARABIC_RUN_RE = /[\u0600-\u06FF\u0750-\u077F\u08A0-\u08FF\uFB50-\uFDFF\uFE70-\uFEFF]+/g
// The only Arabic UI code may hold: the locale registry's endonym, and the letters tool search folds together.
const ARABIC_IN_CODE_ALLOWED = {
  'apps/ui/src/lib/i18n.tsx': ['\u0627\u0644\u0639\u0631\u0628\u064A\u0629'],
  'apps/ui/src/lib/tool-search.ts': ['\u0671', '\u0627', '\u0649', '\u064A', '\u0629', '\u0647'],
}
const UI_ENTRY = 'apps/ui/src/main.tsx'

function stripComments(source) {
  return source.replace(
    /`(?:\\[\s\S]|[^`\\])*`|"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'|\/\*[\s\S]*?\*\/|(?<![:\\])\/\/[^\n]*/g,
    match => (match.startsWith('/') ? '' : match),
  )
}

export function flattenLocaleMessages(tree, prefix = '', out = {}) {
  if (!tree || typeof tree !== 'object' || Array.isArray(tree)) {
    throw new Error(`Invalid locale object at "${prefix || '<root>'}"`)
  }
  for (const [key, value] of Object.entries(tree)) {
    const fullKey = prefix ? `${prefix}.${key}` : key
    if (value !== null && typeof value === 'object' && !Array.isArray(value)) {
      flattenLocaleMessages(value, fullKey, out)
    } else {
      out[fullKey] = value
    }
  }
  return out
}

/** Keys passed as written to `t(key)`, `translate(locale, key)` or `lookupMessage(locale, key)`. */
export function extractStaticTranslationKeys(source) {
  const clean = stripComments(source)
  const keys = new Set()
  const callRe = /(?:^|[^.\w$])(?:t\(|(?:translate|lookupMessage)\(\s*[\w$.]+\s*,)\s*(?:"([a-zA-Z0-9_.-]+)"|'([a-zA-Z0-9_.-]+)'|`([a-zA-Z0-9_.-]+)`)/g
  for (const match of clean.matchAll(callRe)) {
    const key = match[1] ?? match[2] ?? match[3]
    if (key) keys.add(key)
  }
  return keys
}

/**
 * Every string that names a key of a namespace: a whole literal `'<namespace>.<key>'`, or the head of a template,
 * `` `<namespace>.group.${id}` ``, which some key must start with.
 */
export function extractNamespaceKeyReferences(source, namespaces) {
  const clean = stripComments(source)
  const keys = new Set()
  const prefixes = new Set()
  for (const match of clean.matchAll(/(["'`])([a-zA-Z][a-zA-Z0-9]*)\.([a-zA-Z0-9_.-]*)(\$\{|\1)/g)) {
    const [, quote, namespace, rest, end] = match
    if (!namespaces.has(namespace)) continue
    if (end === '${') {
      if (quote === '`') prefixes.add(`${namespace}.${rest}`)
    } else if (rest && !rest.endsWith('.')) {
      keys.add(`${namespace}.${rest}`)
    }
  }
  return { keys, prefixes }
}

/** Arabic text in UI code, comments aside: each run with its line. */
export function findArabicInCode(source) {
  const clean = stripComments(source)
  const found = []
  for (const match of clean.matchAll(ARABIC_RUN_RE)) {
    found.push({ text: match[0], line: clean.slice(0, match.index).split('\n').length })
  }
  return found
}

// A ternary on a language code (`locale === 'ar' ? … : …`) whose branch is a string literal. A branch that is a
// language code, a direction or a language tag picks a setting; any other literal is a text pair. A comparison
// inside `||` or `&&` tests something else (`lang === 'en' || lang === 'ar'`).
const LOCALE_BRANCH_RE = /(?<![\w$.?]|[|&]\s*)[\w$.?]+\s*[!=]==?\s*['"](?:ar|en)['"]\s*\?\s*(['"`])((?:\\.|(?!\1)[^\\])*)\1\s*:\s*(['"`])((?:\\.|(?!\3)[^\\])*)\3/g
const LOCALE_SETTING_RE = /^(?:ar|en|rtl|ltr|[a-z]{2}(?:-[A-Za-z0-9]+)+)$/

/** String literals a ternary on the language picks between, where they are words rather than settings. */
export function findLocaleTextBranches(source) {
  const clean = stripComments(source)
  const found = []
  for (const match of clean.matchAll(LOCALE_BRANCH_RE)) {
    if (LOCALE_SETTING_RE.test(match[2]) && LOCALE_SETTING_RE.test(match[4])) continue
    found.push({ text: match[0], line: clean.slice(0, match.index).split('\n').length })
  }
  return found
}

/** The modules a module imports with a static `import` or `export ... from`, resolved; `import()` is not one. */
function staticImports(file, source) {
  const out = []
  const clean = stripComments(source)
  for (const match of clean.matchAll(/^\s*(?:import|export)\s+(?:[^'"`;]*?\sfrom\s+)?['"](\.{1,2}\/[^'"]+)['"]/gm)) {
    const target = resolve(dirname(file), match[1])
    const found = [target, `${target}.ts`, `${target}.tsx`, join(target, 'index.ts')].find(path => existsSync(path) && !path.endsWith('/'))
    if (found && !found.endsWith('.json') && !found.endsWith('.css')) out.push(found)
  }
  return out
}

function loadedNamespaces(source) {
  return new Set([...stripComments(source).matchAll(/loadNamespace\(\s*['"]([a-zA-Z0-9]+)['"]\s*\)/g)].map(m => m[1]))
}

function collectUiSourceFiles(dir) {
  if (!existsSync(dir)) return []
  const files = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'dist' || entry.name === 'locales' || entry.name.startsWith('.')) {
      continue
    }
    const full = join(dir, entry.name)
    if (entry.isDirectory()) {
      files.push(...collectUiSourceFiles(full))
    } else if (/\.(?:ts|tsx)$/.test(entry.name) && !/\.(?:test|spec)\.tsx?$|\.d\.ts$/.test(entry.name)) {
      files.push(full)
    }
  }
  return files.sort()
}

/** A message with each plural as its value's placeholder and what the `other` form says beside the number. */
function withoutPlurals(text) {
  return replacePlurals(String(text), (name, forms) => `{${name}}${forms.get('other')}`)
}

function extractPlaceholders(text) {
  return [...withoutPlurals(text).matchAll(PLACEHOLDER_RE)].map(m => m[1]).sort()
}

/** What is wrong with the plurals of one message. */
function pluralErrors(locale, text) {
  const errors = []
  const needed = new Intl.PluralRules(locale).resolvedOptions().pluralCategories.toSorted().join(', ')
  replacePlurals(text, (name, forms) => {
    if ([...forms.keys()].sort().join(', ') !== needed) errors.push(`the plural of {${name}} needs the forms ${needed}`)
    return ''
  })
  const plain = withoutPlurals(text)
  if (/\{\w+\s*,/.test(plain)) errors.push('a plural that cannot be read')
  if (locale === 'en' && COUNTED_PLURAL_RE.test(plain)) errors.push('a counted noun without its singular')
  return errors
}

// `.po`, `/home`, `~/x`, `@name` and `-100` show their sign on the wrong side of an Arabic text.
const TURNED_VALUE_RE = /(?<![\w/~.@#%*:>\-}\u200e])(?:[/~.@]|-(?=\d))[A-Za-z0-9{/]/
const ISOLATED_RE = /\u2066[^\u2069]*\u2069/g

/** EN/AR key parity, non-empty strings, ASCII 0-9 digits, isolated values and placeholder parity of one catalog pair. */
export function checkCatalogPair(enFlat, arFlat) {
  const errors = []
  const enKeys = Object.keys(enFlat)
  const arKeys = Object.keys(arFlat)

  for (const key of enKeys) {
    if (!Object.hasOwn(arFlat, key)) {
      errors.push(`ar missing key: ${key}`)
    }
  }
  for (const key of arKeys) {
    if (!Object.hasOwn(enFlat, key)) {
      errors.push(`en missing key (extra in ar): ${key}`)
    }
  }

  for (const [locale, flat] of [['en', enFlat], ['ar', arFlat]]) {
    for (const [key, value] of Object.entries(flat)) {
      if (typeof value !== 'string' || value.trim().length === 0) {
        errors.push(`${locale} empty or non-string value for key: ${key}`)
        continue
      }
      if (NON_ASCII_DIGIT_RE.test(value)) {
        errors.push(`${locale} contains non-ASCII digits (must use ASCII 0-9): ${key}`)
      }
      if (locale === 'ar' && /[\u0600-\u06ff]/.test(value) && TURNED_VALUE_RE.test(value.replace(ISOLATED_RE, ' '))) {
        errors.push(`ar ${key}: put the value that starts with a sign between U+2066 and U+2069`)
      }
      errors.push(...pluralErrors(locale, value).map(error => `${locale} ${key}: ${error}`))
    }
  }

  for (const key of enKeys) {
    if (!Object.hasOwn(arFlat, key)) continue
    const enVal = enFlat[key]
    const arVal = arFlat[key]
    if (typeof enVal !== 'string' || typeof arVal !== 'string') continue
    const enVars = extractPlaceholders(enVal)
    const arVars = extractPlaceholders(arVal)
    if (JSON.stringify(enVars) !== JSON.stringify(arVars)) {
      errors.push(`placeholder mismatch for ${key}: en=[${enVars.join(',')}] ar=[${arVars.join(',')}]`)
    }
  }
  return errors
}

export function checkI18nCatalog(root = ROOT) {
  const localesDir = join(root, 'apps/ui/src/lib/locales')
  const uiSrcDir = join(root, 'apps/ui/src')
  const enPath = join(localesDir, 'en.json')
  const arPath = join(localesDir, 'ar.json')

  const errors = []
  if (!existsSync(enPath)) {
    return { passed: false, errors: [`Missing English locale catalog: ${relative(root, enPath)}`] }
  }
  if (!existsSync(arPath)) {
    return { passed: false, errors: [`Missing Arabic locale catalog: ${relative(root, arPath)}`] }
  }

  const enTree = JSON.parse(readFileSync(enPath, 'utf8'))
  const enFlat = flattenLocaleMessages(enTree)
  const arFlat = flattenLocaleMessages(JSON.parse(readFileSync(arPath, 'utf8')))
  errors.push(...checkCatalogPair(enFlat, arFlat))

  // Namespace catalogs: each is checked as a pair, and its keys join the shell's under `<namespace>.`.
  const namespaces = new Set()
  for (const entry of readdirSync(localesDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue
    const namespace = entry.name
    const dir = join(localesDir, namespace)
    const rel = relative(root, dir).replaceAll('\\', '/')
    if (!/^[a-z][a-zA-Z0-9]*$/.test(namespace)) errors.push(`${rel}: a namespace is named in camelCase`)
    if (Object.hasOwn(enTree, namespace)) errors.push(`${rel}: the shell catalog already has a "${namespace}" group`)
    const paths = ['en', 'ar'].map(locale => join(dir, `${locale}.json`))
    const missing = paths.filter(path => !existsSync(path))
    if (missing.length > 0) {
      errors.push(...missing.map(path => `Missing namespace catalog: ${relative(root, path)}`))
      continue
    }
    const [nsEn, nsAr] = paths.map(path => flattenLocaleMessages(JSON.parse(readFileSync(path, 'utf8')), namespace))
    errors.push(...checkCatalogPair(nsEn, nsAr).map(error => `${rel}: ${error}`))
    Object.assign(enFlat, nsEn)
    Object.assign(arFlat, nsAr)
    namespaces.add(namespace)
  }

  for (const dir of OTHER_CATALOG_DIRS) {
    const read = (locale) => flattenLocaleMessages(JSON.parse(readFileSync(join(root, dir, `${locale}.json`), 'utf8')))
    errors.push(...checkCatalogPair(read('en'), read('ar')).map((error) => `${dir}: ${error}`))
  }

  const files = collectUiSourceFiles(uiSrcDir)
  const sources = new Map(files.map(file => [file, readFileSync(file, 'utf8')]))
  const usedKeys = new Map()
  const namedKeys = new Map()
  const usedPrefixes = new Map()
  const note = (map, key, rel) => {
    if (!map.has(key)) map.set(key, [])
    map.get(key).push(rel)
  }
  for (const [file, source] of sources) {
    const rel = relative(root, file).replaceAll('\\', '/')
    const references = extractNamespaceKeyReferences(source, namespaces)
    for (const key of extractStaticTranslationKeys(source)) note(usedKeys, key, rel)
    for (const key of references.keys) note(namedKeys, key, rel)
    for (const prefix of references.prefixes) note(usedPrefixes, prefix, rel)

    // A module that names a namespace's key loads that namespace, itself or through a module it imports.
    const named = new Set([...references.keys, ...references.prefixes].map(key => key.slice(0, key.indexOf('.'))))
    for (const key of extractStaticTranslationKeys(source)) {
      const namespace = key.slice(0, key.indexOf('.'))
      if (namespaces.has(namespace)) named.add(namespace)
    }
    if (named.size > 0) {
      const loaded = loadedNamespaces(source)
      for (const imported of staticImports(file, source)) {
        for (const namespace of loadedNamespaces(sources.get(imported) ?? readFileSync(imported, 'utf8'))) loaded.add(namespace)
      }
      for (const namespace of named) {
        if (!loaded.has(namespace)) errors.push(`${rel} shows ${namespace} messages but does not load the ${namespace} namespace`)
      }
    }

    const allowed = ARABIC_IN_CODE_ALLOWED[rel] ?? []
    for (const { text, line } of findArabicInCode(source)) {
      if (!allowed.includes(text)) errors.push(`${rel}:${line} holds Arabic text; it belongs in a catalog`)
    }
    for (const { line } of findLocaleTextBranches(source)) {
      errors.push(`${rel}:${line} picks text by the language; name a catalog key instead`)
    }
  }

  for (const [key, files] of [...usedKeys.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    if (!Object.hasOwn(enFlat, key)) {
      errors.push(`en missing static UI key ${JSON.stringify(key)} (${[...new Set(files)].join(', ')})`)
    }
    if (!Object.hasOwn(arFlat, key)) {
      errors.push(`ar missing static UI key ${JSON.stringify(key)} (${[...new Set(files)].join(', ')})`)
    }
  }
  // A bare literal names a message, or a group that the code completes (`${TWEAKS[id]}.label`).
  const enKeyList = Object.keys(enFlat)
  for (const [key, files] of [...namedKeys.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    if (usedKeys.has(key) || (Object.hasOwn(enFlat, key) && Object.hasOwn(arFlat, key))) continue
    if (!enKeyList.some(other => other.startsWith(`${key}.`))) {
      errors.push(`no message or group ${JSON.stringify(key)} (${[...new Set(files)].join(', ')})`)
    }
  }
  for (const [prefix, files] of [...usedPrefixes.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    if (!enKeyList.some(key => key.startsWith(prefix))) {
      errors.push(`no key starts with ${JSON.stringify(prefix)} (${[...new Set(files)].join(', ')})`)
    }
  }

  // The shell's static imports load no namespace: one would hold up every first paint for a page's text.
  const entry = join(root, UI_ENTRY)
  if (existsSync(entry)) {
    const seen = new Set([entry])
    const queue = [entry]
    while (queue.length > 0) {
      const file = queue.shift()
      const source = sources.get(file) ?? readFileSync(file, 'utf8')
      for (const namespace of loadedNamespaces(source)) {
        errors.push(`${relative(root, file).replaceAll('\\', '/')} loads the ${namespace} namespace at boot`)
      }
      for (const imported of staticImports(file, source)) {
        if (!seen.has(imported)) {
          seen.add(imported)
          queue.push(imported)
        }
      }
    }
  }

  return {
    passed: errors.length === 0,
    namespaceCount: namespaces.size,
    enKeyCount: Object.keys(enFlat).length,
    arKeyCount: Object.keys(arFlat).length,
    usedKeyCount: usedKeys.size,
    errors,
  }
}

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const command = process.argv[2]
  if (command === 'check') {
    const result = checkI18nCatalog(ROOT)
    for (const error of result.errors) {
      console.error(error)
    }
    console.log(JSON.stringify({
      passed: result.passed,
      namespaceCount: result.namespaceCount,
      enKeyCount: result.enKeyCount,
      arKeyCount: result.arKeyCount,
      usedKeyCount: result.usedKeyCount,
      errorCount: result.errors.length,
    }))
    process.exitCode = result.passed ? 0 : 1
  } else {
    console.error('usage: node scripts/i18n-catalog.mjs check')
    process.exitCode = 2
  }
}
