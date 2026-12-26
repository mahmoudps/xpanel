import { RefreshCw, Wrench } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  CutNotice,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { DemoModeSection } from './DemoModeSection.tsx'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

type HealthState = 'ok' | 'problem' | 'unavailable'

interface RepairPreview {
  readonly accounts: readonly { readonly username: string; readonly ownership: HealthState; readonly sample: string | null }[]
}

interface RepairRun {
  readonly accounts: number
  readonly job: { readonly id: string; readonly kind: string; readonly status: string } | null
  readonly reconcile: string | null
}

interface HealthItem {
  readonly name: string
  readonly state: HealthState
  readonly reason: string
  readonly evidence: string
}

interface HealthCheck {
  readonly id: string
  readonly state: HealthState
  readonly reason: string
  readonly evidence: string
  readonly items?: readonly HealthItem[]
  readonly omitted?: number
}

interface AccountHealthRow {
  readonly username: string
  readonly primaryDomain: string
  readonly status: 'active' | 'suspended' | 'terminating'
  readonly problems: number
  readonly unavailable: number
  readonly checks: readonly HealthCheck[]
}

interface HealthReport {
  readonly observedAt: string
  readonly host: 'read' | 'unavailable'
  readonly accounts: readonly AccountHealthRow[]
  readonly pending: readonly string[]
  readonly truncated: boolean
}

const CHECK_LABELS: Readonly<Record<string, string>> = {
  status: 'xwhmAccounts.accountHealth.checkLabels.status',
  plan: 'xwhmAccounts.accountHealth.checkLabels.plan',
  disk: 'xwhmAccounts.accountHealth.checkLabels.disk',
  'system-user': 'xwhmAccounts.accountHealth.checkLabels.systemUser',
  home: 'xwhmAccounts.accountHealth.checkLabels.home',
  mailboxes: 'xwhmAccounts.accountHealth.checkLabels.mailboxes',
  certificates: 'xwhmAccounts.accountHealth.checkLabels.certificates',
  dns: 'xwhmAccounts.accountHealth.checkLabels.dns',
  php: 'xwhmAccounts.accountHealth.checkLabels.php',
  services: 'xwhmAccounts.accountHealth.checkLabels.services',
}

const FIX_LINKS: Readonly<Record<string, { readonly to: string; readonly label: string }>> = {
  suspended: { to: '/whm/accounts', label: 'xwhmAccounts.accountHealth.fixLinks.suspended' },
  plan_missing: { to: '/whm/plans', label: 'xwhmAccounts.accountHealth.fixLinks.planMissing' },
  feature_list_missing: { to: '/whm/plans/features', label: 'xwhmAccounts.accountHealth.fixLinks.featureListMissing' },
  limit_not_in_force: { to: '/whm/server/setup', label: 'xwhmAccounts.accountHealth.fixLinks.diskQuotas' },
  over_quota: { to: '/whm/plans', label: 'xwhmAccounts.accountHealth.fixLinks.overQuota' },
  certificates: { to: '/whm/ssl', label: 'xwhmAccounts.accountHealth.fixLinks.certificates' },
  dns: { to: '/whm/dns', label: 'xwhmAccounts.accountHealth.fixLinks.dns' },
  php: { to: '/whm/software/php', label: 'xwhmAccounts.accountHealth.fixLinks.php' },
}

/** How long a page waits before it asks a busy server again for the checks it left out. */
const HOST_RETRY_MS = 30_000

