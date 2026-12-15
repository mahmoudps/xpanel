import { RefreshCw, Wrench } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'

type HealthState = 'ok' | 'problem' | 'unavailable'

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

const CHECK_LABELS: Readonly<Record<string, { readonly en: string; readonly ar: string }>> = {
  status: { en: 'Account status', ar: 'حالة الحساب' },
  plan: { en: 'Plan assignment', ar: 'تعيين الخطة' },
  disk: { en: 'Disk usage & quota', ar: 'استخدام القرص والحصة' },
  'system-user': { en: 'System user', ar: 'مستخدم النظام' },
  home: { en: 'Home directory', ar: 'المجلد الرئيسي' },
  mailboxes: { en: 'Mailboxes', ar: 'صناديق البريد' },
  certificates: { en: 'Certificates', ar: 'الشهادات' },
  dns: { en: 'DNS zones', ar: 'مناطق DNS' },
  php: { en: 'PHP version & handler', ar: 'إصدار ومعالج PHP' },
}

const FIX_LINKS: Readonly<Record<string, { readonly to: string; readonly en: string; readonly ar: string }>> = {
  suspended: { to: '/whm/accounts', en: 'Review in Accounts', ar: 'مراجعة في الحسابات' },
  plan_missing: { to: '/whm/plans', en: 'Review Plans', ar: 'مراجعة الخطط' },
  feature_list_missing: { to: '/whm/plans/features', en: 'Review Feature lists', ar: 'مراجعة قوائم المزايا' },
  over_quota: { to: '/whm/plans', en: 'Review quota', ar: 'مراجعة الحصة' },
  certificates: { to: '/whm/ssl', en: 'Manage SSL/TLS', ar: 'إدارة الشهادات' },
  dns: { to: '/whm/dns', en: 'Manage DNS zones', ar: 'إدارة مناطق DNS' },
  php: { to: '/whm/software/php', en: 'Review PHP versions', ar: 'مراجعة إصدارات PHP' },
}

