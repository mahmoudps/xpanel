import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ErrorState } from '../components/ErrorState.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

const render = (node: ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)

describe('ErrorState', () => {
  it('shows a host-gated read as a status without retry', () => {
    const html = render(<ErrorState message="Calendar service is not installed." hostGated onRetry={() => {}} />)
    expect(html).toContain('role="status"')
    expect(html).not.toContain('role="alert"')
    expect(html).not.toContain('<button')
    expect(html).toContain('Calendar service is not installed.')
    expect(html).toContain('Host-gated')
  })

  it('keeps a failure as an alert with retry', () => {
    const html = render(<ErrorState message="x" onRetry={() => {}} />)
    expect(html).toContain('role="alert"')
    expect(html).toContain('<button')
  })
})