export default function AccountHealthPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const [checking, setChecking] = useState(false)
  const [checkError, setCheckError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [filter, setFilter] = useState<'all' | 'problem' | 'unavailable' | 'ok'>('all')
  const [selectedAccount, setSelectedAccount] = useState<AccountHealthRow | null>(null)

  const [repairAccounts, setRepairAccounts] = useState<readonly string[] | null>(null)
  const [repairPreview, setRepairPreview] = useState<RepairPreview | null>(null)
  const [fixOwnership, setFixOwnership] = useState(true)
  const [fixRerender, setFixRerender] = useState(false)
  const [repairing, setRepairing] = useState(false)

  const { data, loading, error: loadError, reload } = useLiveResource(async (signal) => {
    const first = await apiGet<HealthReport>('/api/accounts/health', { signal })
    const accounts = [...first.accounts]
    let host = first.host
    for (let i = 0; i < first.pending.length; i += 50) {
      const chunk = first.pending.slice(i, i + 50)
      const q = chunk.map(u => `username=${encodeURIComponent(u)}`).join('&')
      const next = await apiGet<HealthReport>(`/api/accounts/health?${q}`, { signal })
      accounts.push(...next.accounts)
      if (next.host === 'unavailable') host = next.host
    }
    return { accounts, observedAt: first.observedAt, host }
  })

  // Rechecks of chosen accounts apply on top of the full report they were run against; a newer full report replaces them.
  const [recheck, setRecheck] = useState<{
    readonly base: typeof data
    readonly accounts: ReadonlyMap<string, AccountHealthRow>
    readonly observedAt: string | null
    readonly host: 'read' | 'unavailable'
  } | null>(null)
  const currentRecheck = recheck && recheck.base === data ? recheck : null
  const rows = useMemo<readonly AccountHealthRow[]>(() => {
    const merged = new Map((data?.accounts ?? []).map(r => [r.username, r]))
    for (const [username, row] of currentRecheck?.accounts ?? []) merged.set(username, row)
    return [...merged.values()]
  }, [data, currentRecheck])
  const observedAt = currentRecheck ? currentRecheck.observedAt : (data?.observedAt ?? null)
  const hostState = currentRecheck?.host ?? data?.host ?? 'read'
  // A busy server leaves its own checks out of a report that is otherwise good: read again until they are there.
  useEffect(() => {
    if (hostState !== 'unavailable') return
    const timer = window.setTimeout(() => { void reload() }, HOST_RETRY_MS)
    return () => window.clearTimeout(timer)
  }, [data, hostState, reload])
  const error = checkError ?? (loadError ? extractErrorMessage(loadError, locale) : null)

  const runHealthCheck = useCallback(async (usernames?: readonly string[]) => {
    setChecking(true)
    setCheckError(null)
    try {
      if (usernames && usernames.length > 0) {
        const nextMap = new Map(currentRecheck?.accounts ?? [])
        let nextObservedAt = observedAt
        let nextHost = hostState
        for (let i = 0; i < usernames.length; i += 50) {
          const chunk = usernames.slice(i, i + 50)
          const q = chunk.map(u => `username=${encodeURIComponent(u)}`).join('&')
          const report = await apiGet<HealthReport>(`/api/accounts/health?${q}`)
          nextObservedAt = report.observedAt
          nextHost = report.host
          for (const acc of report.accounts) nextMap.set(acc.username, acc)
        }
        setRecheck({ base: data, accounts: nextMap, observedAt: nextObservedAt, host: nextHost })
      } else {
        await reload()
      }
    } catch (err) {
      setCheckError(extractErrorMessage(err, locale))
    } finally {
      setChecking(false)
    }
  }, [locale, data, currentRecheck, observedAt, hostState, reload])

  const filteredRows = useMemo(() => {
    return rows.filter((r) => {
      if (filter === 'problem') return r.problems > 0
      if (filter === 'unavailable') return r.problems === 0 && r.unavailable > 0
      if (filter === 'ok') return r.problems === 0 && r.unavailable === 0
      return true
    })
  }, [rows, filter])

  const openRepairPreview = useCallback(async (selected: readonly AccountHealthRow[]) => {
    const names = selected.map(s => s.username)
    setRepairAccounts(names)
    setRepairPreview(null)
    setFixOwnership(true)
    setFixRerender(false)
    try {
      const preview = await apiPost<RepairPreview>('/api/accounts/repair/preview', { accounts: names })
      setRepairPreview(preview)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.accountHealth.repairPreviewUnavailable'),
        description: info.message,
        tone: 'warn',
      })
    }
  }, [locale, pushToast])

  const runRepair = async () => {
    if (!repairAccounts || repairing) return
    const fixes: ('ownership' | 'rerender')[] = []
    if (fixOwnership) fixes.push('ownership')
    if (fixRerender) fixes.push('rerender')
    if (fixes.length === 0) return
    setRepairing(true)
    try {
      const res = await apiPost<RepairRun>('/api/accounts/repair/run', { accounts: repairAccounts, fixes })
      pushToast({
        title: res.job
          ? translate(locale, 'xwhmAccounts.accountHealth.ownershipRepairQueued')
          : translate(locale, 'xwhmAccounts.accountHealth.configurationRerendered'),
        description: res.job
          ? translate(locale, 'xwhmAccounts.accountHealth.jobIdChecksOwnershipAgain', { id: res.job.id })
          : repairAccounts.join(', '),
        tone: 'ok',
      })
      setRepairAccounts(null)
      await runHealthCheck(repairAccounts)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.accountHealth.repairFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setRepairing(false)
    }
  }

  const columns = useMemo<DataTableColumn<AccountHealthRow>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmAccounts.common.account'),
      sortValue: row => row.username,
      mobileRole: 'primary',
      cell: row => (
        <button
          type="button"
          onClick={() => setSelectedAccount(row)}
          className="font-mono font-semibold text-accent hover:underline cursor-pointer text-start max-sm:-my-3 max-sm:py-3"
        >
          <Bdi>{row.username}</Bdi>
        </button>
      ),
    },
    {
      id: 'domain',
      header: translate(locale, 'xwhmAccounts.common.primaryDomain'),
      sortValue: row => row.primaryDomain,
      mobileRole: 'secondary',
      cell: row => <span className="font-mono text-[13px]"><Bdi>{row.primaryDomain}</Bdi></span>,
    },
    {
      id: 'problems',
      header: translate(locale, 'xwhmAccounts.accountHealth.problems'),
      sortValue: row => row.problems,
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.problems > 0 ? 'bad' : row.unavailable > 0 ? 'warn' : 'ok'}
          label={
            row.problems > 0
              ? translate(locale, 'xwhmAccounts.accountHealth.problemsProblems', { problems: formatNumber(row.problems, locale) })
              : row.unavailable > 0
                ? translate(locale, 'xwhmAccounts.accountHealth.unavailableUnverified', { unavailable: formatNumber(row.unavailable, locale) })
                : translate(locale, 'xwhmAccounts.accountHealth.healthy')
          }
        />
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      sortValue: row => row.status,
      cell: row => (
        <StatusBadge
          tone={row.status === 'active' ? 'ok' : 'warn'}
          label={row.status === 'active' ? t('common.active') : translate(locale, 'xwhmAccounts.common.suspended')}
        />
      ),
    },
  ], [locale, t])

  const rowActions = useMemo<RowAction<AccountHealthRow>[]>(() => [
    {
      id: 'details',
      action: row => (
        <Button variant="secondary" size="sm" onClick={() => setSelectedAccount(row)}>
          {t('common.details')}
        </Button>
      ),
    },
    {
      id: 'recheck',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          onClick={() => { void runHealthCheck([row.username]) }}
          disabled={checking}
        >
          {translate(locale, 'xwhmAccounts.accountHealth.recheck')}
        </Button>
      ),
    },
  ], [locale, t, checking, runHealthCheck])

  const bulkActions = useMemo<DataTableBulkAction<AccountHealthRow>[]>(() => [
    {
      id: 'recheck',
      label: translate(locale, 'xwhmAccounts.accountHealth.recheckSelected'),
      variant: 'secondary',
      onAction: (selected) => { void runHealthCheck(selected.map(s => s.username)) },
    },
    {
      id: 'repair',
      label: translate(locale, 'xwhmAccounts.accountHealth.repairSelected'),
      variant: 'secondary',
      onAction: (selected) => { void openRepairPreview(selected) },
    },
  ], [locale, runHealthCheck, openRepairPreview])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const health = (
    <div className="space-y-4">
      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void runHealthCheck()} />}

      {loading ? (
        <TableSkeleton rows={6} columns={4} />
      ) : (
        <DataTable
          rows={filteredRows}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.username}
          getRowLabel={row => row.username}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={translate(locale, 'xwhmAccounts.common.searchAccountDomain')}
          searchMatcher={(row, q) =>
            row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-3">
              {observedAt && (
                <span className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                  <Bdi>{formatDateTime(observedAt, locale)}</Bdi>
                </span>
              )}
              <Select
                ariaLabel={t('common.filter')}
                value={filter}
                onValueChange={v => setFilter(v as typeof filter)}
                options={[
                  { value: 'all', label: translate(locale, 'xwhmAccounts.common.allAccounts') },
                  { value: 'problem', label: translate(locale, 'xwhmAccounts.accountHealth.problemsLabel') },
                  { value: 'unavailable', label: translate(locale, 'xwhmAccounts.accountHealth.unverifiedChecks') },
                  { value: 'ok', label: translate(locale, 'xwhmAccounts.accountHealth.healthyLabel') },
                ]}
              />
            </div>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.accountHealth.noAccountsChecked')}
          emptyDescription={translate(locale, 'xwhmAccounts.accountHealth.runReadonlyCheckInspectAccount')}
        />
      )}
    </div>
  )

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={hostState === 'unavailable' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={{
          label: translate(locale, 'xwhmAccounts.accountHealth.checkAgain'),
          icon: <RefreshCw className="size-4" />,
          disabled: checking,
          onClick: () => { void runHealthCheck() },
        }}
      />

      <Tabs
        defaultValue="health"
        items={[
          { value: 'health', label: translate(locale, 'xwhmAccounts.accountHealth.health'), content: health },
          { value: 'demo', label: translate(locale, 'xwhmAccounts.accountHealth.demoAccounts'), content: <DemoModeSection /> },
        ]}
      />

      <Drawer
        open={selectedAccount !== null}
        onOpenChange={(open) => { if (!open) setSelectedAccount(null) }}
        title={selectedAccount ? selectedAccount.username : ''}
        description={selectedAccount?.primaryDomain}
        footer={
          selectedAccount && (
            <>
              <Button
                variant="secondary"
                leadingIcon={<Wrench className="size-4" />}
                onClick={() => {
                  const target = selectedAccount
                  setSelectedAccount(null)
                  void openRepairPreview([target])
                }}
              >
                {translate(locale, 'xwhmAccounts.accountHealth.repairAccount')}
              </Button>
              <Button variant="primary" onClick={() => setSelectedAccount(null)}>
                {t('common.close')}
              </Button>
            </>
          )
        }
      >
        {selectedAccount && (
          <div className="space-y-4">
            {selectedAccount.checks.map((check) => {
              const label = CHECK_LABELS[check.id]
              const fix = check.state === 'problem' ? (FIX_LINKS[check.reason] ?? FIX_LINKS[check.id]) : undefined
              return (
                <div key={check.id} className="rounded-control border border-line bg-subtle p-4 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="text-[16px] leading-[24px] font-semibold text-text">
                      {label ? translate(locale, label) : check.id}
                    </h2>
                    <StatusBadge
                      tone={check.state === 'ok' ? 'ok' : check.state === 'problem' ? 'bad' : 'warn'}
                      label={
                        check.state === 'ok'
                          ? translate(locale, 'xwhmAccounts.accountHealth.healthy')
                          : check.state === 'problem'
                            ? translate(locale, 'xwhmAccounts.accountHealth.problem')
                            : translate(locale, 'xwhmAccounts.accountHealth.unverified')
                      }
                    />
                  </div>
                  <p className="text-[13px] leading-[20px] text-text-2">
                    {translate(locale, `xwhmAccounts.accountHealth.reasons.${check.reason}`)}
                  </p>
                  {check.evidence && (
                    <pre className="p-2 rounded-control bg-code text-code-text text-[12px] leading-[18px] overflow-x-auto" dir="ltr">
                      {check.evidence}
                    </pre>
                  )}
                  {check.items && check.items.length > 0 && (
                    <ul className="ps-4 space-y-1 text-[13px] leading-[20px]">
                      {check.items.map(item => (
                        <li key={item.name} className="flex items-center justify-between gap-2">
                          <Bdi className="font-mono">{item.name}</Bdi>
                          <StatusBadge
                            tone={item.state === 'ok' ? 'ok' : item.state === 'problem' ? 'bad' : 'warn'}
                            label={translate(locale, `xwhmAccounts.accountHealth.reasons.${item.reason}`)}
                          />
                        </li>
                      ))}
                    </ul>
                  )}
                  {check.items && (check.omitted ?? 0) > 0 && <CutNotice shown={check.items.length} />}
                  {fix && (
                    <div>
                      <Link to={fix.to} className="text-[13px] font-semibold text-accent hover:underline">
                        {translate(locale, fix.label)}
                      </Link>
                    </div>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </Drawer>

      <Dialog
        open={repairAccounts !== null}
        onOpenChange={(open) => { if (!open && !repairing) setRepairAccounts(null) }}
        title={translate(locale, 'xwhmAccounts.accountHealth.accountRepair')}
        description={repairAccounts?.join(', ')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRepairAccounts(null)} disabled={repairing}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={repairing}
              disabled={!fixOwnership && !fixRerender}
              onClick={() => void runRepair()}
            >
              {translate(locale, 'xwhmAccounts.accountHealth.runRepair')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          {repairPreview !== null && (
            <ul className="p-0 list-none space-y-2">
              {repairPreview.accounts.map(row => (
                <li key={row.username} className="flex flex-wrap items-center gap-2 text-[14px] leading-[22px]">
                  <Bdi className="font-mono">{row.username}</Bdi>
                  <StatusBadge
                    tone={row.ownership === 'ok' ? 'ok' : 'warn'}
                    label={
                      row.ownership === 'ok'
                        ? translate(locale, 'xwhmAccounts.accountHealth.ownershipCorrect')
                        : row.ownership === 'problem'
                          ? translate(locale, 'xwhmAccounts.accountHealth.wrongOwnerFound')
                          : translate(locale, 'xwhmAccounts.accountHealth.couldNotCheck')
                    }
                  />
                  {row.sample && <Bdi className="font-mono text-[12px] text-muted break-all">{row.sample}</Bdi>}
                </li>
              ))}
            </ul>
          )}
          <label className="flex items-center gap-3 min-h-[44px] sm:min-h-0 cursor-pointer text-[14px] leading-[22px]">
            <input
              type="checkbox"
              checked={fixOwnership}
              onChange={e => setFixOwnership(e.target.checked)}
              className="size-4 accent-accent cursor-pointer"
            />
            <span>{translate(locale, 'xwhmAccounts.accountHealth.repairFileHomeDirectoryOwnership')}</span>
          </label>
          <label className="flex items-center gap-3 min-h-[44px] sm:min-h-0 cursor-pointer text-[14px] leading-[22px]">
            <input
              type="checkbox"
              checked={fixRerender}
              onChange={e => setFixRerender(e.target.checked)}
              className="size-4 accent-accent cursor-pointer"
            />
            <span>{translate(locale, 'xwhmAccounts.accountHealth.rerenderWebPhpQuotaCgroup')}</span>
          </label>
        </div>
      </Dialog>
    </div>
  )
}
