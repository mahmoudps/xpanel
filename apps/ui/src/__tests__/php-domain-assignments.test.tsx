import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { PhpDomainAssignments, phpVersionOptions, type PhpDomainAssignmentsProps } from '../surfaces/xwhm/software/php-domain-assignments.tsx'

const props: PhpDomainAssignmentsProps = {
  domains: [
    { name: 'alice.example.test', account: 'alice', version: '8.3', handler: 'fpm', inherited: true, disabledFunctions: [] },
    { name: 'old.example.test', account: 'bob', version: '8.1', handler: 'fpm', inherited: false, disabledFunctions: [] },
  ],
  versions: [
    { version: '8.1', fpmInstalled: false },
    { version: '8.2', fpmInstalled: true },
    { version: '8.3', fpmInstalled: true },
  ],
  defaultVersion: '8.3',
  revision: 'host-php-rev',
  onChanged: async () => {},
}

const render = (over: Partial<PhpDomainAssignmentsProps> = {}) =>
  renderToStaticMarkup(
    <I18nProvider>
      <ToastProvider>
        <PhpDomainAssignments {...props} {...over} />
      </ToastProvider>
    </I18nProvider>,
  )

describe('PHP domain assignments', () => {
  it('gives every domain its own version control, row selection and an account picker, with no typed username', () => {
    const html = render()
    expect(html).toContain('aria-label="PHP version for alice.example.test"')
    expect(html).toContain('aria-label="PHP version for old.example.test"')
    // The name of the picker holds the choice it shows, so voice control finds it by either.
    expect(html).toMatch(/aria-label="Filter by account: All accounts"[^>]*><span[^>]*>All accounts</)
    expect(html.match(/data-row-select="true"/g)).toHaveLength(2)
    expect(html).not.toContain('Account username')
    expect(html).not.toMatch(/<input[^>]*type="text"/)
  })

  it('offers no change while the host observation is unknown', () => {
    const html = render({ revision: null })
    expect(html).not.toContain('data-row-select="true"')
    expect(html).toMatch(/disabled=""[^>]*aria-label="PHP version for alice\.example\.test"/)
  })

  it('offers the PHP-FPM versions with the server default marked, and keeps a current version without PHP-FPM unchoosable', () => {
    const t = (key: string, vars?: Record<string, string | number>) => `${key}:${vars?.version ?? ''}`
    expect(phpVersionOptions(['8.2', '8.3'], '8.3', t, '8.1')).toEqual([
      { value: '8.1', label: 'xwhmSoftware.phpAssign.versionNoFpm:8.1', disabled: true },
      { value: '8.2', label: 'PHP 8.2', technical: true },
      { value: '8.3', label: 'xwhmSoftware.phpAssign.versionDefault:8.3' },
    ])
    expect(phpVersionOptions(['8.2', '8.3'], '8.3', t, '8.2')).toHaveLength(2)
  })
})
