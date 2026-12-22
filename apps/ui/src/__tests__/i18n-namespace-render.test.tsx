import { lazy, Suspense } from 'react'
import { prerender } from 'react-dom/static'
import { describe, expect, it } from 'vitest'
import { I18nProvider, loadNamespace, useI18n } from '../lib/i18n.tsx'

function ContainerReason() {
  const { t } = useI18n()
  return <p>{t('containerReasons.no-engine')}</p>
}

// A route chunk that brings its namespace, as a page module does with its messages.ts.
const LazyPage = lazy(() => loadNamespace('containerReasons').then(() => ({ default: ContainerReason })))

async function html(stream: ReadableStream<Uint8Array>): Promise<string> {
  return new Response(stream).text()
}

describe('namespace messages', () => {
  it('reach a page whose chunk loads them after the provider rendered', async () => {
    const { prelude } = await prerender(
      <I18nProvider>
        <Suspense fallback={null}>
          <LazyPage />
        </Suspense>
      </I18nProvider>,
    )
    expect(await html(prelude)).toContain('No container engine is installed')
  })
})
