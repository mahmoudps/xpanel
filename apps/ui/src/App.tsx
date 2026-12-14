import { BrowserRouter } from 'react-router'
import { ToastProvider } from './components/Toast.tsx'
import { AuthProvider } from './lib/auth-context.tsx'
import { I18nProvider } from './lib/i18n.tsx'
import { AppRouter } from './router.tsx'

export function App() {
  return (
    <I18nProvider>
      <AuthProvider>
        <ToastProvider>
          <BrowserRouter>
            <AppRouter />
          </BrowserRouter>
        </ToastProvider>
      </AuthProvider>
    </I18nProvider>
  )
}

export default App
