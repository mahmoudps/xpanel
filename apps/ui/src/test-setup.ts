import { vi } from 'vitest'
import { loadCatalog } from './lib/i18n.tsx'

// Where a long name may break is layout, not text: a test reads the markup without it.
vi.mock('react-dom/server', async (original) => {
  const real = await original<typeof import('react-dom/server')>()
  return {
    ...real,
    renderToStaticMarkup: (...args: Parameters<typeof real.renderToStaticMarkup>) =>
      real.renderToStaticMarkup(...args).replaceAll('<wbr/>', ''),
  }
})

// A test renders at once in either language, as a page does once its catalog has arrived.
await Promise.all([loadCatalog('en'), loadCatalog('ar')])
