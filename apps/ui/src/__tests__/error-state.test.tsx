import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ActionTitleContext, ErrorState } from '../components/ErrorState.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

const render = (node: ReactNode) => renderToStaticMarkup(<I18nProvider>{node}</I18nProvider>)

describe('ErrorState', () => {
  it('shows a host-gated read as a status without retry', () => {
    const html = render(<ErrorState message="Calendar service is not installed." hostGated onRetry={() => {}} />)
    expect(html).toContain('role="status"')
    expect(html).not.toContain('role="alert"')
    expect(html).not.toContain('<button')
    expect(html).toContain('Calendar service is not installed.')
    expect(html).toContain('Not available on this server')
  })

  it('keeps a failure as an alert with retry', () => {
    const html = render(<ErrorState message="x" onRetry={() => {}} />)
    expect(html).toContain('role="alert"')
    expect(html).toContain('<button')
    expect(html).toContain('Could not load data')
  })

  it('names the action that failed, not a read', () => {
    expect(render(<ErrorState message="x" />)).toContain('Could not complete this action')
    expect(render(<ErrorState message="x" failedAction="Save" onRetry={() => {}} />)).toContain('Could not complete “Save”')
    const inDialog = (node: ReactNode) => render(<ActionTitleContext value="Delete plan">{node}</ActionTitleContext>)
    expect(inDialog(<ErrorState message="x" />)).toContain('Could not complete “Delete plan”')
    expect(inDialog(<ErrorState message="x" onRetry={() => {}} />)).toContain('Could not load data')
    expect(inDialog(<ErrorState message="x" unknownOutcome />)).toContain('Outcome unverified')
  })
})
