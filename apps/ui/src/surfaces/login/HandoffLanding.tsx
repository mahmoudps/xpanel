import { useEffect, useState } from 'react'
import { Link } from 'react-router'
import { ErrorState } from '../../components/ErrorState.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthLayout } from './AuthLayout.tsx'

/** Submits a real cross-origin form POST so target ingress preserves browser Origin intact. */
export function submitCrossPanelHandoff(action: string, token: string): void {
  const cleanToken = typeof token === 'string' ? token.trim() : ''
  if (!cleanToken) {
    throw new Error('Handoff token is missing.')
  }
  let parsed: URL
  try {
    parsed = new URL(action)
  } catch {
    throw new Error('Invalid handoff target URL.')
  }
  if (
    parsed.protocol !== 'https:'
    || parsed.username !== ''
    || parsed.password !== ''
    || parsed.href !== `${parsed.origin}/login/handoff`
  ) {
    throw new Error('Handoff target must be an https:// origin ending in /login/handoff.')
  }

  const form = document.createElement('form')
  form.method = 'POST'
  form.action = parsed.href
  form.enctype = 'application/x-www-form-urlencoded'
  form.hidden = true
  const input = document.createElement('input')
  input.type = 'hidden'
  input.name = 'token'
  input.value = cleanToken
  form.appendChild(input)
  document.body.appendChild(form)
  form.submit()
  form.remove()
}

/**
 * `/login/open#TOKEN`, the link a billing program opens: takes the one-time token out of the address
 * and signs in with it.
 */
export function HandoffLanding() {
  const { t } = useI18n()
  const [token] = useState(() => window.location.hash.slice(1))
  const complete = /^[A-Za-z0-9_-]{43}$/.test(token)

  useEffect(() => {
    if (!complete || !window.location.hash) return
    window.history.replaceState(null, '', window.location.pathname)
    submitCrossPanelHandoff(`${window.location.origin}/login/handoff`, token)
  }, [complete, token])

  return (
    <AuthLayout title={t('auth.handoffTitle')}>
      <div className="space-y-4">
        {complete ? (
          <p className="text-[14px] leading-[22px] text-text-2">{t('auth.handoffInProgress')}</p>
        ) : (
          <ErrorState title={t('auth.handoffFailed')} />
        )}
        <Link to="/login" className="ds-btn ds-btn--primary ds-btn--lg w-full">
          {t('auth.signInButton')}
        </Link>
      </div>
    </AuthLayout>
  )
}
export default HandoffLanding
