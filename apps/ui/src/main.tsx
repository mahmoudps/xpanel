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
const catalog = loadCatalog(resolveInitialLocale())
if (container) {
  void catalog.finally(() => {
    createRoot(container).render(
      <StrictMode>
        <App />
      </StrictMode>,
    )
  })
}