export default function AccountHealthPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [rows, setRows] = useState<readonly AccountHealthRow[]>([])
  const [observedAt, setObservedAt] = useState<string | null>(null)
  const [hostState, setHostState] = useState<'read' | 'unavailable'>('read')
  const [filter, setFilter] = useState<'all' | 'problem' | 'unavailable' | 'ok'>('all')
  const [selectedAccount, setSelectedAccount] = useState<AccountHealthRow | null>(null)

  const [repairAccounts, setRepairAccounts] = useState<readonly string[] | null>(null)
  const [repairPreview, setRepairPreview] = useState<unknown>(null)
  const [fixOwnership, setFixOwnership] = useState(true)
  const [fixRerender, setFixRerender] = useState(false)
  const [repairing, setRepairing] = useState(false)

  const runHealthCheck = useCallback(async (usernames?: readonly string[]) => {
    setChecking(true)
    setError(null)
    try {
      if (usernames && usernames.length > 0) {
        const nextMap = new Map(rows.map(r => [r.username, r]))
        for (let i = 0; i < usernames.length; i += 50) {
          const chunk = usernames.slice(i, i + 50)
          const q = chunk.map(u => `username=${encodeURIComponent(u)}`).join('&')
          const report = await apiGet<HealthReport>(`/api/accounts/health?${q}`)
          setObservedAt(report.observedAt)
          setHostState(report.host)
          for (const acc of report.accounts) nextMap.set(acc.username, acc)
        }
        setRows([...nextMap.values()])
      } else {
        const first = await apiGet<HealthReport>('/api/accounts/health')
        setObservedAt(first.observedAt)
        setHostState(first.host)
        const accList = [...first.accounts]
        for (let i = 0; i < first.pending.length; i += 50) {
          const chunk = first.pending.slice(i, i + 50)
          const q = chunk.map(u => `username=${encodeURIComponent(u)}`).join('&')
          const next = await apiGet<HealthReport>(`/api/accounts/health?${q}`)
          accList.push(...next.accounts)
        }
        setRows(accList)
      }
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setChecking(false)
      setLoading(false)
    }
  }, [locale, rows])

  useEffect(() => {
    void runHealthCheck()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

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
      const preview = await apiPost<unknown>('/api/accounts/repair/preview', { accounts: names })
      setRepairPreview(preview)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Repair preview unavailable', 'تعذر معاينة الإصلاح'),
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
      await apiPost('/api/accounts/repair/run', { accounts: repairAccounts, fixes })
      pushToast({
        title: bi(locale, 'Repair submitted', 'تم إرسال طلب الإصلاح'),
        description: repairAccounts.join(', '),
        tone: 'ok',
      })
      setRepairAccounts(null)
      await runHealthCheck(repairAccounts)
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Repair failed', 'تعذر تشغيل الإصلاح'),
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
      header: bi(locale, 'Account', 'الحساب'),
      sortValue: row => row.username,
      mobileRole: 'primary',
      cell: row => (
        <button
          type="button"
          onClick={() => setSelectedAccount(row)}
          className="font-mono font-semibold text-accent hover:underline cursor-pointer text-start"
        >
          <Bdi>{row.username}</Bdi>
        </button>
      ),
    },
    {
      id: 'domain',
      header: bi(locale, 'Primary domain', 'النطاق الرئيسي'),
      sortValue: row => row.primaryDomain,
      mobileRole: 'secondary',
      cell: row => <span className="font-mono text-[13px]"><Bdi>{row.primaryDomain}</Bdi></span>,
    },
    {
      id: 'problems',
      header: bi(locale, 'Problems', 'المشكلات'),
      sortValue: row => row.problems,
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.problems > 0 ? 'bad' : row.unavailable > 0 ? 'warn' : 'ok'}
          label={
            row.problems > 0
              ? bi(locale, `${formatNumber(row.problems, locale)} problems`, `${formatNumber(row.problems, locale)} مشكلات`)
              : row.unavailable > 0
                ? bi(locale, `${formatNumber(row.unavailable, locale)} unverified`, `${formatNumber(row.unavailable, locale)} غير متحقق`)
                : bi(locale, 'Healthy', 'سليم')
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
          label={row.status === 'active' ? t('common.active') : bi(locale, 'Suspended', 'معلّق')}
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" onClick={() => setSelectedAccount(row)}>
            {t('common.details')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => { void runHealthCheck([row.username]) }}
            disabled={checking}
          >
            {bi(locale, 'Recheck', 'إعادة فحص')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, checking, runHealthCheck])

  const bulkActions = useMemo<DataTableBulkAction<AccountHealthRow>[]>(() => [
    {
      id: 'recheck',
      label: bi(locale, 'Recheck selected', 'إعادة فحص المحدد'),
      variant: 'secondary',
      onAction: (selected) => { void runHealthCheck(selected.map(s => s.username)) },
    },
    {
      id: 'repair',
      label: bi(locale, 'Repair selected', 'إصلاح المحدد'),
      variant: 'secondary',
      onAction: (selected) => { void openRepairPreview(selected) },
    },
  ], [locale, runHealthCheck, openRepairPreview])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={hostState === 'unavailable' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={{
          label: bi(locale, 'Check again', 'فحص مجددًا'),
          icon: <RefreshCw className="size-4" />,
          disabled: checking,
          onClick: () => { void runHealthCheck() },
        }}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void runHealthCheck()} />}

      {loading ? (
        <TableSkeleton rows={6} columns={4} />
      ) : (
        <DataTable
          rows={filteredRows}
          columns={columns}
          getRowId={row => row.username}
          getRowLabel={row => row.username}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={bi(locale, 'Search account or domain...', 'ابحث بالحساب أو النطاق...')}
          searchMatcher={(row, q) =>
            row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-3">
              {observedAt && (
                <span className="text-[12px] leading-[18px] text-muted" data-ds-ts="true">
                  <Bdi>{formatDateTime(observedAt, locale)}</Bdi>
                </span>
              )}
              <div className="w-44">
                <Select
                  ariaLabel={t('common.filter')}
                  value={filter}
                  onValueChange={v => setFilter(v as typeof filter)}
                  options={[
                    { value: 'all', label: bi(locale, 'All accounts', 'كل الحسابات') },
                    { value: 'problem', label: bi(locale, 'With problems', 'بها مشكلات') },
                    { value: 'unavailable', label: bi(locale, 'Unverified checks', 'فحوصات غير متحققة') },
                    { value: 'ok', label: bi(locale, 'Healthy', 'سليمة') },
                  ]}
                />
              </div>
            </div>
          }
          emptyTitle={bi(locale, 'No accounts checked', 'لا توجد حسابات مفحوصة')}
          emptyDescription={bi(locale, 'Run a read-only check to inspect account health.', 'شغّل الفحص للقراءة فقط لفحص صحة الحسابات.')}
        />
      )}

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
                {bi(locale, 'Repair account', 'إصلاح الحساب')}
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
                    <h2 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                      {label ? bi(locale, label.en, label.ar) : check.id}
                    </h2>
                    <StatusBadge
                      tone={check.state === 'ok' ? 'ok' : check.state === 'problem' ? 'bad' : 'warn'}
                      label={
                        check.state === 'ok'
                          ? bi(locale, 'Healthy', 'سليم')
                          : check.state === 'problem'
                            ? bi(locale, 'Problem', 'مشكلة')
                            : bi(locale, 'Unverified', 'غير متحقق')
                      }
                    />
                  </div>
                  <p className="m-0 text-[13px] leading-[20px] text-text-2">
                    <Bdi>{check.reason}</Bdi>
                  </p>
                  {check.evidence && (
                    <pre className="m-0 p-2 rounded-control bg-code text-code-text text-[12px] leading-[18px] overflow-x-auto" dir="ltr">
                      {check.evidence}
                    </pre>
                  )}
                  {check.items && check.items.length > 0 && (
                    <ul className="m-0 ps-4 space-y-1 text-[13px] leading-[20px]">
                      {check.items.map(item => (
                        <li key={item.name} className="flex items-center justify-between gap-2">
                          <Bdi className="font-mono">{item.name}</Bdi>
                          <StatusBadge
                            tone={item.state === 'ok' ? 'ok' : item.state === 'problem' ? 'bad' : 'warn'}
                            label={item.reason}
                          />
                        </li>
                      ))}
                    </ul>
                  )}
                  {fix && (
                    <div>
                      <Link to={fix.to} className="text-[13px] font-semibold text-accent hover:underline">
                        {bi(locale, fix.en, fix.ar)}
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
        title={bi(locale, 'Account repair', 'إصلاح الحسابات')}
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
              {bi(locale, 'Run repair', 'تشغيل الإصلاح')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          {repairPreview !== null && (
            <pre className="m-0 p-3 rounded-control bg-code text-code-text text-[12px] leading-[18px] max-h-48 overflow-auto" dir="ltr">
              {JSON.stringify(repairPreview, null, 2)}
            </pre>
          )}
          <label className="flex items-center gap-3 min-h-[44px] sm:min-h-0 cursor-pointer text-[14px] leading-[22px]">
            <input
              type="checkbox"
              checked={fixOwnership}
              onChange={e => setFixOwnership(e.target.checked)}
              className="size-4 accent-accent cursor-pointer"
            />
            <span>{bi(locale, 'Repair file and home directory ownership', 'إصلاح ملكية الملفات والمجلد الرئيسي')}</span>
          </label>
          <label className="flex items-center gap-3 min-h-[44px] sm:min-h-0 cursor-pointer text-[14px] leading-[22px]">
            <input
              type="checkbox"
              checked={fixRerender}
              onChange={e => setFixRerender(e.target.checked)}
              className="size-4 accent-accent cursor-pointer"
            />
            <span>{bi(locale, 'Re-render web, PHP, quota, and cgroup configuration', 'إعادة توليد إعدادات الويب وPHP والحصص والموارد')}</span>
          </label>
        </div>
      </Dialog>
    </div>
  )
}
