import { BrowserRouter } from 'react-router'
import { RenderErrorBoundary } from './components/RenderErrorBoundary.tsx'
import { ToastProvider } from './components/Toast.tsx'
import { AuthProvider } from './lib/auth-context.tsx'
import { I18nProvider } from './lib/i18n.tsx'
import { AppRouter } from './router.tsx'
import { useReleaseReload } from './lib/stale-build.ts'

function ReleaseWatch() {
  useReleaseReload()
  return null
}

export function App() {
  return (
    <I18nProvider>
      <AuthProvider>
        <ToastProvider>
          <BrowserRouter>
            <ReleaseWatch />
            <RenderErrorBoundary>
              <AppRouter />
            </RenderErrorBoundary>
          </BrowserRouter>
        </ToastProvider>
      </AuthProvider>
    </I18nProvider>
  )
}

export default App
