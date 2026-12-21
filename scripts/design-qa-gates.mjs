#!/usr/bin/env node
import { createHash } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { injectTestScript, recordCspViolations } from '../tests/browser/csp-violations.mjs'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const TOKENS_JSON_PATH = resolve(ROOT, 'apps/ui/src/tokens/tokens.json')

const RATCHET_LIMITS = {
  notReadMax: 0,
  notObservedMax: 0,
  importantMax: 0,
  inlineStyleMax: 0,
}

const PHYSICAL_CSS_PROP = /(?:^|[{;])\s*(?:margin|padding|border)-(?:left|right)\s*:|(?:^|[{;])\s*(?:left|right)\s*:|text-align\s*:\s*(?:left|right)\b/i
const PHYSICAL_TAILWIND_CLASS = /(?:^|[\s"'`:!])-?(?:(?:ml|mr|pl|pr|left|right)-(?:[0-9]+(?:\/[0-9]+|\.[0-9]+)?|px|auto|full|\[[^\]]+\])|text-(?:left|right))\b/
// Zero-margin utilities repeat Tailwind's reset and cancel a parent's `space-y-*` gap
// (`:where()` has no specificity), so stacked boxes end up touching.
const ZERO_MARGIN_CLASS = /(?:^|[\s"'`{])(?:m|mt|mb|my)-0(?=[\s"'`}]|$)/
const INLINE_STYLE_RE = /\bstyle\s*=\s*(?:\{\{?|["'])/g
const CSS_IDENT_RE = /(?:--|\.)([a-zA-Z_-][a-zA-Z0-9_-]*)/g
const DATA_ATTR_RE = /\bdata-([a-zA-Z0-9_-]+)/g
const CLASSNAME_ATTR_RE = /\bclassName\s*=\s*(?:"([^"]*)"|'([^']*)')/g
const HEX_COLOR_RE = /(?<!&)#[0-9a-fA-F]{3,8}\b/g
const FORBIDDEN_PLACEHOLDER_RE = /(?<!\b(?:could|can|were|was|are|is|have|has|had|did|do|does|may|might|will|would|should|must)\s+)\bNot (?:read|observed)\b/gi
const NOT_READ_PLACEHOLDER_RE = /(?<!\b(?:could|can|were|was|are|is|have|has|had|did|do|does|may|might|will|would|should|must)\s+)\bNot read\b/gi
const NOT_OBSERVED_PLACEHOLDER_RE = /(?<!\b(?:could|can|were|was|are|is|have|has|had|did|do|does|may|might|will|would|should|must)\s+)\bNot observed\b/gi
const FORBIDDEN_NAMING_RE = /(?:^|[_-])(smart|legacy|hero|magic|super|classic|signature|v[0-9]+)(?:$|[_-])/i

function checkTokenKeys(obj, prefix, findings) {
  if (!obj || typeof obj !== 'object') return
  for (const [key, val] of Object.entries(obj)) {
    const path = prefix ? `${prefix}.${key}` : key
    if (FORBIDDEN_NAMING_RE.test(key)) {
      findings.metrics.namingViolations++
      findings.violations.push({ gate: 'G6', file: 'apps/ui/src/tokens/tokens.json', detail: `Forbidden token identifier: ${path}` })
    }
    if (val && typeof val === 'object' && !Array.isArray(val)) {
      checkTokenKeys(val, path, findings)
    }
  }
}

function tokenKeyToCssVar(key) {
  return `--${key
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/([a-zA-Z])([0-9]+)/g, '$1-$2')
    .toLowerCase()}`
}

function parseCssCustomPropsByBlock(cssText) {
  const blocks = new Map()
  const clean = cssText.replace(/\/\*[\s\S]*?\*\//g, '')
  let depth = 0
  let headerStart = 0
  let bodyStart = -1
  let currentSelector = ''
  for (let i = 0; i < clean.length; i++) {
    const ch = clean[i]
    if (depth === 0 && ch === ';') {
      headerStart = i + 1
    } else if (ch === '{') {
      if (depth === 0) {
        currentSelector = clean.slice(headerStart, i).trim().replace(/\s+/g, ' ')
        bodyStart = i + 1
      }
      depth++
    } else if (ch === '}') {
      depth--
      if (depth === 0 && bodyStart >= 0) {
        if (currentSelector && !currentSelector.startsWith('@')) {
          const body = clean.slice(bodyStart, i)
          let props = blocks.get(currentSelector)
          if (!props) {
            props = new Map()
            blocks.set(currentSelector, props)
          }
          for (const propMatch of body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
            props.set(propMatch[1].trim(), propMatch[2].trim().replace(/\s+/g, ' '))
          }
        }
        headerStart = i + 1
        bodyStart = -1
        currentSelector = ''
      }
    }
  }
  return blocks
}

function normalizeCssValue(val) {
  return String(val).trim().replace(/\s+/g, ' ').toLowerCase()
}

function verifyTokensCssParity(tokens, cssText, findings) {
  const blocks = parseCssCustomPropsByBlock(cssText)
  const expectedSections = [
    {
      selectorMatchers: [':root'],
      label: ':root (light)',
      entries: {
        ...(tokens.colors?.light ?? {}),
        ...(tokens.colors?.nav?.workspaceLight ?? {}),
        ...(tokens.colors?.effects?.lightShadow ? { shadow: tokens.colors.effects.lightShadow } : {}),
        ...(tokens.colors?.effects?.lightScrim ? { scrim: tokens.colors.effects.lightScrim } : {}),
      },
    },
    {
      selectorMatchers: ['html[data-theme="dark"]', '[data-theme="dark"]'],
      label: '[data-theme="dark"]',
      entries: {
        ...(tokens.colors?.dark ?? {}),
        ...(tokens.colors?.nav?.dark ?? {}),
        ...(tokens.colors?.effects?.darkShadow ? { shadow: tokens.colors.effects.darkShadow } : {}),
        ...(tokens.colors?.effects?.darkScrim ? { scrim: tokens.colors.effects.darkScrim } : {}),
      },
    },
    {
      selectorMatchers: ['html[data-surface="xwhm"]:not([data-theme="dark"])', '[data-surface="xwhm"]'],
      label: '[data-surface="xwhm"]',
      entries: {
        ...(tokens.colors?.surfaces?.xwhmLight ?? {}),
        ...(tokens.colors?.nav?.xwhmLight ?? {}),
      },
    },
    {
      selectorMatchers: ['html[data-surface="xmail"]:not([data-theme="dark"])', '[data-surface="xmail"]'],
      label: '[data-surface="xmail"]',
      entries: {
        focus: tokens.colors?.light?.focus,
        accent: tokens.colors?.light?.accent,
        accentFill: tokens.colors?.light?.accentFill,
        accentFillHover: tokens.colors?.light?.accentFillHover,
        accentSoft: tokens.colors?.light?.accentSoft,
        accentLine: tokens.colors?.light?.accentLine,
        ...(tokens.colors?.nav?.workspaceLight ?? {}),
      },
    },
    {
      selectorMatchers: ['html[data-theme="dark"][data-surface="xwhm"]', '[data-theme="dark"][data-surface="xwhm"]'],
      label: '[data-theme="dark"][data-surface="xwhm"]',
      entries: {
        ...(tokens.colors?.surfaces?.xwhmDark ?? {}),
        ...(tokens.colors?.nav?.xwhmDark ?? {}),
      },
    },
  ]

  for (const section of expectedSections) {
    const matchedSelector = section.selectorMatchers.find(sel => blocks.has(sel))
    if (!matchedSelector) {
      findings.violations.push({
        gate: 'G6',
        file: 'apps/ui/src/tokens/tokens.css',
        detail: `Missing CSS token block for ${section.label}`,
      })
      continue
    }
    const cssProps = blocks.get(matchedSelector)
    for (const [key, expectedValue] of Object.entries(section.entries)) {
      if (expectedValue === undefined) continue
      const cssVar = tokenKeyToCssVar(key)
      const actualValue = cssProps.get(cssVar)
      if (actualValue === undefined) {
        findings.violations.push({
          gate: 'G6',
          file: 'apps/ui/src/tokens/tokens.css',
          detail: `Missing CSS custom property ${cssVar} in ${section.label}`,
        })
      } else if (normalizeCssValue(actualValue) !== normalizeCssValue(expectedValue)) {
        findings.violations.push({
          gate: 'G6',
          file: 'apps/ui/src/tokens/tokens.css',
          detail: `Token parity mismatch for ${cssVar} in ${section.label}: tokens.json="${expectedValue}" vs tokens.css="${actualValue}"`,
        })
      }
    }
  }
}

function stripComments(source) {
  return source.replace(
    /`(?:\\[\s\S]|[^`\\])*`|"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'|\/\*[\s\S]*?\*\/|(?<![:\\])\/\/[^\n]*/g,
    match => (match.startsWith('/') ? '' : match),
  )
}

function walkFiles(dir, predicate) {
  if (!existsSync(dir)) return []
  const results = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'node_modules' || entry.name === 'dist' || entry.name === '.git') continue
    const full = resolve(dir, entry.name)
    if (entry.isDirectory()) results.push(...walkFiles(full, predicate))
    else if (predicate(full, entry.name)) results.push(full)
  }
  return results
}

export function scanStaticDesignCompliance(options = {}) {
  const root = options.root ? resolve(options.root) : ROOT
  const scope = options.scope ?? 'ratchet'
  const tokensPath = resolve(root, 'apps/ui/src/tokens/tokens.json')
  const tokens = JSON.parse(readFileSync(tokensPath, 'utf8'))

  const findings = {
    scope,
    gates: {},
    metrics: {
      notReadCount: 0,
      notObservedCount: 0,
      importantCount: 0,
      inlineStyleCount: 0,
      rawHexCount: 0,
      physicalCssViolations: 0,
      namingViolations: 0,
      rawSecondsConcatCount: 0,
    },
    violations: [],
  }

  const uiSrcRoot = resolve(root, 'apps/ui/src')
  const inspectFiles = walkFiles(
    uiSrcRoot,
    (_p, name) => /\.(?:ts|tsx|css)$/.test(name) && !name.endsWith('.test.ts') && !name.endsWith('.test.tsx'),
  )

  for (const file of inspectFiles) {
    const rel = relative(root, file).replaceAll('\\', '/')
    const text = readFileSync(file, 'utf8')
    const inStrictZone = rel.startsWith('apps/ui/src/')

    const base = rel.split('/').pop().replace(/\.(?:tsx|ts|css|json)$/, '')
    if (inStrictZone && FORBIDDEN_NAMING_RE.test(base)) {
      findings.metrics.namingViolations++
      findings.violations.push({ gate: 'G6', file: rel, detail: `Forbidden identifier/filename: ${base}` })
    }

    const cleanText = stripComments(text)
    const notRead = (cleanText.match(NOT_READ_PLACEHOLDER_RE) ?? []).length
    const notObs = (cleanText.match(NOT_OBSERVED_PLACEHOLDER_RE) ?? []).length
    const imp = (text.match(/!important/g) ?? []).length
    const inStyle = (cleanText.match(INLINE_STYLE_RE) ?? []).length
    const rawSec = (text.match(/\$\{[^}]+\}\s+seconds\b/g) ?? []).length
    findings.metrics.notReadCount += notRead
    findings.metrics.notObservedCount += notObs
    findings.metrics.importantCount += imp
    findings.metrics.inlineStyleCount += inStyle
    findings.metrics.rawSecondsConcatCount += rawSec

    if (inStrictZone) {
      if (notRead > 0 || notObs > 0) {
        findings.violations.push({ gate: 'G4', file: rel, detail: `Found Not read (${notRead}) / Not observed (${notObs})` })
      }
      if (rawSec > 0) {
        findings.violations.push({ gate: 'G5', file: rel, detail: `Found ${rawSec} interpolated raw seconds string(s)` })
      }
      if (imp > 0) {
        findings.violations.push({ gate: 'G6', file: rel, detail: `Found ${imp} !important declaration(s)` })
      }
      if (inStyle > 0) {
        findings.violations.push({ gate: 'G6', file: rel, detail: `Found ${inStyle} inline style attribute(s)` })
      }
      if (!rel.startsWith('apps/ui/src/tokens/')) {
        const hexMatches = text.match(HEX_COLOR_RE) ?? []
        if (hexMatches.length > 0) {
          findings.metrics.rawHexCount += hexMatches.length
          findings.violations.push({ gate: 'G6', file: rel, detail: `Raw hex colors outside tokens.json: ${hexMatches.slice(0, 5).join(', ')}` })
        }
      }
      if (rel.endsWith('.css')) {
        if (PHYSICAL_CSS_PROP.test(cleanText)) {
          findings.metrics.physicalCssViolations++
          findings.violations.push({ gate: 'G8', file: rel, detail: 'Physical directional CSS property detected' })
        }
        for (const m of cleanText.matchAll(CSS_IDENT_RE)) {
          if (FORBIDDEN_NAMING_RE.test(m[1])) {
            findings.metrics.namingViolations++
            findings.violations.push({ gate: 'G6', file: rel, detail: `Forbidden CSS identifier: ${m[1]}` })
          }
        }
      }
      if (rel.endsWith('.tsx')) {
        if (ZERO_MARGIN_CLASS.test(cleanText)) {
          findings.violations.push({ gate: 'G9', file: rel, detail: 'Zero-margin class (m-0/mt-0/mb-0/my-0) cancels the stack spacing' })
        }
        if (PHYSICAL_TAILWIND_CLASS.test(cleanText)) {
          findings.metrics.physicalCssViolations++
          findings.violations.push({ gate: 'G8', file: rel, detail: 'Physical directional Tailwind class detected' })
        }
        for (const m of cleanText.matchAll(CLASSNAME_ATTR_RE)) {
          const cls = m[1] ?? m[2] ?? ''
          for (const tok of cls.split(/\s+/).filter(Boolean)) {
            if (FORBIDDEN_NAMING_RE.test(tok)) {
              findings.metrics.namingViolations++
              findings.violations.push({ gate: 'G6', file: rel, detail: `Forbidden className identifier: ${tok}` })
            }
          }
        }
      }
      for (const m of cleanText.matchAll(DATA_ATTR_RE)) {
        if (FORBIDDEN_NAMING_RE.test(m[1])) {
          findings.metrics.namingViolations++
          findings.violations.push({ gate: 'G6', file: rel, detail: `Forbidden data-* attribute: data-${m[1]}` })
        }
      }
    }
  }

  checkTokenKeys(tokens, '', findings)

  // Gate summaries
  const semanticColorCount = Object.keys(tokens.colors.light).length
  const allowedSpaces = Object.keys(tokens.spacing).map(Number)
  const validScales =
    JSON.stringify(allowedSpaces) === JSON.stringify([4, 8, 12, 16, 24, 32, 48, 64])
    && tokens.radii.control === '8px'
    && tokens.radii.card === '12px'
    && tokens.radii.pill === '999px'
    && semanticColorCount <= 35

  if (!validScales) {
    findings.violations.push({ gate: 'G6', file: 'apps/ui/src/tokens/tokens.json', detail: 'Token scales or semantic color cap violated' })
  }

  const tokensCssPath = resolve(root, 'apps/ui/src/tokens/tokens.css')
  if (existsSync(tokensCssPath)) {
    verifyTokensCssParity(tokens, readFileSync(tokensCssPath, 'utf8'), findings)
  }

  if (scope === 'strict') {
    if (findings.metrics.notReadCount > 0 || findings.metrics.notObservedCount > 0) {
      findings.violations.push({ gate: 'G4', file: 'apps/ui/src', detail: `Repo Not read/Not observed count non-zero (${findings.metrics.notReadCount}/${findings.metrics.notObservedCount})` })
    }
    if (findings.metrics.importantCount > 0) {
      findings.violations.push({ gate: 'G6', file: 'apps/ui/src', detail: `Repo !important count non-zero (${findings.metrics.importantCount})` })
    }
    if (findings.metrics.inlineStyleCount > 0) {
      findings.violations.push({ gate: 'G6', file: 'apps/ui/src', detail: `Repo inline style= count non-zero (${findings.metrics.inlineStyleCount})` })
    }
  } else if (scope === 'ratchet') {
    if (findings.metrics.notReadCount > RATCHET_LIMITS.notReadMax) {
      findings.violations.push({ gate: 'G4', file: 'apps/ui/src', detail: `Not read exceeded ratchet (${findings.metrics.notReadCount} > ${RATCHET_LIMITS.notReadMax})` })
    }
    if (findings.metrics.notObservedCount > RATCHET_LIMITS.notObservedMax) {
      findings.violations.push({ gate: 'G4', file: 'apps/ui/src', detail: `Not observed exceeded ratchet (${findings.metrics.notObservedCount} > ${RATCHET_LIMITS.notObservedMax})` })
    }
    if (findings.metrics.importantCount > RATCHET_LIMITS.importantMax) {
      findings.violations.push({ gate: 'G6', file: 'apps/ui/src', detail: `!important exceeded ratchet (${findings.metrics.importantCount} > ${RATCHET_LIMITS.importantMax})` })
    }
    if (findings.metrics.inlineStyleCount > RATCHET_LIMITS.inlineStyleMax) {
      findings.violations.push({ gate: 'G6', file: 'apps/ui/src', detail: `style= exceeded ratchet (${findings.metrics.inlineStyleCount} > ${RATCHET_LIMITS.inlineStyleMax})` })
    }
  }

  const catalogManifestPath = resolve(root, 'rust/crates/xpanel-core/src/catalog_manifest.json')
  if (existsSync(catalogManifestPath)) {
    const manifest = JSON.parse(readFileSync(catalogManifestPath, 'utf8'))
    const parsedNav = Array.isArray(manifest.navigation) ? manifest.navigation : []
    const xwhm = parsedNav.find(s => s.surface === 'xwhm')
    const expectedOrder = ['home', 'accounts', 'domains', 'email', 'databases', 'software', 'services', 'security', 'backups', 'monitoring', 'server', 'panel']
    const actualOrder = (xwhm?.sections ?? []).map(s => s.id)
    if (JSON.stringify(actualOrder) !== JSON.stringify(expectedOrder)) {
      findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: `xWHM section order/count mismatch: ${actualOrder.join(',')}` })
    }
    let canonicalPageCount = 0
    for (const surface of parsedNav) {
      for (const sec of surface.sections) {
        if (sec.pages.length > 12) {
          findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: `${surface.surface}:${sec.id} exceeds 12 pages (${sec.pages.length})` })
        }
        for (const page of sec.pages) {
          canonicalPageCount++
          if (page.id.endsWith('-more') || page.route.endsWith('/more') || page.route.endsWith('/restore-more')) {
            findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: `Folded -more page still canonical: ${page.route}` })
          }
        }
      }
    }
    if (canonicalPageCount !== 204) {
      findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: `Expected 204 canonical pages, found ${canonicalPageCount}` })
    }
    if (!manifest.pageDispositions || typeof manifest.pageDispositions !== 'object' || Object.keys(manifest.pageDispositions).length === 0) {
      findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: 'Missing pageDispositions registry' })
    }
    const aliasCount = Array.isArray(manifest.aliases) ? manifest.aliases.length : 0
    if (aliasCount !== 18) {
      findings.violations.push({ gate: 'G1', file: 'rust/crates/xpanel-core/src/catalog_manifest.json', detail: `Expected 18 registered document aliases, found ${aliasCount}` })
    }
  }

  findings.gates = {
    G1: !findings.violations.some(v => v.gate === 'G1'),
    G2: !findings.violations.some(v => v.gate === 'G2'),
    G4: !findings.violations.some(v => v.gate === 'G4'),
    G6: !findings.violations.some(v => v.gate === 'G6'),
    G8: !findings.violations.some(v => v.gate === 'G8'),
  }
  findings.passed = findings.violations.length === 0
  return findings
}

export function classifySpacingScale(pxValues, allowed = [0, 4, 8, 12, 16, 24, 32, 48, 64]) {
  const offScale = pxValues.filter(px => !allowed.includes(Math.round(px)))
  return { valid: offScale.length === 0, offScale }
}

export function pickEffectiveTouchTarget(selfRect, labelRects = []) {
  const candidates = [selfRect, ...labelRects].filter(
    r => r && Number.isFinite(r.width) && Number.isFinite(r.height) && r.width > 0 && r.height > 0,
  )
  if (!candidates.length) return null
  const passing = candidates.find(r => r.width >= 43.5 && r.height >= 43.5)
  if (passing) return passing
  return candidates.reduce((best, r) => (Math.min(r.width, r.height) > Math.min(best.width, best.height) ? r : best))
}

export function evaluateVisualBaseline({
  baselinePath,
  screenshotBuffer,
  updateBaselines = false,
  strictG16 = true,
  pngModule,
  pixelmatchFn,
}) {
  if (!baselinePath) {
    if (updateBaselines) {
      return { passed: false, status: 'missing-baselines-dir' }
    }
    return { passed: !strictG16, status: strictG16 ? 'missing-baselines-dir' : 'skipped' }
  }
  if (updateBaselines) {
    mkdirSync(dirname(baselinePath), { recursive: true })
    writeFileSync(baselinePath, screenshotBuffer)
    return { passed: true, status: 'updated' }
  }
  if (!existsSync(baselinePath)) {
    return { passed: !strictG16, status: 'missing-baseline' }
  }
  if (!strictG16) {
    return { passed: true, status: 'skipped' }
  }
  const imgA = pngModule.sync.read(readFileSync(baselinePath))
  const imgB = pngModule.sync.read(screenshotBuffer)
  if (imgA.width !== imgB.width || imgA.height !== imgB.height) {
    return { passed: false, status: 'size-mismatch', ratio: 1 }
  }
  const diffPixels = pixelmatchFn(imgA.data, imgB.data, null, imgA.width, imgA.height, { threshold: 0.1 })
  const ratio = diffPixels / (imgA.width * imgA.height)
  return { passed: ratio < 0.001, status: ratio < 0.001 ? 'matched' : 'pixel-mismatch', ratio }
}

export function buildAuditUrl(baseUrl, route, locale, theme) {
  const url = new URL(route, baseUrl)
  url.searchParams.set('lang', locale)
  url.searchParams.set('theme', theme)
  return url.toString()
}

export function checkRouteNavigation({ expectedRoute, baseUrl, finalUrl, status }) {
  const expectedPath = new URL(expectedRoute, baseUrl).pathname
  const actualPath = new URL(finalUrl, baseUrl).pathname
  const unexpectedRedirect = actualPath !== expectedPath
  return {
    expectedPath,
    actualPath,
    unexpectedRedirect,
    ok: status === 200 && !unexpectedRedirect,
  }
}

// Error codes with which the API declares a capability unavailable on this host (host-gated
// engine, missing host precondition, agent not answering). The page shows that state; G14 lists
// these answers apart and fails only on other HTTP errors.
const DECLARED_UNAVAILABLE_CODES = new Set(['ENGINE_UNAVAILABLE', 'PRECONDITION_FAILED', 'SERVICE_UNAVAILABLE'])

export function isDeclaredUnavailable(body) {
  return Boolean(body && typeof body === 'object' && DECLARED_UNAVAILABLE_CODES.has(body.code))
}

async function authenticateContext(browser, baseUrl, credentials) {
  const authContext = await browser.newContext()
  try {
    const page = await authContext.newPage()
    const loginUrl = new URL(credentials.loginPath ?? '/login', baseUrl).toString()
    await page.goto(loginUrl, { waitUntil: 'networkidle' })
    await page.locator('#login-username').fill(credentials.username)
    await page.locator('#login-password').fill(credentials.password)
    const responsePromise = page.waitForResponse(res => {
      try {
        return new URL(res.url()).pathname === '/api/auth/login' && res.request().method() === 'POST'
      } catch {
        return false
      }
    })
    await page.locator('[data-login-form] button[type="submit"], [data-login-form] [type="submit"]').first().click()
    const loginResponse = await responsePromise
    if (loginResponse.status() !== 200) {
      throw new Error(`Authentication failed for browser design gates (status ${loginResponse.status()})`)
    }
    await page.waitForLoadState('networkidle')
    return await authContext.storageState()
  } finally {
    await authContext.close()
  }
}

export async function runBrowserGates({
  baseUrl,
  routes,
  baselinesDir,
  updateBaselines = false,
  outputDir,
  strictG16 = true,
  storageState,
  credentials,
  modeKeys,
}) {
  if (updateBaselines && !baselinesDir) {
    throw new Error('--update-baselines requires --baselines=<dir>')
  }
  process.env.PLAYWRIGHT_BROWSERS_PATH ??= resolve(ROOT, '.tools/playwright-browsers')
  const { chromium } = await import('@playwright/test')
  const { PNG } = await import('pngjs')
  const { default: pixelmatch } = await import('pixelmatch')
  const axePath = fileURLToPath(import.meta.resolve('axe-core/axe.min.js'))
  const axeSource = readFileSync(axePath, 'utf8')

  if (outputDir) mkdirSync(resolve(outputDir, 'screenshots'), { recursive: true })
  if (baselinesDir) mkdirSync(baselinesDir, { recursive: true })

  const modes = ['en', 'ar'].flatMap(locale =>
    ['light', 'dark'].flatMap(theme =>
      [
        { name: 'desktop', width: 1440, height: 900 },
        { name: 'mobile', width: 390, height: 844 },
      ].map(vp => ({ locale, theme, ...vp, key: `${vp.name}-${locale}-${theme}` })),
    ),
  ).filter(mode => !modeKeys?.length || modeKeys.includes(mode.key))

  const browser = await chromium.launch({ headless: true, executablePath: chromium.executablePath() })
  const report = { baseUrl, checkedAt: new Date().toISOString(), routes: [], failures: [] }

  try {
    let resolvedStorageState = storageState
    if (!resolvedStorageState && credentials?.username && credentials?.password) {
      resolvedStorageState = await authenticateContext(browser, baseUrl, credentials)
    }

    sweep: for (const route of routes) {
      for (const mode of modes) {
        const context = await browser.newContext({
          viewport: { width: mode.width, height: mode.height },
          colorScheme: mode.theme,
          ...(resolvedStorageState ? { storageState: resolvedStorageState } : {}),
        })
        try {
          const page = await context.newPage()
          const pageErrors = []
          const cspViolations = []
          const failedRequests = []
          const httpErrors = []
          let authMeRequests = 0

          await recordCspViolations(page, cspViolations)
          await page.addInitScript(() => {
            window.__xpanelCls = 0
            if (typeof PerformanceObserver === 'function') {
              try {
                new PerformanceObserver((list) => {
                  for (const entry of list.getEntries()) {
                    if (!entry.hadRecentInput) window.__xpanelCls += entry.value
                  }
                }).observe({ type: 'layout-shift', buffered: true })
              } catch {}
            }
          })
          const consoleEntries = []
          page.on('console', msg => {
            if (msg.type() === 'error') consoleEntries.push({ text: msg.text(), url: msg.location()?.url ?? '' })
          })
          page.on('pageerror', err => pageErrors.push(err.message))
          page.on('request', req => {
            if (new URL(req.url()).pathname === '/api/auth/me') authMeRequests++
          })
          const missingAssets = []
          const unavailableResponses = []
          const errorBodies = []
          page.on('response', res => {
            if (res.status() < 400) return
            const { pathname } = new URL(res.url())
            if (pathname.startsWith('/api/')) {
              errorBodies.push(res.json().catch(() => null).then(body => {
                if (isDeclaredUnavailable(body)) unavailableResponses.push({ status: res.status(), url: res.url(), code: body.code, message: body.message })
                else httpErrors.push(`${res.status()} ${res.url()}`)
              }))
            } else if (pathname.startsWith('/assets/')) missingAssets.push(`${res.status()} ${pathname}`)
          })
          page.on('requestfailed', req => failedRequests.push(`${req.method()} ${req.url()}`))

          const targetUrl = buildAuditUrl(baseUrl, route, mode.locale, mode.theme)
          const t0 = Date.now()
          // A page whose network never settles fails its own route; the sweep goes on.
          let response = null
          try {
            response = await page.goto(targetUrl, { waitUntil: 'networkidle' })
          } catch (error) {
            if (error?.name !== 'TimeoutError') throw error
            report.failures.push({ route, mode: mode.key, failedGates: ['networkidle'], audit: { error: 'network never went idle within 30 s', failedRequests: failedRequests.slice(0, 10) } })
            continue
          }
          const loadMs = Date.now() - t0
          await Promise.all(errorBodies)
          // The browser logs every non-2xx fetch as a console error; a declared unavailable
          // answer is the API's truthful state, already listed in unavailableResponses.
          const unavailableUrls = new Set(unavailableResponses.map(r => r.url))
          const consoleErrors = consoleEntries
            .filter(e => !(unavailableUrls.has(e.url) && e.text.startsWith('Failed to load resource')))
            .map(e => e.text)
          // A hashed bundle asset the served index.html names cannot be missing unless the build
          // was replaced under the sweep; every later result would audit a broken page, so stop.
          if (missingAssets.length) {
            report.aborted = `The UI bundle changed during the sweep at ${route} ${mode.key}; routes after it were not audited. Rebuild first, then re-run the gate.`
            report.failures.push({ route, mode: mode.key, failedGates: ['bundle'], audit: { missingAssets } })
            break sweep
          }
          await page.evaluate(() => document.fonts.ready)

          const navCheck = checkRouteNavigation({
            expectedRoute: route,
            baseUrl,
            finalUrl: page.url(),
            status: response?.status() ?? 0,
          })
          if (navCheck.unexpectedRedirect) {
            const failGates = { G14: false, ...(strictG16 ? { G16: false } : {}) }
            report.routes.push({
              route,
              mode: mode.key,
              status: response?.status() ?? 0,
              loadMs,
              authMeRequests,
              unexpectedRedirect: true,
              expectedPath: navCheck.expectedPath,
              actualPath: navCheck.actualPath,
              visualStatus: 'unexpected-redirect',
              gates: failGates,
              domAudit: null,
            })
            report.failures.push({
              route,
              mode: mode.key,
              failedGates: Object.keys(failGates),
              audit: {
                unexpectedRedirect: true,
                expectedPath: navCheck.expectedPath,
                actualPath: navCheck.actualPath,
                consoleErrors,
                pageErrors,
                cspViolations,
              },
            })
            continue
          }

          await injectTestScript(page, axeSource)
          await page.keyboard.press('Tab').catch(() => {})
          let cdpFonts = []
          try {
            const cdp = await context.newCDPSession(page)
            await cdp.send('DOM.enable')
            await cdp.send('CSS.enable')
            const doc = await cdp.send('DOM.getDocument', { depth: 1 })
            const bodyNode = await cdp.send('DOM.querySelector', { nodeId: doc.root.nodeId, selector: 'body' })
            if (bodyNode.nodeId) {
              const info = await cdp.send('CSS.getPlatformFontsForNode', { nodeId: bodyNode.nodeId })
              cdpFonts = (info.fonts ?? []).map(f => f.familyName)
            }
            await cdp.detach()
          } catch {}

          const domAudit = await page.evaluate(async ({ modeArg, cdpFontFamilies }) => {
            const bodyText = document.body.innerText ?? ''
            const hasNotRead = /\bNot (?:read|observed)\b|غير مقروء/i.test(bodyText)
            const hasNonAsciiDigits = /[\u0660-\u0669\u06F0-\u06F9]/.test(bodyText)
            const hasRawSeconds = Array.from(document.querySelectorAll('td, dd, [data-ds-metric], [data-ds-duration]'))
              .some(el => /^\d+\s+seconds$/i.test(el.textContent?.trim() ?? ''))
            const hasRawIsoTimestamp = /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\b/.test(bodyText)
            const rawRouteHeader = Array.from(document.querySelectorAll('.ds-page-head'))
              .some(h => /(?:^|\s)\/(?:whm|home|mail|domains|files|security|software|databases)\b/.test(h.textContent ?? ''))

            const html = document.documentElement
            const modeMatch = html.lang === modeArg.locale
              && html.dir === (modeArg.locale === 'ar' ? 'rtl' : 'ltr')
              && (html.dataset.theme ? html.dataset.theme === modeArg.theme : true)

            // Rounded boxes stacked one above the other keep at least 8px between them; boxes
            // attached on purpose square the corners where they meet.
            // A box scrolled out of a clipping container (a long table's 640px scroll area) is not
            // on screen where its rect says; it touches nothing.
            const clippedOut = (el, r) => {
              for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) {
                const as = getComputedStyle(a)
                if (as.overflowY === 'visible' && as.overflowX === 'visible') continue
                const ar = a.getBoundingClientRect()
                if (r.bottom > ar.bottom + 1 || r.top < ar.top - 1) return true
              }
              return false
            }
            const boxes = Array.from(document.querySelectorAll('main *')).filter(el => {
              const cs = getComputedStyle(el)
              if (cs.display === 'none' || cs.visibility === 'hidden' || cs.position === 'absolute' || cs.position === 'fixed') return false
              const r = el.getBoundingClientRect()
              if (clippedOut(el, r)) return false
              if (r.width < 48 || r.height < 32) return false
              const framed = parseFloat(cs.borderTopWidth) > 0 || parseFloat(cs.borderBottomWidth) > 0 || cs.boxShadow !== 'none'
              return framed && parseFloat(cs.borderTopLeftRadius) >= 4
            })
            const touchingBoxes = []
            for (const upper of boxes) {
              const a = upper.getBoundingClientRect()
              const ua = getComputedStyle(upper)
              if (parseFloat(ua.borderBottomLeftRadius) < 4 && parseFloat(ua.borderBottomRightRadius) < 4) continue
              for (const lower of boxes) {
                if (lower === upper || upper.contains(lower) || lower.contains(upper)) continue
                const b = lower.getBoundingClientRect()
                const gap = b.top - a.bottom
                if (gap < -1 || gap >= 7.5) continue
                if (Math.min(a.right, b.right) - Math.max(a.left, b.left) < 24) continue
                const lb = getComputedStyle(lower)
                if (parseFloat(lb.borderTopLeftRadius) < 4 && parseFloat(lb.borderTopRightRadius) < 4) continue
                const name = el => `${el.tagName.toLowerCase()}.${String(el.className).split(/\s+/).slice(0, 3).join('.')}`
                touchingBoxes.push(`${name(upper)} -> ${name(lower)} gap ${Math.round(gap * 10) / 10}px`)
              }
            }

            const h1s = Array.from(document.querySelectorAll('h1')).map(el => el.textContent?.trim() ?? '')
            const activeNav = Array.from(document.querySelectorAll('a[aria-current="page"]')).map(el => el.textContent?.trim() ?? '')
            const crumbs = Array.from(document.querySelectorAll('.ds-page-head__breadcrumbs li:last-child > span:last-child'))
              .map(el => el.textContent?.trim() ?? '')

            const isDesktop = window.innerWidth >= 1200
            const topbarHeight = document.querySelector('header[data-topbar], .ds-topbar')?.getBoundingClientRect().height ?? 0
            const theadTop = document.querySelector('table thead')?.getBoundingClientRect().top ?? 0
            const firstRowTop = document.querySelector('table tbody tr:not([hidden])')?.getBoundingClientRect().top ?? 0
            // Dashboards answer with their KPI strip (docs/DESIGN-SYSTEM.md 4.3); other templates with their table.
            const template = document.querySelector('[data-ds-template]')?.getAttribute('data-ds-template') ?? ''
            const primaryWorkspace = document.querySelector('[data-ds-wizard], [data-ds-dashboard]')
              ?? (template === 'dashboard' ? document.querySelector('main [data-ds-kpi-strip]') : null)
            const primaryTop = primaryWorkspace?.getBoundingClientRect().top ?? 0
            const emptyBulkBarVisible = Array.from(document.querySelectorAll('[data-bulk-bar]'))
              .some(bar => {
                const s = getComputedStyle(bar)
                const r = bar.getBoundingClientRect()
                const selected = document.querySelectorAll('input[type="checkbox"][data-row-select]:checked').length
                return selected === 0 && !bar.hasAttribute('hidden') && s.display !== 'none' && s.visibility !== 'hidden' && r.height > 0
              })
            const yBudgetViolation = isDesktop && (
              (topbarHeight > 68)
              || (primaryTop > 0
                ? primaryTop > 260
                : ((theadTop > 0 && theadTop > 290) || (firstRowTop > 0 && firstRowTop > 340)))
            )

            // Radix Select and Switch inside a <form> mirror their value into a native select or
            // checkbox for form submission: aria-hidden, out of the tab order, visually hidden by
            // Radix's own inline style. Nobody sees, reads or operates it, so no gate counts it.
            const isFormMirror = el => (el.tagName === 'SELECT' || el.tagName === 'INPUT')
              && el.getAttribute('aria-hidden') === 'true' && el.tabIndex === -1
            const inlineStylesOutsideCharts = Array.from(document.querySelectorAll('main [style]'))
              .filter(el => !el.closest('.ds-chart, [data-chart-bar]')
                && !isFormMirror(el)
                && !(el.closest('[role="combobox"]') && (el.getAttribute('style') ?? '').trim() === 'pointer-events: none;')
                // Radix Tabs owns these inline styles (outline on the list, animation-duration on the panel).
                && !(el.matches('[role="tablist"], [role="tabpanel"]') && /^(?:(?:outline|animation-duration):[^;]*;\s*)*$/.test((el.getAttribute('style') ?? '').trim())))
              .length
            const externalFontOrigins = performance.getEntriesByType('resource')
              .filter(e => e.initiatorType === 'css' || /\.(?:woff2?|ttf|otf)(?:\?|$)/i.test(e.name))
              .map(e => {
                try { return new URL(e.name, location.href).origin } catch { return '' }
              })
              .filter(origin => origin && origin !== location.origin)
            const computedBodyFont = getComputedStyle(document.body).fontFamily
            const arabicFontOk = modeArg.locale !== 'ar' || (
              html.dir === 'rtl'
              && /IBM Plex Sans Arabic/i.test(computedBodyFont)
              && (!cdpFontFamilies.length || cdpFontFamilies.some(f => /IBM Plex Sans Arabic/i.test(f)))
              && externalFontOrigins.length === 0
            )
            const sameOriginFontOk = externalFontOrigins.length === 0
            const allowedSpacePx = new Set([0, 4, 8, 12, 16, 24, 32, 48, 64])
            const spacingOffScale = Array.from(document.querySelectorAll('.ds-card, .ds-form, .ds-field'))
              .flatMap(el => {
                const s = getComputedStyle(el)
                return [s.paddingTop, s.paddingBottom, s.rowGap, s.columnGap]
                  .map(v => Number.parseFloat(v))
                  .filter(n => Number.isFinite(n) && n > 0 && !allowedSpacePx.has(Math.round(n)))
              })
            const badTimestampCount = Array.from(document.querySelectorAll('[data-ds-ts]'))
              .filter(el => {
                const txt = el.textContent?.trim() ?? ''
                return !txt || /Invalid Date/i.test(txt)
              }).length
            const contradictoryStateCount = document.querySelectorAll('[data-state="loading"] [data-state="ready"], [data-ds-state="loading"] [data-ds-state="ready"]').length

            const ids = Array.from(document.querySelectorAll('[id]')).map(el => el.id)
            const dupIds = ids.filter((id, i) => ids.indexOf(id) !== i)

            const headings = Array.from(document.querySelectorAll('h1,h2,h3,h4,h5,h6')).map(h => Number(h.tagName.slice(1)))
            let skippedHeading = false
            for (let i = 1; i < headings.length; i++) {
              if (headings[i] > headings[i - 1] + 1) skippedHeading = true
            }

            const unlabeledInputs = Array.from(document.querySelectorAll('input:not([type="hidden"]),select,textarea'))
              .filter(el => {
                if (isFormMirror(el)) return false
                const s = getComputedStyle(el)
                if (s.display === 'none' || s.visibility === 'hidden') return false
                const hasLabel = (el.labels?.length ?? 0) > 0 || el.hasAttribute('aria-label') || el.hasAttribute('aria-labelledby')
                return !hasLabel
              })
              .map(el => el.id || el.name || el.tagName)

            const overflowX = document.documentElement.scrollWidth > window.innerWidth + 1
            const labelRectsOf = (el) => {
              if (el.tagName !== 'INPUT' || (el.type !== 'checkbox' && el.type !== 'radio')) return []
              const seen = new Set()
              for (const lbl of Array.from(el.labels ?? [])) seen.add(lbl)
              const parentLabel = el.closest('label')
              if (parentLabel) seen.add(parentLabel)
              const rects = []
              for (const lbl of seen) {
                const ls = getComputedStyle(lbl)
                const lr = lbl.getBoundingClientRect()
                if (ls.display !== 'none' && ls.visibility === 'visible' && !lbl.closest('[hidden]') && lr.width > 0 && lr.height > 0) {
                  rects.push(lr)
                }
              }
              return rects
            }
            const smallTargets = window.innerWidth <= 500
              ? Array.from(document.querySelectorAll('button,a.ds-btn,.ds-nav-link,[role="tab"],[role="button"],summary,input:not([type="hidden"]),select'))
                .map(el => {
                  if (isFormMirror(el)) return null
                  const s = getComputedStyle(el)
                  const r = el.getBoundingClientRect()
                  const selfVisible = r.width > 0 && r.height > 0 && s.display !== 'none' && s.visibility === 'visible' && !el.closest('[hidden]')
                  const labelRects = labelRectsOf(el)
                  if (!selfVisible && labelRects.length === 0) return null
                  const candidates = [selfVisible ? r : null, ...labelRects].filter(Boolean)
                  if (candidates.some(c => c.width >= 43.5 && c.height >= 43.5)) return null
                  const best = candidates.reduce((a, b) => (Math.min(b.width, b.height) > Math.min(a.width, a.height) ? b : a))
                  return `${el.tagName}#${el.id || el.className}:${Math.round(best.width)}x${Math.round(best.height)}`
                })
                .filter(Boolean)
              : []

            const hasTablist = Boolean(document.querySelector('[role="tablist"]'))
            const maxScreens = hasTablist ? 20 : 4
            const tooTall = document.documentElement.scrollHeight > window.innerHeight * maxScreens
            const tableRows = Array.from(document.querySelectorAll('table tbody')).map(tb => tb.querySelectorAll('tr:not([hidden])').length)
            const oversizedTable = tableRows.some(count => count > 25)

            const clsScore = Number(window.__xpanelCls ?? 0)
            const hasFocusTarget = Boolean(document.activeElement && document.activeElement !== document.body)

            const axe = await window.axe.run(document, { runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] } })
            const axeSerious = axe.violations.filter(v => v.impact === 'serious' || v.impact === 'critical')

            return {
              modeMatch,
              hasNotRead,
              hasNonAsciiDigits,
              hasRawSeconds,
              hasRawIsoTimestamp,
              rawRouteHeader,
              yBudgetViolation,
              yBudget: { template, topbarHeight, theadTop, firstRowTop, primaryTop },
              emptyBulkBarVisible,
              inlineStylesOutsideCharts,
              arabicFontOk,
              sameOriginFontOk,
              spacingOffScaleCount: spacingOffScale.length,
              badTimestampCount,
              contradictoryStateCount,
              hasFocusTarget,
              clsScore,
              h1s,
              activeNav,
              crumbs,
              dupIds,
              skippedHeading,
              unlabeledInputs,
              overflowX,
              smallTargets,
              tooTall,
              oversizedTable,
              axeViolations: axeSerious.map(v => `${v.id}:${v.nodes.length}`),
              axeNodes: axeSerious.flatMap(v => v.nodes.slice(0, 3).map(n => `${v.id} ${n.target.join(' ')}: ${n.failureSummary ?? ''}`.slice(0, 300))),
              touchingBoxes: touchingBoxes.slice(0, 12),
            }
          }, { modeArg: mode, cdpFontFamilies: cdpFonts })

          const gates = {
            G1: domAudit.h1s.length === 1 && domAudit.modeMatch,
            G2: domAudit.h1s.length === 1
              && (!domAudit.activeNav.length || domAudit.activeNav.includes(domAudit.h1s[0]))
              && (!domAudit.crumbs.length || domAudit.crumbs.includes(domAudit.h1s[0])),
            G3: domAudit.h1s.length === 1 && !domAudit.rawRouteHeader && !domAudit.yBudgetViolation && !domAudit.emptyBulkBarVisible,
            G4: !domAudit.hasNotRead,
            G5: !domAudit.hasNonAsciiDigits && !domAudit.hasRawSeconds && !domAudit.hasRawIsoTimestamp,
            G6: domAudit.inlineStylesOutsideCharts === 0 && domAudit.spacingOffScaleCount === 0 && domAudit.touchingBoxes.length === 0,
            G7: !domAudit.oversizedTable && !domAudit.tooTall,
            G8: domAudit.arabicFontOk && domAudit.sameOriginFontOk && domAudit.modeMatch,
            G9: domAudit.badTimestampCount === 0,
            G10: domAudit.contradictoryStateCount === 0,
            G11: !domAudit.overflowX && domAudit.smallTargets.length === 0,
            G12: domAudit.axeViolations.length === 0 && domAudit.hasFocusTarget,
            G13: domAudit.dupIds.length === 0 && !domAudit.skippedHeading && domAudit.unlabeledInputs.length === 0,
            G14: navCheck.ok && loadMs < 1500 && consoleErrors.length === 0 && pageErrors.length === 0 && cspViolations.length === 0 && failedRequests.length === 0 && httpErrors.length === 0 && authMeRequests <= 1,
            G15: domAudit.clsScore < 0.05,
            G16: true,
          }

          const slug = route.replaceAll('/', '_').replace(/^_+/, '') || 'root'
          const fileName = `${slug}__${mode.key}.png`
          let visualResult
          // Chromium rounds text on a half-pixel row up in one full-page capture and down in the
          // next, with the page unchanged. A real difference is in every capture.
          for (let capture = 0; capture < 5; capture++) {
            const shot = baselinesDir || outputDir ? await page.screenshot({ fullPage: true }) : null
            if (outputDir) writeFileSync(resolve(outputDir, 'screenshots', fileName), shot)
            visualResult = evaluateVisualBaseline({
              baselinePath: baselinesDir ? resolve(baselinesDir, fileName) : null,
              screenshotBuffer: shot,
              updateBaselines,
              strictG16,
              pngModule: PNG,
              pixelmatchFn: pixelmatch,
            })
            if (visualResult.status !== 'pixel-mismatch') break
          }
          gates.G16 = visualResult.passed

          const failedGates = Object.entries(gates).filter(([, ok]) => !ok).map(([g]) => g)
          report.routes.push({ route, mode: mode.key, status: response?.status() ?? 0, loadMs, authMeRequests, unavailableResponses, visualStatus: visualResult.status, gates, domAudit })
          if (failedGates.length) {
            report.failures.push({ route, mode: mode.key, failedGates, audit: { ...domAudit, loadMs, authMeRequests, consoleErrors, pageErrors, cspViolations, failedRequests, httpErrors, unavailableResponses } })
          }
        } finally {
          await context.close()
        }
      }
    }
  } finally {
    await browser.close()
  }

  report.passed = report.failures.length === 0
  if (outputDir) {
    const outPath = resolve(outputDir, 'report.json')
    writeFileSync(outPath, `${JSON.stringify(report, null, 2)}\n`)
    const digest = createHash('sha256').update(readFileSync(outPath)).digest('hex')
    writeFileSync(resolve(outputDir, 'report.sha256'), `${digest}  report.json\n`)
  }
  return report
}

