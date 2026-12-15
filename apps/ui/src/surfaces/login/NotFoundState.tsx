import { Link } from 'react-router'
import { Card } from '../../components/Card.tsx'
import { PageHeader } from '../../components/PageHeader.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { getDefaultHomeRoute } from '../manifests.ts'
import { AuthLayout } from './AuthLayout.tsx'

export function NotFoundState() {
  const { t } = useI18n()
  const { authenticated, surface } = useAuth()
  const home = authenticated ? getDefaultHomeRoute(surface) : '/login'

  if (!authenticated) {
    return (
      <AuthLayout title={t('auth.notFoundTitle')} subtitle={t('auth.notFoundMessage')}>
        <div className="space-y-4">
          <StatusBadge tone="neutral" label="404" />
          <Link to={home} className="ds-btn ds-btn--primary ds-btn--lg w-full">
            {t('auth.backToSignIn')}
          </Link>
        </div>
      </AuthLayout>
    )
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={t('auth.notFoundTitle')}
        breadcrumbs={[{ label: t('auth.notFoundTitle') }]}
        statusPill={<StatusBadge tone="neutral" label="404" />}
      />
      <Card>
        <p className="m-0 text-[14px] leading-[22px] text-text-2">{t('auth.notFoundMessage')}</p>
        <div className="mt-4">
          <Link to={home} className="ds-btn ds-btn--primary">
            {t('auth.returnHome')}
          </Link>
        </div>
      </Card>
    </div>
  )
}
export default NotFoundState
