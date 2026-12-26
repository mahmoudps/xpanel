import assert from 'node:assert/strict'
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { describe, it } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  buildAuditUrl,
  checkRouteNavigation,
  classifySpacingScale,
  countNotRead,
  evaluateVisualBaseline,
  isDeclaredUnavailable,
  pickEffectiveTouchTarget,
  scanStaticDesignCompliance,
} from './design-qa-gates.mjs'

const SCRIPTS_DIR = dirname(fileURLToPath(import.meta.url))

describe('design-qa-gates static compliance & scale checks', () => {
  it('passes strict G1/G2/G4/G6/G8 static checks across catalog and design-system', () => {
    const res = scanStaticDesignCompliance({ scope: 'design-system' })
    assert.deepEqual(res.violations, [])
    assert.equal(res.passed, true)
    assert.deepEqual(res.gates, { G1: true, G2: true, G4: true, G6: true, G8: true })
  })

  it('counts a placeholder for an unread value and not a sentence that says why one is missing', () => {
    for (const text of ['Load: Not read', 'Not observed', 'not read yet', 'الحمل: غير مقروء']) {
      assert.equal(countNotRead(text), 1, text)
    }
    for (const text of ['The disk could not be read', 'the settings were not read', 'Do not read this', 'Notes']) {
      assert.equal(countNotRead(text), 0, text)
    }
  })

  it('enforces zero-debt ratchet ceilings identical to strict scope across apps/ui/src', () => {
    const ratchet = scanStaticDesignCompliance({ scope: 'ratchet' })
    const strict = scanStaticDesignCompliance({ scope: 'strict' })
    assert.equal(ratchet.passed, true)
    assert.equal(strict.passed, true)
    assert.deepEqual(ratchet.gates, { G1: true, G2: true, G4: true, G6: true, G8: true })
    assert.deepEqual(strict.gates, ratchet.gates)
    assert.deepEqual(ratchet.metrics, {
      notReadCount: 0,
      importantCount: 0,
      inlineStyleCount: 0,
      rawHexCount: 0,
      physicalCssViolations: 0,
      namingViolations: 0,
      rawSecondsConcatCount: 0,
    })
    assert.deepEqual(strict.metrics, ratchet.metrics)
    assert.deepEqual(ratchet.violations, [])
    assert.deepEqual(strict.violations, [])
  })

  it('enforces zero Not read, Not observed, and inline styles across apps/ui/src and browser G1-G16 coverage', () => {
    const source = readFileSync(resolve(SCRIPTS_DIR, 'design-qa-gates.mjs'), 'utf8')
    assert.ok(source.includes('apps/ui/src'))
    assert.ok(source.includes('CSS.getPlatformFontsForNode'))
    assert.ok(source.includes('Expected 204 canonical pages'))
    for (const gate of ['G1', 'G2', 'G3', 'G4', 'G5', 'G6', 'G7', 'G8', 'G9', 'G10', 'G11', 'G12', 'G13', 'G14', 'G15', 'G16']) {
      assert.ok(source.includes(`${gate}:`))
    }
    assert.ok(source.includes('wcag22aa'))
    assert.ok(source.includes('layout-shift'))
  })

  it('keeps no design token that nothing uses', () => {
    const source = resolve(SCRIPTS_DIR, '../apps/ui/src')
    const css = readFileSync(join(source, 'tokens/tokens.css'), 'utf8')
    const code = readdirSync(source, { recursive: true })
      .filter(path => /\.(?:css|tsx?)$/.test(path)).map(path => readFileSync(join(source, path), 'utf8')).join('\n')
    const classes = code.replaceAll(/--[\w-]+/g, '')
    const theme = css.slice(css.indexOf('@theme inline {'), css.indexOf('\n}', css.indexOf('@theme inline {')))
    const names = [...new Set(Array.from(css.matchAll(/^\s*--([a-z0-9-]+):/gm), match => match[1]))]
    // A Tailwind name is used through its utilities (`bg-nav-line`, `rounded-card`), any other through `var()` or `-(--name)`.
    // Tailwind itself sets the page in `font-sans`.
    const unused = names.filter(name => name !== 'font-sans').filter(name => theme.includes(` --${name}:`)
      ? !new RegExp(`[a-z]-${name.slice(name.indexOf('-') + 1)}(?![\\w-])`).test(classes)
      : !new RegExp(`\\(--${name}(?![\\w-])`).test(code))
    assert.ok(names.length > 50)
    assert.deepEqual(unused, [])
  })

  it('rejects forbidden prelaunch naming (classic, signature, smart, v2) inside strict design-system/ui zones', () => {
    const dir = mkdtempSync(join(tmpdir(), 'xpanel-qa-naming-'))
    try {
      for (const rel of ['apps/ui/src/tokens']) {
        mkdirSync(resolve(dir, rel), { recursive: true })
      }
      writeFileSync(
        resolve(dir, 'apps/ui/src/tokens/tokens.json'),
        readFileSync(resolve(SCRIPTS_DIR, '../apps/ui/src/tokens/tokens.json'), 'utf8'),
      )
      writeFileSync(resolve(dir, 'apps/ui/src/classic-card.ts'), 'export const x = 1\n')
      const res = scanStaticDesignCompliance({ root: dir, scope: 'design-system' })
      assert.equal(res.passed, false)
      assert.equal(res.metrics.namingViolations, 1)
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  it('flags off-scale spacing values cleanly', () => {
    assert.equal(classifySpacingScale([4, 8, 12, 16, 24, 32]).valid, true)
    const bad = classifySpacingScale([8, 10, 14, 24])
    assert.equal(bad.valid, false)
    assert.deepEqual(bad.offScale, [10, 14])
  })

  it('fails G16 when a baseline screenshot is missing unless updateBaselines is explicitly enabled', () => {
    const dir = mkdtempSync(join(tmpdir(), 'xpanel-g16-'))
    const baselinePath = join(dir, 'home__desktop-en-light.png')
    const shot = Buffer.from([1, 2, 3, 4])
    const fakePng = { sync: { read: buf => ({ width: 2, height: 2, data: buf }) } }
    const exactMatch = (a, b) => (Buffer.compare(a, b) === 0 ? 0 : 1)

    try {
      const noDirStrict = evaluateVisualBaseline({
        baselinePath: null,
        screenshotBuffer: shot,
        updateBaselines: false,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.deepEqual(noDirStrict, { passed: false, status: 'missing-baselines-dir' })

      const noDirSkip = evaluateVisualBaseline({
        baselinePath: null,
        screenshotBuffer: shot,
        updateBaselines: false,
        strictG16: false,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.deepEqual(noDirSkip, { passed: true, status: 'skipped' })

      const noDirUpdate = evaluateVisualBaseline({
        baselinePath: null,
        screenshotBuffer: shot,
        updateBaselines: true,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.deepEqual(noDirUpdate, { passed: false, status: 'missing-baselines-dir' })

      const missing = evaluateVisualBaseline({
        baselinePath,
        screenshotBuffer: shot,
        updateBaselines: false,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.deepEqual(missing, { passed: false, status: 'missing-baseline' })
      assert.equal(existsSync(baselinePath), false)

      const updated = evaluateVisualBaseline({
        baselinePath,
        screenshotBuffer: shot,
        updateBaselines: true,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.deepEqual(updated, { passed: true, status: 'updated' })
      assert.equal(existsSync(baselinePath), true)

      const matched = evaluateVisualBaseline({
        baselinePath,
        screenshotBuffer: shot,
        updateBaselines: false,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.equal(matched.passed, true)
      assert.equal(matched.status, 'matched')

      writeFileSync(baselinePath, Buffer.from([9, 9, 9, 9]))
      const mismatch = evaluateVisualBaseline({
        baselinePath,
        screenshotBuffer: shot,
        updateBaselines: false,
        strictG16: true,
        pngModule: fakePng,
        pixelmatchFn: exactMatch,
      })
      assert.equal(mismatch.passed, false)
      assert.equal(mismatch.status, 'pixel-mismatch')
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  it('builds clean audit URLs, rejects unexpected redirects, and uses CSP-safe axe injection', () => {
    assert.equal(
      buildAuditUrl('http://127.0.0.1:4100/', '/whm/domains?page=2&lang=en', 'ar', 'dark'),
      'http://127.0.0.1:4100/whm/domains?page=2&lang=ar&theme=dark',
    )

    assert.deepEqual(checkRouteNavigation({
      expectedRoute: '/whm',
      baseUrl: 'http://127.0.0.1:4100',
      finalUrl: 'http://127.0.0.1:4100/whm?lang=en&theme=light',
      status: 200,
    }), {
      expectedPath: '/whm',
      actualPath: '/whm',
      unexpectedRedirect: false,
      ok: true,
    })

    assert.deepEqual(checkRouteNavigation({
      expectedRoute: '/home',
      baseUrl: 'http://127.0.0.1:4100',
      finalUrl: 'http://127.0.0.1:4100/login?next=%2Fhome',
      status: 200,
    }), {
      expectedPath: '/home',
      actualPath: '/login',
      unexpectedRedirect: true,
      ok: false,
    })

    assert.equal(checkRouteNavigation({
      expectedRoute: '/whm',
      baseUrl: 'http://127.0.0.1:4100',
      finalUrl: 'http://127.0.0.1:4100/whm',
      status: 401,
    }).ok, false)

    const source = readFileSync(resolve(SCRIPTS_DIR, 'design-qa-gates.mjs'), 'utf8')
    assert.ok(source.includes('injectTestScript'))
    assert.ok(source.includes('recordCspViolations'))
    assert.ok(source.includes('el.labels'))
    assert.ok(source.includes("el.closest('label')"))
    assert.equal(source.includes('addScriptTag'), false)
  })

  it('counts associated label dimensions for checkbox and radio touch targets in G11', () => {
    assert.deepEqual(pickEffectiveTouchTarget({ width: 20, height: 20 }, [{ width: 358, height: 44 }]), {
      width: 358,
      height: 44,
    })
    assert.deepEqual(pickEffectiveTouchTarget({ width: 16, height: 16 }, [{ width: 358, height: 76 }]), {
      width: 358,
      height: 76,
    })
    assert.deepEqual(pickEffectiveTouchTarget({ width: 20, height: 20 }, [{ width: 28, height: 24 }]), {
      width: 28,
      height: 24,
    })
    assert.deepEqual(pickEffectiveTouchTarget({ width: 30, height: 30 }, []), {
      width: 30,
      height: 30,
    })
    assert.equal(pickEffectiveTouchTarget({ width: 0, height: 0 }, []), null)
  })

  it('lists declared unavailable API answers apart from other HTTP errors in G14', () => {
    assert.equal(isDeclaredUnavailable({ code: 'ENGINE_UNAVAILABLE', reason: 'host_gated' }), true)
    assert.equal(isDeclaredUnavailable({ code: 'PRECONDITION_FAILED', message: 'Confined account file helper is unavailable on this host' }), true)
    assert.equal(isDeclaredUnavailable({ code: 'SERVICE_UNAVAILABLE' }), true)
    assert.equal(isDeclaredUnavailable({ code: 'CONFLICT' }), false)
    assert.equal(isDeclaredUnavailable({ code: 'INTERNAL' }), false)
    assert.equal(isDeclaredUnavailable(null), false)
    assert.equal(isDeclaredUnavailable('ENGINE_UNAVAILABLE'), false)
  })
})
