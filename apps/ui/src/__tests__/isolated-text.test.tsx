import { renderToStaticMarkup, renderToString } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { Bdi, IsolatedText } from '../components/Bdi.tsx'

describe('Bdi', () => {
  it('lets a host name or a path break after a dot or a slash, and never inside a number', () => {
    expect(renderToString(<Bdi>{'panel.example.test'}</Bdi>)).toBe('<bdi dir="ltr">panel.<wbr/>example.<wbr/>test</bdi>')
    expect(renderToString(<Bdi>{'/etc/nginx'}</Bdi>)).toBe('<bdi dir="ltr">/etc/<wbr/>nginx</bdi>')
    expect(renderToString(<Bdi>{'lina.haddad@mail.example'}</Bdi>)).toBe('<bdi dir="ltr">lina.haddad@<wbr/>mail.<wbr/>example</bdi>')
    // The start of a name never stands alone on a line.
    expect(renderToString(<Bdi>{'.htaccess'}</Bdi>)).toBe('<bdi dir="ltr">.htaccess</bdi>')
    for (const whole of ['43.9 GiB / 149.9 GiB', '198.51.100.20', '2026-12-22 05:12 UTC']) {
      expect(renderToString(<Bdi>{whole}</Bdi>)).toBe(`<bdi dir="ltr">${whole}</bdi>`)
    }
  })
})

describe('IsolatedText', () => {
  it('isolates every listed token and escapes regex characters in it', () => {
    const html = renderToStaticMarkup(
      <IsolatedText text="ارفع أرشيف cpmove-*.tar.gz أو ملف .tar.gz" tokens={['cpmove-*.tar.gz', '.tar.gz']} />,
    )
    expect(html).toBe('ارفع أرشيف <bdi dir="ltr">cpmove-*.tar.gz</bdi> أو ملف <bdi dir="ltr">.tar.gz</bdi>')
  })

  it('leaves text without a token unchanged', () => {
    expect(renderToStaticMarkup(<IsolatedText text="No archive" tokens={['composer.json']} />)).toBe('No archive')
  })
})
