import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './tokens/tokens.css'
import { App } from './App.tsx'
import { installStaleBuildReload } from './lib/stale-build.ts'
import { applyUiTheme, resolveInitialUiTheme } from './themes/registry.ts'

installStaleBuildReload(window)
// The saved UI theme marks the document before the first paint, so every screen wears it: sign-in,
// password change and the boot screen included. UiThemeShell applies later switches.
applyUiTheme(resolveInitialUiTheme(), null)

const container = document.getElementById('root')
if (container) {
  createRoot(container).render(
    <StrictMode>
      <App />
    </StrictMode>,
  )
}
