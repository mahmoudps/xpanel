import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { IsolatedText } from '../components/Bdi.tsx'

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