async function main() {
  const args = process.argv.slice(2)
  const flag = name => args.find(a => a.startsWith(`--${name}=`))?.slice(name.length + 3)

  if (args.includes('--static')) {
    const scope = flag('scope') ?? 'design-system'
    const result = scanStaticDesignCompliance({ scope })
    console.log(JSON.stringify(result, null, 2))
    if (!result.passed) process.exitCode = 1
    return
  }

  if (args.includes('--browser')) {
    const explicitUrl = flag('url')
    const routesRaw = flag('routes') ?? '/home,/whm'
    const routes = routesRaw.split(',').map(s => s.trim()).filter(Boolean)
    const baselinesDir = flag('baselines')
    const outputDir = flag('output')
    const storageState = flag('storage-state')
    const loginPath = flag('login-path')
    const envUser = process.env.XPANEL_AUDIT_USER
    const envPass = process.env.XPANEL_AUDIT_PASS
    const credentials = !storageState && envUser && envPass
      ? { username: envUser, password: envPass, ...(loginPath ? { loginPath } : {}) }
      : undefined
    const updateBaselines = args.includes('--update-baselines')
    const strictG16 = !args.includes('--no-strict-g16')
    // A targeted re-run may name a subset of the eight modes, e.g. --modes=desktop-en-light.
    const modeKeys = flag('modes')?.split(',').map(s => s.trim()).filter(Boolean)

    if (explicitUrl) {
      const result = await runBrowserGates({
        baseUrl: explicitUrl,
        routes,
        baselinesDir,
        updateBaselines,
        outputDir,
        strictG16,
        storageState,
        credentials,
        modeKeys,
      })
      console.log(JSON.stringify({ passed: result.passed, ...(result.aborted ? { aborted: result.aborted } : {}), failureCount: result.failures.length, failures: result.failures }, null, 2))
      if (!result.passed) process.exitCode = 1
      return
    }

    const { createBrowserFixture } = await import('../tests/browser/fixture.mjs')
    const fixture = await createBrowserFixture({ rootForcePasswordChange: false })
    try {
      const unauthRoutes = routes.filter(r => r === '/login' || r.startsWith('/login/'))
      const xwhmRoutes = routes.filter(r => r === '/whm' || r.startsWith('/whm/'))
      const xmailRoutes = routes.filter(r => r === '/mail' || r.startsWith('/mail/'))
      const xpanelRoutes = routes.filter(r => !unauthRoutes.includes(r) && !xwhmRoutes.includes(r) && !xmailRoutes.includes(r))
      const batches = [
        ...(unauthRoutes.length ? [{ baseUrl: fixture.baseUrl, routes: unauthRoutes, credentials: undefined, unauthenticated: true }] : []),
        ...(xpanelRoutes.length ? [{ baseUrl: fixture.baseUrl, routes: xpanelRoutes, credentials: { username: 'browserowner', password: fixture.ownerPassword } }] : []),
        ...(xwhmRoutes.length ? [{ baseUrl: fixture.whmBaseUrl, routes: xwhmRoutes, credentials: { username: 'root', password: fixture.rootPassword } }] : []),
        ...(xmailRoutes.length ? [{ baseUrl: fixture.mailBaseUrl, routes: xmailRoutes, credentials: { username: 'owner@browserowner.test', password: fixture.ownerPassword } }] : []),
      ]
      const merged = { passed: true, routes: [], failures: [] }
      for (const batch of batches) {
        const res = await runBrowserGates({
          baseUrl: batch.baseUrl,
          routes: batch.routes,
          baselinesDir,
          updateBaselines,
          outputDir,
          strictG16,
          storageState: batch.unauthenticated ? undefined : storageState,
          credentials: batch.unauthenticated ? undefined : (credentials ?? batch.credentials),
          modeKeys,
        })
        merged.routes.push(...res.routes)
        merged.failures.push(...res.failures)
        if (!res.passed) merged.passed = false
        if (res.aborted) {
          merged.aborted = res.aborted
          break
        }
      }
      console.log(JSON.stringify({ passed: merged.passed, ...(merged.aborted ? { aborted: merged.aborted } : {}), failureCount: merged.failures.length, failures: merged.failures }, null, 2))
      if (!merged.passed) process.exitCode = 1
      return
    } finally {
      await fixture.close()
    }
  }

  console.error('Usage: node scripts/design-qa-gates.mjs --static [--scope=design-system|ratchet|strict] | --browser [--url=...] --routes=... [--modes=desktop-en-light,...]')
  process.exit(2)
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main()
}
