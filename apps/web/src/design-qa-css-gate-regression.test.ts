import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import { DESIGN_TOKENS_CSS } from './tokens.ts'
import { LOGIN_LAYOUT_CSS } from './surfaces/login-layout.ts'
import { V2_BASE_CSS } from './themes/v2/base.ts'
import { V2_PANEL_HOME_CSS } from './themes/v2/pages/xpanel/home.ts'
import { ARABIC_TYPE_CSS } from './arabic-type.ts'
import { scanStaticDesignCompliance } from '../../../scripts/design-qa-gates.mjs'

function selectorSpecificity(sel: string): [number, number, number] {
  const s = sel.replace(/:where\([^)]*\)/g, '')
  const ids = (s.match(/#[A-Za-z0-9_-]+/g) ?? []).length
  const attrs = (s.match(/\[[^\]]+\]/g) ?? []).length
  const classes = (s.match(/\.[A-Za-z0-9_-]+/g) ?? []).length
  const pseudoCls = (s.match(/:(?!:)([A-Za-z0-9_-]+)/g) ?? []).filter(p => p !== ':is' && p !== ':not' && p !== ':has').length
  const types = (s.replace(/\[[^\]]+\]/g, '').replace(/[.#][A-Za-z0-9_-]+/g, '').replace(/:[A-Za-z0-9_-]+(\([^)]*\))?/g, '').match(/\b[a-z][a-z0-9-]*\b/gi) ?? []).length
  return [ids, attrs + classes + pseudoCls, types]
}

function cmpSpec(a: [number, number, number], b: [number, number, number]): number {
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2]
}

describe('Design QA CSS & static gate regressions', () => {
  it('ensures [hidden] outranks .xp-login-success and .v2-home-tool-grid display rules without !important', () => {
    const loginSuccessRule = '.xp-login-shell[data-login-design="approved"][data-auth-state="authenticated"] .xp-login-success'
    if (LOGIN_LAYOUT_CSS.includes(loginSuccessRule) && !LOGIN_LAYOUT_CSS.includes('.xp-login-success:not([hidden])')) {
      const loginSpec = selectorSpecificity(loginSuccessRule)
      const hiddenSels = [...DESIGN_TOKENS_CSS.matchAll(/([^{}]+)\{[^}]*display:\s*none/g)]
        .flatMap(m => m[1]!.split(',').map(s => s.trim()))
        .filter(s => s.includes('[hidden]') && !s.includes('.xp-shell'))
      const maxHidden = hiddenSels.map(selectorSpecificity).sort((a, b) => cmpSpec(b, a))[0] ?? [0, 0, 0]
      // LOGIN_LAYOUT_CSS appears after DESIGN_TOKENS_CSS in DOM, so [hidden] must strictly beat loginSuccessRule
      expect(cmpSpec(maxHidden, loginSpec)).toBeGreaterThan(0)
    }

    const v2GridRule = '.v2-panel-home .v2-home-tool-group:last-child:nth-child(odd)>.v2-home-tool-grid'
    if (V2_PANEL_HOME_CSS.includes(v2GridRule) && !V2_PANEL_HOME_CSS.includes('.v2-home-tool-grid:not([hidden])')) {
      const gridSpec = selectorSpecificity(v2GridRule)
      const v2HiddenSels = [...V2_BASE_CSS.matchAll(/([^{}]+)\{[^}]*display:\s*none/g)]
        .flatMap(m => m[1]!.split(',').map(s => s.trim()))
        .filter(s => s.includes('[hidden]'))
      const maxV2Hidden = v2HiddenSels.map(selectorSpecificity).sort((a, b) => cmpSpec(b, a))[0] ?? [0, 0, 0]
      expect(cmpSpec(maxV2Hidden, gridSpec)).toBeGreaterThan(0)
    }
  })

  it('ensures ARABIC_TYPE_CSS @media (max-width: 390px) does not override audit-log tbody tr grid', () => {
    const media390 = ARABIC_TYPE_CSS.slice(ARABIC_TYPE_CSS.indexOf('@media (max-width: 390px)'))
    const blockRule = media390.match(/html[^\n]*:is\(table,\s*thead,\s*tbody,\s*tr,\s*th,\s*td\)[^\{]*/)?.[0] ?? ''
    expect(blockRule).not.toBe('')
    expect(blockRule).toContain(':not([data-section="audit-log"]')
  })

  it('flags case-insensitive "not read" / "not observed" placeholders in static strict gate', () => {
    const tmpRoot = mkdtempSync(join(tmpdir(), 'xpanel-gate-reg-'))
    try {
      mkdirSync(resolve(tmpRoot, 'apps/web/src/design-system/styles'), { recursive: true })
      mkdirSync(resolve(tmpRoot, 'apps/web/src/board-port'), { recursive: true })
      mkdirSync(resolve(tmpRoot, 'packages/catalog/src/data'), { recursive: true })
      copyFileSync(resolve(import.meta.dirname, 'design-system/tokens.json'), resolve(tmpRoot, 'apps/web/src/design-system/tokens.json'))
      copyFileSync(resolve(import.meta.dirname, '../../../packages/catalog/src/data/navigation.ts'), resolve(tmpRoot, 'packages/catalog/src/data/navigation.ts'))
      copyFileSync(resolve(import.meta.dirname, '../../../packages/catalog/src/navigation.ts'), resolve(tmpRoot, 'packages/catalog/src/navigation.ts'))
      writeFileSync(resolve(tmpRoot, 'apps/web/src/board-port/sample.ts'), 'export const a = "Current plan not read"; export const b = "shown as not observed";')

      const res = scanStaticDesignCompliance({ root: tmpRoot, scope: 'strict' })
      expect(res.passed).toBe(false)
      expect(res.metrics.notReadCount).toBe(1)
      expect(res.metrics.notObservedCount).toBe(1)
    } finally {
      rmSync(tmpRoot, { recursive: true, force: true })
    }
  })
})
