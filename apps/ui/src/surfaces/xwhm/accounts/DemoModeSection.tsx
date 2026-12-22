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
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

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
  const { locale } = useI18n()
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
        title: translate(locale, 'xwhmAccounts.demoModeSection.demoModeUpdated'),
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
      header: translate(locale, 'xwhmAccounts.common.account'),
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
      header: translate(locale, 'xwhmAccounts.demoModeSection.demoMode'),
      sortValue: row => (demo.has(row.id) ? 0 : 1),
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={demo.has(row.id) ? 'info' : 'neutral'}
          label={demo.has(row.id) ? translate(locale, 'xwhmAccounts.demoModeSection.readOnly') : translate(locale, 'xwhmAccounts.demoModeSection.off')}
        />
      ),
    },
  ], [locale, demo])

  const rowActions = useMemo<RowAction<DemoAccount>[]>(() => [
    {
      id: 'switch',
      action: (row) => {
        const on = !demo.has(row.id)
        const label = on ? translate(locale, 'xwhmAccounts.demoModeSection.turn') : translate(locale, 'xwhmAccounts.demoModeSection.turnOff')
        return (
          <Button size="sm" variant="secondary" aria-label={`${label}: ${row.username}`} onClick={() => void change(on, [row])}>
            {label}
          </Button>
        )
      },
    },
  ], [locale, demo, change])

  if (error && !data) {
    const info = extractErrorMessage(error, locale)
    return <ErrorState message={info.message} unknownOutcome={info.unknownOutcome} onRetry={() => void reload()} />
  }
  if (loading && !data) return <TableSkeleton rows={6} columns={3} />
  if (data?.state === 'invalid') {
    return (
      <ErrorState
        message={translate(locale, 'xwhmAccounts.demoModeSection.savedDemoModeListDamaged')}
        onRetry={() => void reload()}
      />
    )
  }

  return (
    <DataTable
      rows={data?.accounts ?? []}
      columns={columns}
      rowActions={rowActions}
      getRowId={row => row.id}
      getRowLabel={row => row.username}
      searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
      selectable
      bulkActions={[
        { id: 'demo-on', label: translate(locale, 'xwhmAccounts.demoModeSection.turnDemoMode'), onAction: accounts => { void change(true, accounts) } },
        { id: 'demo-off', label: translate(locale, 'xwhmAccounts.demoModeSection.turnOffDemoMode'), onAction: accounts => { void change(false, accounts) } },
      ]}
      emptyTitle={translate(locale, 'xwhmAccounts.demoModeSection.noAccounts')}
      emptyDescription={translate(locale, 'xwhmAccounts.demoModeSection.createHostingAccountFirst')}
    />
  )
}
