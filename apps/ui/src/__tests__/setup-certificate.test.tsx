import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import type { Choices, Run } from '../setup/api.ts'
import { InstallScreen } from '../setup/InstallScreen.tsx'

const choices: Choices = {
  hostname: 'panel.example.test', certificate: false, addresses: ['203.0.113.10'], acceptTerms: false, php: '8.3',
  mail: false, dns: false, dnsAddress: '', ftp: false, mariadb: true, modsecurity: false,
}
const run = {
  id: 1, kind: 'install', state: 'succeeded', startedAt: 0, seconds: 60, percent: 100, stages: [], packages: null, error: null, certificateMissing: false,
} as unknown as Run
const screen = (held: Choices) => renderToStaticMarkup(
  <I18nProvider>
    <InstallScreen run={run} lines={[]} choices={held} onChange={vi.fn()} onAgain={vi.fn()} onEdit={vi.fn()} />
  </I18nProvider>,
)
const button = (html: string) => html.match(/<button[^>]*>(?:(?!<\/button>).)*Get the certificate/s)?.[0]

describe('the certificate asked for after the install', () => {
  it('waits until the person accepts the terms of its issuer', () => {
    const waiting = screen(choices)
    expect(waiting).toContain('id="setup-terms"')
    expect(waiting).toContain('https://letsencrypt.org/repository/')
    expect(button(waiting)).toMatch(/ disabled=""/)
    expect(button(screen({ ...choices, acceptTerms: true }))).not.toMatch(/ disabled=""/)
  })
})
