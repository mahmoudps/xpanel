import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { DESIGN_TOKENS_CSS } from './tokens.ts'

describe('artifact motion values', () => {
  it('copies the keyframes and the Premium components timings', () => {
    expect(DESIGN_TOKENS_CSS).toContain('transform: translateX(-100%)')
    expect(DESIGN_TOKENS_CSS).toContain('transform: translateX(260%)')
    expect(DESIGN_TOKENS_CSS).toContain('background-position: -480px 0')
    expect(DESIGN_TOKENS_CSS).toContain('background-position: 480px 0')
    expect(DESIGN_TOKENS_CSS).toContain('transform: rotate(360deg)')
    expect(DESIGN_TOKENS_CSS).toContain('width: 100%')
    expect(DESIGN_TOKENS_CSS).toContain('width: 0%')
    expect(DESIGN_TOKENS_CSS).toContain('animation: xp-indet 1.4s ease-in-out infinite')
    expect(DESIGN_TOKENS_CSS).toContain('animation: xp-shimmer 1.4s linear infinite')
    expect(DESIGN_TOKENS_CSS).toContain('animation: xp-spin 0.9s linear infinite')
    expect(DESIGN_TOKENS_CSS).toContain('animation: xp-drain 8s linear infinite')
    expect(DESIGN_TOKENS_CSS).toContain('transition: width 0.6s ease')
    expect(DESIGN_TOKENS_CSS).not.toContain('transition: inline-size 0.6s ease')
    expect(DESIGN_TOKENS_CSS).toContain('background-size: 960px 100%')
    expect(DESIGN_TOKENS_CSS).not.toMatch(/\b(?:140|160|220)ms\b/)
  })

  it('removes animation and transition when the reader asks for reduced motion', () => {
    expect(DESIGN_TOKENS_CSS).toContain('@media (prefers-reduced-motion: reduce)')
    expect(DESIGN_TOKENS_CSS).toContain('animation: none;')
    expect(DESIGN_TOKENS_CSS).toContain('transition: none;')
  })

  it('keeps the inbox selection and compose pressed colours from the mail artboards', () => {
    expect(DESIGN_TOKENS_CSS).toContain('background: #f3f7fe')
    expect(DESIGN_TOKENS_CSS).toContain('inset 3px 0 0 #1d5bd6')
    expect(DESIGN_TOKENS_CSS).toContain('background: #1546a8')
  })

  it('records motion durations and reduced-motion rules in the design system', () => {
    const note = readFileSync(new URL('../../../docs/DESIGN-SYSTEM.md', import.meta.url), 'utf8')
    expect(note).toContain('120ms')
    expect(note).toContain('160ms')
    expect(note).toContain('200ms')
    expect(note).toContain('prefers-reduced-motion')
  })
})
