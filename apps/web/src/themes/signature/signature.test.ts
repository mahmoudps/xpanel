import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { gzipSync } from 'node:zlib'
import { describe, expect, it } from 'vitest'
import { contrastRatio } from '../packages.ts'
import { renderWebApp } from '../../app.ts'
import { SIGNATURE_CSS } from './styles.ts'
import { SIGNATURE_PALETTE } from './tokens.ts'
import { SIGNATURE_THEME_ID, signatureStylesheet } from './theme.ts'

describe('Signature theme design system', { tags: ['unit'] }, () => {
  it('meets WCAG 2.2 AA (>= 4.5:1) across every foreground/background token pair', () => {
    const L = SIGNATURE_PALETTE.light
    const D = SIGNATURE_PALETTE.dark
    const N = SIGNATURE_PALETTE.nav
    const pairs: readonly [string, string, string][] = [
      ['light text/surface', L.text, L.surface],
      ['light text/bg', L.text, L.bg],
      ['light text2/surface', L.text2, L.surface],
      ['light muted/surface', L.muted, L.surface],
      ['light muted/bg', L.muted, L.bg],
      ['light muted/subtle', L.muted, L.subtle],
      ['light muted/sunken', L.muted, L.sunken],
      ['light accent/surface', L.accent, L.surface],
      ['light accent/accentSoft', L.accent, L.accentSoft],
      ['light onAccent/accentFill', L.onAccent, L.accentFill],
      ['light onAccent/accentFillHover', L.onAccent, L.accentFillHover],
      ['light ok/okSoft', L.ok, L.okSoft],
      ['light warn/warnSoft', L.warn, L.warnSoft],
      ['light bad/badSoft', L.bad, L.badSoft],
      ['light codeText/code', L.codeText, L.code],
      ['dark text/surface', D.text, D.surface],
      ['dark text/bg', D.text, D.bg],
      ['dark text2/surface', D.text2, D.surface],
      ['dark muted/surface', D.muted, D.surface],
      ['dark muted/subtle', D.muted, D.subtle],
      ['dark accent/surface', D.accent, D.surface],
      ['dark onAccent/accentFill', D.onAccent, D.accentFill],
      ['dark onAccent/accentFillHover', D.onAccent, D.accentFillHover],
      ['dark ok/surface', D.ok, D.surface],
      ['dark warn/surface', D.warn, D.surface],
      ['dark bad/surface', D.bad, D.surface],
      ['dark codeText/code', D.codeText, D.code],
      ['nav strong/nav', N.navStrong, N.nav],
      ['nav text/nav', N.navText, N.nav],
      ['nav muted/nav', N.navMuted, N.nav],
      ['nav accent/nav', N.navAccent, N.nav],
      ['nav text/nav2', N.navText, N.nav2],
      ['brand ink/brandStart', L.brandInk, L.brandStart],
      ['brand ink/brandEnd', L.brandInk, L.brandEnd],
    ]
    for (const [label, fg, bg] of pairs) {
      expect(contrastRatio(fg, bg), `${label} (${fg} on ${bg})`).toBeGreaterThanOrEqual(4.5)
    }
  })

  it('enforces clean cutover CSS hygiene: zero !important, zero physical CSS, zero comments, zero raw hex in styles.ts, compact gzip budget', () => {
    const css = signatureStylesheet.body
    expect(css).not.toContain('!important')
    expect(css).not.toContain('/*')
    expect(css).not.toMatch(/\.xp-/)
    expect(css).not.toMatch(/(?:^|[;{\s])(?:margin|padding|border)-(?:left|right|top|bottom)\b/)
    expect(css).not.toMatch(/(?:^|[;{\s])(?:left|right)\s*:/)
    expect(css).not.toMatch(/(?:text-align|float|clear)\s*:\s*(?:left|right)/)
    expect(css).toContain('html[data-ui-skin="signature"][data-ui-theme="v2"]')
    expect(css).toContain('position:sticky;inset-block-start:0')
    expect(css).toContain('[data-density="compact"]')
    expect(css).toContain('prefers-reduced-motion:reduce')
    expect(gzipSync(css).byteLength).toBeLessThanOrEqual(12 * 1024)

    for (const dsSelector of [
      '.ds-dialog', '.ds-drawer', '.ds-toast', '.ds-table-card', '.ds-btn--primary', '.ds-btn--danger',
      '.ds-tab[aria-selected="true"]', '.ds-switch', '.ds-metric', '.ds-badge--ok', '.ds-badge--warn',
      '.ds-badge--bad', '.ds-stepper__item', '.ds-menu__panel', '.ds-combobox__list', '.ds-radio-card', '.ds-skeleton',
    ]) {
      expect(css, dsSelector).toContain(dsSelector)
    }
    for (const tokenVar of ['var(--accent)', 'var(--accent-fill)', 'var(--accent-soft)', 'var(--on-accent)', 'var(--nav)', 'var(--ok)', 'var(--warn)', 'var(--bad)']) {
      expect(css, tokenVar).toContain(tokenVar)
    }

    const stylesSource = readFileSync(resolve(import.meta.dirname, 'styles.ts'), 'utf8')
    expect(stylesSource).not.toMatch(/#[0-9a-fA-F]{3,8}\b/)
    expect(SIGNATURE_CSS).toContain('var(--sig-brand-start)')
  })

  it('renders signed-out login documents with Signature active by default while keeping v2 and classic selectable', () => {
    const defaultLogin = renderWebApp({ surface: 'login', locale: 'ar', theme: 'dark', login: { audience: 'xwhm' } })
    expect(defaultLogin).toContain(`data-ui-skin="${SIGNATURE_THEME_ID}"`)
    expect(defaultLogin).toContain('data-ui-theme="v2"')
    expect(defaultLogin).toContain(signatureStylesheet.href)

    const explicitV2 = renderWebApp({ surface: 'login', locale: 'en', theme: 'light', uiTheme: 'v2', login: { audience: 'xpanel' } })
    expect(explicitV2).toContain('data-ui-theme="v2"')
    expect(explicitV2).not.toContain(`data-ui-skin="${SIGNATURE_THEME_ID}"`)

    const explicitClassic = renderWebApp({ surface: 'login', locale: 'en', theme: 'light', uiTheme: 'classic', login: { audience: 'xmail' } })
    expect(explicitClassic).not.toContain('data-ui-theme="v2"')
    expect(explicitClassic).not.toContain(`data-ui-skin="${SIGNATURE_THEME_ID}"`)
  })
})
