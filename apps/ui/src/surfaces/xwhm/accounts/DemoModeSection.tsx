import { useCallback, useMemo, useState } from 'react'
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
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<DemoModeView>('/api/server/demo-mode', { signal }))
  const [turningOn, setTurningOn] = useState<readonly DemoAccount[] | null>(null)
  const demo = useMemo(() => new Set(data?.accountIds ?? []), [data])

  const save = useCallback(async (on: boolean, accounts: readonly DemoAccount[]) => {
    if (!data) return
    const next = new Set(data.accountIds ?? [])
    for (const { id } of accounts) {
      if (on) next.add(id)
      else next.delete(id)
    }
    const listed = new Set(data.accounts.map(account => account.id))
    await apiPut('/api/server/demo-mode', { accountIds: [...next].filter(id => listed.has(id)), expectedRevision: data.revision })
    pushToast({ title: translate(locale, 'xwhmAccounts.demoModeSection.demoModeUpdated'), tone: 'ok' })
    await reload()
  }, [data, locale, pushToast, reload])

  const turnOff = useCallback(async (accounts: readonly DemoAccount[]) => {
    try {
      await save(false, accounts)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }, [locale, pushToast, save])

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
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        const on = !demo.has(row.id)
        const label = on ? translate(locale, 'xwhmAccounts.demoModeSection.turn') : translate(locale, 'xwhmAccounts.demoModeSection.turnOff')
        return (
          <Button size="sm" variant="secondary" aria-label={`${label}: ${row.username}`} onClick={() => { if (on) setTurningOn([row]); else void turnOff([row]) }}>
            {label}
          </Button>
        )
      },
    },
  ], [locale, t, demo, turnOff])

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
    <>
      <DataTable
        rows={data?.accounts ?? []}
        columns={columns}
        getRowId={row => row.id}
        getRowLabel={row => row.username}
        searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
        selectable
        bulkActions={[
          { id: 'demo-on', label: translate(locale, 'xwhmAccounts.demoModeSection.turnDemoMode'), onAction: accounts => setTurningOn(accounts) },
          { id: 'demo-off', label: translate(locale, 'xwhmAccounts.demoModeSection.turnOffDemoMode'), onAction: (accounts) => { void turnOff(accounts) } },
        ]}
        emptyTitle={translate(locale, 'xwhmAccounts.demoModeSection.noAccounts')}
        emptyDescription={translate(locale, 'xwhmAccounts.demoModeSection.createHostingAccountFirst')}
      />
      <ConfirmDialog
        open={turningOn !== null}
        onOpenChange={(open) => { if (!open) setTurningOn(null) }}
        title={translate(locale, 'xwhmAccounts.demoModeSection.turnDemoMode')}
        description={translate(locale, 'xwhmAccounts.demoModeSection.usersAccountsOpenEveryPage')}
        targetLabel={turningOn?.map(account => account.username).join(', ')}
        confirmLabel={translate(locale, 'xwhmAccounts.demoModeSection.turn')}
        onConfirm={() => turningOn ? save(true, turningOn) : undefined}
      />
    </>
  )
}
