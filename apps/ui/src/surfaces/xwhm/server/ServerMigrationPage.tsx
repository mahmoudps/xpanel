import { ArrowRight, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import {
  Button,
  ErrorState,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  Wizard,
  type WizardStep,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

export default function ServerMigrationPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [nodeCount, setNodeCount] = useState(0)
  const [transferExecute, setTransferExecute] = useState(false)

  const loadState = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [nodesRes, transferRes] = await Promise.all([
        apiGet<{ config: { nodes: readonly unknown[] } }>('/api/server/nodes').catch(() => ({ config: { nodes: [] } })),
        apiGet<{ capabilities: { execute: boolean } }>('/api/transfers/sessions').catch(() => ({ capabilities: { execute: false } })),
      ])
      setNodeCount(nodesRes.config.nodes.length)
      setTransferExecute(transferRes.capabilities.execute)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadState()
  }, [loadState])

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'posture',
      title: bi(locale, 'Migration posture & prerequisites', 'جاهزية الترحيل والمتطلبات'),
      description: bi(locale, 'Full bare-metal server migration requires linked nodes and native transfer execution.', 'يتطلب الترحيل الكامل للخادم عقداً مرتبطة وتنفيذ النقل الأصلي.'),
      content: (
        <div className="space-y-4">
          <div className="rounded-control border border-warn-line bg-warn-soft p-4 space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="font-semibold text-text">
                {bi(locale, 'Full server migration is currently unavailable', 'الترحيل الكامل للخادم غير متاح حالياً')}
              </span>
              <StatusBadge tone="warn" label={t('states.unavailable')} />
            </div>
            <p className="m-0 text-[13px] text-text-2">
              {bi(
                locale,
                'Use Transfer Tool for per-account xPanel and cPanel archive migrations, and link peer servers under Server Nodes.',
                'استخدم أداة النقل لترحيل حسابات xPanel أو أرشيفات cPanel، واربط الخوادم النظيرة من صفحة عقد الخوادم.',
              )}
            </p>
          </div>
          <div className="flex flex-wrap gap-3">
            <Link to="/whm/transfers" className="ds-btn ds-btn--primary">
              <span>{bi(locale, 'Open Transfer tool', 'فتح أداة النقل')}</span>
              <ArrowRight className="size-4 rtl:-scale-x-100" aria-hidden="true" />
            </Link>
            <Link to="/whm/server/nodes" className="ds-btn ds-btn--secondary">
              <span>{bi(locale, 'Manage Server nodes', 'إدارة عقد الخوادم')}</span>
            </Link>
          </div>
        </div>
      ),
    },
    {
      id: 'checklist',
      title: bi(locale, 'Readiness checklist', 'قائمة الجاهزية'),
      content: (
        <div className="space-y-3 text-[14px]">
          <div className="flex items-center justify-between rounded-control border border-line p-3">
            <span>{bi(locale, 'Linked peer nodes', 'العقد المرتبطة')}</span>
            <StatusBadge tone={nodeCount > 0 ? 'ok' : 'neutral'} label={formatCount(nodeCount, locale)} />
          </div>
          <div className="flex items-center justify-between rounded-control border border-line p-3">
            <span>{bi(locale, 'Native transfer executor', 'منفّذ النقل الأصلي')}</span>
            <StatusBadge tone={transferExecute ? 'ok' : 'warn'} label={transferExecute ? t('states.verified') : t('states.unavailable')} />
          </div>
        </div>
      ),
    },
  ], [locale, t, nodeCount, transferExecute])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadState()
            },
          },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadState()} />
      ) : loading ? (
        <Skeleton heightClass="h-64" />
      ) : (
        <Wizard
          steps={steps}
          summaryItems={[
            { label: bi(locale, 'Capability state', 'حالة القدرة'), value: <LiveReadState state={capabilityState} /> },
            { label: bi(locale, 'Linked nodes', 'العقد المرتبطة'), value: formatCount(nodeCount, locale) },
          ]}
          submitLabel={bi(locale, 'Unavailable on this server', 'غير متاح على هذا الخادم')}
          submitting
          onSubmit={() => undefined}
        />
      )}
    </div>
  )
}
