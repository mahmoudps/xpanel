import { loadCatalog } from './lib/i18n.tsx'

// A test renders at once in either language, as a page does once its catalog has arrived.
await Promise.all([loadCatalog('en'), loadCatalog('ar')])
