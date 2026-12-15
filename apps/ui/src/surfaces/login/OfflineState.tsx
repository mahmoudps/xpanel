import { RotateCw } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../../components/Button.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import { AuthLayout } from './AuthLayout.tsx'

export function OfflineState() {
  const { t } = useI18n()
  const { context, refreshContext } = useAuth()
  const [checking, setChecking] = useState(false)

  const handleRetry = async () => {
    setChecking(true)
    try {
      await refreshContext()
    } finally {
      setChecking(false)
    }
  }

  return (
    <AuthLayout title={t('auth.offlineTitle')}>
      <div className="space-y-4">
        <StatusBadge tone="warn" label="503" />
        <p className="m-0 text-[14px] leading-[22px] text-text-2">
          {context.offlineMessage || t('auth.offlineDefault')}
        </p>
        <Button
          variant="primary"
          size="lg"
          loading={checking}
          disabled={checking}
          leadingIcon={<RotateCw className="size-4" />}
          onClick={() => {
            void handleRetry()
          }}
          className="w-full"
        >
          {t('auth.offlineRetry')}
        </Button>
      </div>
    </AuthLayout>
  )
}
export default OfflineState
