import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  ErrorState,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorMessage } from './shared.tsx'

interface DemoAccount {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly status: 'active' | 'suspended'
}

interface DemoModeView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly accountIds: readonly string[] | null
  readonly revision: string
  readonly accounts: readonly DemoAccount[]
}

/** The accounts whose users may look at everything and change nothing. */
export function DemoModeSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<DemoModeView>('/api/server/demo-mode', { signal }))
  const [change, setChange] = useState<{ readonly on: boolean; readonly accounts: readonly DemoAccount[] } | null>(null)
  const demo = useMemo(() => new Set(data?.accountIds ?? []), [data])

  const columns = useMemo<DataTableColumn<DemoAccount>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      sortValue: row => row.username,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <Bdi className="font-mono font-semibold text-text">{row.username}</Bdi>
          <div className="text-[12px] text-muted wrap-anywhere"><Bdi className="font-mono">{row.primaryDomain}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'demo',
      header: bi(locale, 'Demo mode', 'الوضع التجريبي'),
      sortValue: row => (demo.has(row.id) ? 0 : 1),
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={demo.has(row.id) ? 'info' : 'neutral'}
          label={demo.has(row.id) ? bi(locale, 'On, read only', 'مفعّل، للقراءة فقط') : bi(locale, 'Off', 'متوقف')}
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        const on = !demo.has(row.id)
        const label = on ? bi(locale, 'Turn on', 'تفعيل') : bi(locale, 'Turn off', 'إيقاف')
        return (
          <Button size="sm" variant="secondary" aria-label={`${label}: ${row.username}`} onClick={() => setChange({ on, accounts: [row] })}>
            {label}
          </Button>
        )
      },
    },
  ], [locale, t, demo])

  if (error && !data) {
    const info = extractErrorMessage(error, locale)
    return <ErrorState message={info.message} unknownOutcome={info.unknownOutcome} onRetry={() => void reload()} />
  }
  if (loading && !data) return <TableSkeleton rows={6} columns={3} />
  if (data?.state === 'invalid') {
    return (
      <ErrorState
        message={bi(locale, 'The saved demo mode list is damaged. It needs a review on the server before it can change.', 'قائمة الوضع التجريبي المحفوظة تالفة، وتحتاج إلى مراجعة على الخادم قبل تعديلها.')}
        onRetry={() => void reload()}
      />
    )
  }

  return (
    <>
      <DataTable
        rows={data?.accounts ?? []}
        columns={columns}
        getRowId={row => row.id}
        getRowLabel={row => row.username}
        searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
        selectable
        bulkActions={[
          { id: 'demo-on', label: bi(locale, 'Turn on demo mode', 'تفعيل الوضع التجريبي'), onAction: accounts => setChange({ on: true, accounts }) },
          { id: 'demo-off', label: bi(locale, 'Turn off demo mode', 'إيقاف الوضع التجريبي'), onAction: accounts => setChange({ on: false, accounts }) },
        ]}
        emptyTitle={bi(locale, 'No accounts', 'لا توجد حسابات')}
        emptyDescription={bi(locale, 'Create a hosting account first.', 'أنشئ حساب استضافة أولًا.')}
      />
      <ConfirmDialog
        open={change !== null}
        onOpenChange={(open) => { if (!open) setChange(null) }}
        title={change?.on ? bi(locale, 'Turn on demo mode', 'تفعيل الوضع التجريبي') : bi(locale, 'Turn off demo mode', 'إيقاف الوضع التجريبي')}
        description={change?.on
          ? bi(locale, 'Users of these accounts can open every page but cannot change anything. Their sites and mail keep working.', 'يستطيع مستخدمو هذه الحسابات فتح كل الصفحات دون تغيير أي شيء، وتستمر مواقعهم وبريدهم في العمل.')
          : bi(locale, 'Users of these accounts can make changes again.', 'يستطيع مستخدمو هذه الحسابات إجراء التغييرات مجددًا.')}
        targetLabel={change?.accounts.map(account => account.username).join(', ')}
        confirmLabel={change?.on ? bi(locale, 'Turn on', 'تفعيل') : bi(locale, 'Turn off', 'إيقاف')}
        onConfirm={async () => {
          if (!change || !data) return
          const next = new Set(data.accountIds ?? [])
          for (const { id } of change.accounts) {
            if (change.on) next.add(id)
            else next.delete(id)
          }
          const listed = new Set(data.accounts.map(account => account.id))
          await apiPut('/api/server/demo-mode', { accountIds: [...next].filter(id => listed.has(id)), expectedRevision: data.revision })
          pushToast({ title: bi(locale, 'Demo mode updated', 'تم تحديث الوضع التجريبي'), tone: 'ok' })
          await reload()
        }}
      />
    </>
  )
}
