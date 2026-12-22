import { useCallback, useMemo } from 'react'
import {
  Bdi,
  Button,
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
  const demo = useMemo(() => new Set(data?.accountIds ?? []), [data])

  // Writes the list with these accounts on or off, checked against the revision it was read at.
  const write = useCallback(async (view: DemoModeView, on: boolean, accounts: readonly DemoAccount[]) => {
    const next = new Set(view.accountIds ?? [])
    for (const { id } of accounts) {
      if (on) next.add(id)
      else next.delete(id)
    }
    const listed = new Set(view.accounts.map(account => account.id))
    return apiPut<DemoModeView>('/api/server/demo-mode', { accountIds: [...next].filter(id => listed.has(id)), expectedRevision: view.revision })
  }, [])

  // Both directions act at once; the toast's Undo puts the accounts back as they were.
  const change = useCallback(async (on: boolean, accounts: readonly DemoAccount[]) => {
    if (!data) return
    try {
      const saved = await write(data, on, accounts)
      pushToast({
        title: bi(locale, 'Demo mode updated', 'تم تحديث الوضع التجريبي'),
        description: accounts.map(account => account.username).join(', '),
        tone: 'ok',
        onUndo: async () => {
          try {
            await write(saved, !on, accounts)
          } finally {
            await reload()
          }
        },
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      await reload()
    }
  }, [data, locale, pushToast, reload, write])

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
          <Button size="sm" variant="secondary" aria-label={`${label}: ${row.username}`} onClick={() => void change(on, [row])}>
            {label}
          </Button>
        )
      },
    },
  ], [locale, t, demo, change])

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
    <DataTable
      rows={data?.accounts ?? []}
      columns={columns}
      getRowId={row => row.id}
      getRowLabel={row => row.username}
      searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
      selectable
      bulkActions={[
        { id: 'demo-on', label: bi(locale, 'Turn on demo mode', 'تفعيل الوضع التجريبي'), onAction: accounts => { void change(true, accounts) } },
        { id: 'demo-off', label: bi(locale, 'Turn off demo mode', 'إيقاف الوضع التجريبي'), onAction: accounts => { void change(false, accounts) } },
      ]}
      emptyTitle={bi(locale, 'No accounts', 'لا توجد حسابات')}
      emptyDescription={bi(locale, 'Create a hosting account first.', 'أنشئ حساب استضافة أولًا.')}
    />
  )
}
