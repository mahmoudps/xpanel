#!/usr/bin/env node
// Locale catalog validator for apps/ui/src/lib/locales/{en,ar}.json and scripts/install-command/{en,ar}.json.
//
//   node scripts/i18n-catalog.mjs check   verify EN/AR key parity, non-empty Arabic strings,
//                                         ASCII 0-9 digits, placeholder parity, and UI key usage.
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
export const UI_LOCALES_DIR = join(ROOT, 'apps/ui/src/lib/locales')
export const UI_SOURCE_DIR = join(ROOT, 'apps/ui/src')

// Catalog pairs outside the SPA, checked the same way: the install command page.
const OTHER_CATALOG_DIRS = ['scripts/install-command']
const NON_ASCII_DIGIT_RE = /[\u0660-\u0669\u06F0-\u06F9]/
const PLACEHOLDER_RE = /\{([a-zA-Z0-9_]+)\}/g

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

export function extractStaticTranslationKeys(source) {
  const clean = stripComments(source)
  const keys = new Set()
  const callRe = /(?:^|[^.\w$])t\(\s*(?:"([a-zA-Z0-9_.-]+)"|'([a-zA-Z0-9_.-]+)'|`([a-zA-Z0-9_.-]+)`)/g
  for (const match of clean.matchAll(callRe)) {
    const key = match[1] ?? match[2] ?? match[3]
    if (key) keys.add(key)
  }
  return keys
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

function extractPlaceholders(text) {
  return [...String(text).matchAll(PLACEHOLDER_RE)].map(m => m[1]).sort()
}

/** EN/AR key parity, non-empty strings, ASCII 0-9 digits and placeholder parity of one catalog pair. */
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

  const enFlat = flattenLocaleMessages(JSON.parse(readFileSync(enPath, 'utf8')))
  const arFlat = flattenLocaleMessages(JSON.parse(readFileSync(arPath, 'utf8')))
  const enKeys = Object.keys(enFlat)
  const arKeys = Object.keys(arFlat)
  errors.push(...checkCatalogPair(enFlat, arFlat))
  for (const dir of OTHER_CATALOG_DIRS) {
    const read = (locale) => flattenLocaleMessages(JSON.parse(readFileSync(join(root, dir, `${locale}.json`), 'utf8')))
    errors.push(...checkCatalogPair(read('en'), read('ar')).map((error) => `${dir}: ${error}`))
  }

  const usedKeys = new Map()
  for (const file of collectUiSourceFiles(uiSrcDir)) {
    const rel = relative(root, file).replaceAll('\\', '/')
    const source = readFileSync(file, 'utf8')
    for (const key of extractStaticTranslationKeys(source)) {
      if (!usedKeys.has(key)) usedKeys.set(key, [])
      usedKeys.get(key).push(rel)
    }
  }

  for (const [key, files] of [...usedKeys.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    if (!Object.hasOwn(enFlat, key)) {
      errors.push(`en missing static UI key ${JSON.stringify(key)} (${files.join(', ')})`)
    }
    if (!Object.hasOwn(arFlat, key)) {
      errors.push(`ar missing static UI key ${JSON.stringify(key)} (${files.join(', ')})`)
    }
  }

  return {
    passed: errors.length === 0,
    enKeyCount: enKeys.length,
    arKeyCount: arKeys.length,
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
