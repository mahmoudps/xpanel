import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import '../tokens/tokens.css'
import './setup.css'
import { I18nProvider, loadCatalog, resolveInitialLocale } from '../lib/i18n.tsx'
import { SetupApp } from './SetupApp.tsx'

const container = document.getElementById('root')
if (container) {
  void loadCatalog(resolveInitialLocale()).finally(() => {
    createRoot(container).render(
      <StrictMode>
        <I18nProvider>
          <SetupApp />
        </I18nProvider>
      </StrictMode>,
    )
  })
}
