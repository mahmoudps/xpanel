import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './tokens/tokens.css'
import { App } from './App.tsx'
import { loadCatalog, resolveInitialLocale } from './lib/i18n.tsx'
import { installStaleBuildReload } from './lib/stale-build.ts'
import { applyUiTheme, resolveInitialUiTheme } from './themes/registry.ts'

installStaleBuildReload(window)
// The saved UI theme marks the document before the first paint, so every screen wears it: sign-in,
// password change and the boot screen included. UiThemeShell applies later switches.
applyUiTheme(resolveInitialUiTheme(), null)

const container = document.getElementById('root')
// The first screen waits for its own language's catalog only; another loads when chosen.
const locale = resolveInitialLocale()
const catalog = loadCatalog(locale)
// Every page sets text in these faces. They load beside the catalog, before there is text on the
// page: a face that arrives later changes the width of its lines and moves what stands under them.
const sans = { en: 'IBM Plex Sans', ar: 'IBM Plex Sans Arabic' }[locale]
for (const face of [`400 1em "${sans}"`, `500 1em "${sans}"`, `600 1em "${sans}"`, `700 1em "${sans}"`, '400 1em "IBM Plex Mono"', '600 1em "IBM Plex Mono"']) {
  document.fonts.load(face).catch(() => undefined)
}
if (container) {
  void catalog.finally(() => {
    createRoot(container).render(
      <StrictMode>
        <App />
      </StrictMode>,
    )
  })
}
