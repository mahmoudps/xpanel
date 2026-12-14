import { Link, useSearchParams } from 'react-router'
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

export function HandoffLanding() {
  const { t } = useI18n()
  const [searchParams] = useSearchParams()
  const failed = searchParams.get('handoff') === 'failed' || searchParams.get('status') === 'failed'

  return (
    <AuthLayout title={t('auth.handoffTitle')}>
      <div className="space-y-4">
        {failed ? (
          <ErrorState message={t('auth.handoffFailed')} />
        ) : (
          <p className="m-0 text-[14px] leading-[22px] text-text-2">{t('auth.handoffInProgress')}</p>
        )}
        <Link to="/login" className="ds-btn ds-btn--primary ds-btn--lg w-full">
          {t('auth.signInButton')}
        </Link>
      </div>
    </AuthLayout>
  )
}
export default HandoffLanding
