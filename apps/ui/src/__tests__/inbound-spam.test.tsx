import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { I18nProvider } from '../lib/i18n.tsx'
import { NoSpamFilter } from '../surfaces/xwhm/mail/InboundSpamPage.tsx'

describe('inbound spam page', () => {
  it('says that no filter is installed, where to get one and which systems have none', () => {
    const html = renderToStaticMarkup(<I18nProvider><NoSpamFilter onOpen={() => {}} /></I18nProvider>)
    expect(html).toContain('No spam filter is installed on this server')
    expect(html).toContain('without a spam check')
    expect(html).toContain('AlmaLinux, Rocky Linux and CentOS Stream do not package it')
    expect(html).toContain('Open the Software center')
  })
})
