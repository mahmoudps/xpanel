import { Play, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  Textarea,
  type WorkspacePageProps,
} from './shared.tsx'

interface CertWorkspaceCert {
  readonly id: string
  readonly accountId: string | null
  readonly username: string | null
  readonly names: readonly string[]
  readonly source: 'acme' | 'upload' | 'self-signed' | string
  readonly challenge: string | null
  readonly notBefore: string | null
  readonly notAfter: string
  readonly autoRenew: boolean
  readonly fingerprintSha256: string | null
  readonly renewedAt: string | null
  readonly assignedDomains: readonly string[]
}

interface CertWorkspaceResponse {
  readonly revision: number
  readonly accounts: readonly { readonly id: string; readonly username: string; readonly status: string }[]
  readonly domains: readonly { readonly id: string; readonly accountId: string; readonly name: string; readonly certificateId: string | null }[]
  readonly certificates: readonly CertWorkspaceCert[]
  readonly capabilities: {
    readonly issue: boolean
    readonly renew: boolean
    readonly install: boolean
    readonly remove: boolean
  }
  readonly renewalScheduler: {
    readonly state: 'active' | 'disabled' | 'unavailable'
    readonly nextRunAt: string | null
    readonly lastRunAt: string | null
    readonly reason: string | null
    readonly renewDays: number | null
  }
}

interface AutoSslResponse {
  readonly revision: string
  readonly policy: {
    readonly enabled: boolean
    readonly renewDays: number
    readonly replaceInvalid: boolean
    readonly adminNotify: 'all' | 'problems' | 'failures' | 'none'
    readonly userNotify: 'all' | 'problems' | 'failures' | 'none'
    readonly excludedAccounts: readonly string[]
    readonly excludedDomains: readonly string[]
  }
  readonly scheduler: CertWorkspaceResponse['renewalScheduler']
  readonly queue: readonly {
    readonly username: string
    readonly domain: string
    readonly reason: string
    readonly trigger: string
    readonly attempts: number
    readonly nextAttemptAt: string
    readonly lastCode: string | null
  }[]
  readonly log: readonly {
    readonly at: string
    readonly trigger: string
    readonly username: string
    readonly domain: string
    readonly result: string
    readonly code: string | null
    readonly message: string
  }[]
}

interface ServerSslStoreResponse {
  readonly directory: string
  readonly keyTypes: readonly string[]
  readonly defaultKeyType: string | null
  readonly keys: readonly { readonly id: string; readonly label: string | null; readonly keyType: string | null; readonly bits: number | null; readonly modifiedAt: string }[]
  readonly csrs: readonly { readonly id: string; readonly label: string | null; readonly commonName: string | null; readonly modifiedAt: string }[]
  readonly certificates: readonly { readonly id: string; readonly label: string | null; readonly commonName: string | null; readonly issuer: string | null; readonly notAfter: string | null; readonly selfSigned: boolean | null; readonly modifiedAt: string }[]
}

const SOON_MS = 30 * 86_400_000

export default function SslCertificatesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [workspace, setWorkspace] = useState<CertWorkspaceResponse | null>(null)
  const [statusFilter, setStatusFilter] = useState<'all' | 'expired' | 'expiring' | 'valid'>('all')
  const [accountFilter, setAccountFilter] = useState('all')

  const [detailCert, setDetailCert] = useState<CertWorkspaceCert | null>(null)
  const [deleteCert, setDeleteCert] = useState<CertWorkspaceCert | null>(null)

  // Issue ACME dialog
  const [issueOpen, setIssueOpen] = useState(false)
  const [issueAccount, setIssueAccount] = useState('')
  const [issueDomain, setIssueDomain] = useState('')
  const [issuing, setIssuing] = useState(false)

  // AutoSSL state (root)
  const [autoSsl, setAutoSsl] = useState<AutoSslResponse | null>(null)
  const [autoSslLoading, setAutoSslLoading] = useState(false)
  const [autoEnabled, setAutoEnabled] = useState(true)
  const [autoRenewDays, setAutoRenewDays] = useState('30')
  const [autoReplaceInvalid, setAutoReplaceInvalid] = useState(false)
  const [autoAdminNotify, setAutoAdminNotify] = useState('problems')
  const [autoUserNotify, setAutoUserNotify] = useState('failures')
  const [autoExcludedAccounts, setAutoExcludedAccounts] = useState('')
  const [autoExcludedDomains, setAutoExcludedDomains] = useState('')
  const [savingAutoSsl, setSavingAutoSsl] = useState(false)
  const [runningAutoSsl, setRunningAutoSsl] = useState(false)

  // Server SSL store (root)
  const [sslStore, setSslStore] = useState<ServerSslStoreResponse | null>(null)
  const [storeLoading, setStoreLoading] = useState(false)

  const loadWorkspace = useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    setError(null)
    try {
      const data = await apiGet<CertWorkspaceResponse>('/api/certificate-workspace', { signal })
      setWorkspace(data)
      setIssueAccount(prev => prev || data.accounts[0]?.username || '')
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  const loadAutoSsl = useCallback(async () => {
    if (!isRoot) return
    setAutoSslLoading(true)
    try {
      const data = await apiGet<AutoSslResponse>('/api/server/sec/autossl')
      setAutoSsl(data)
      setAutoEnabled(data.policy.enabled)
      setAutoRenewDays(String(data.policy.renewDays))
      setAutoReplaceInvalid(data.policy.replaceInvalid)
      setAutoAdminNotify(data.policy.adminNotify)
      setAutoUserNotify(data.policy.userNotify)
      setAutoExcludedAccounts(data.policy.excludedAccounts.join('\n'))
      setAutoExcludedDomains(data.policy.excludedDomains.join('\n'))
    } catch (err) {
      pushToast({ title: bi(locale, 'AutoSSL unavailable', 'تعذر تحميل AutoSSL'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
    } finally {
      setAutoSslLoading(false)
    }
  }, [isRoot, locale, pushToast])

  const loadServerSslStore = useCallback(async () => {
    if (!isRoot) return
    setStoreLoading(true)
    try {
      const data = await apiGet<ServerSslStoreResponse>('/api/server/ssl')
      setSslStore(data)
    } catch (err) {
      pushToast({ title: bi(locale, 'SSL storage unavailable', 'تعذر تحميل مخزن شهادات الخادم'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
    } finally {
      setStoreLoading(false)
    }
  }, [isRoot, locale, pushToast])

  useEffect(() => {
    const controller = new AbortController()
    void loadWorkspace(controller.signal)
    return () => controller.abort()
  }, [loadWorkspace])

  const issueDomains = useMemo(() => {
    if (!workspace || !issueAccount) return []
    const acc = workspace.accounts.find(a => a.username === issueAccount)
    if (!acc) return []
    return workspace.domains.filter(d => d.accountId === acc.id)
  }, [workspace, issueAccount])

  useEffect(() => {
    if (!issueDomains.some(d => d.name === issueDomain)) {
      setIssueDomain(issueDomains[0]?.name ?? '')
    }
  }, [issueDomains, issueDomain])

  const handleRunAutoSsl = async () => {
    if (runningAutoSsl) return
    setRunningAutoSsl(true)
    try {
      await apiPost('/api/server/ssl/autossl/run', {})
      pushToast({
        title: bi(locale, 'Automatic SSL queued', 'تمت جدولة تشغيل SSL التلقائي'),
        description: bi(locale, 'The next scheduler tick will process due certificates.', 'ستتم معالجة الشهادات المستحقة في الدورة القادمة.'),
        tone: 'ok',
      })
      if (autoSsl) await loadAutoSsl()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'AutoSSL run failed', 'فشل تشغيل SSL التلقائي'), description: info.message, tone: 'bad' })
    } finally {
      setRunningAutoSsl(false)
    }
  }

  const handleIssueOrRenew = async (username: string, domain: string, certificateId?: string) => {
    if (!workspace || issuing) return
    setIssuing(true)
    try {
      await apiPost(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
        domain,
        expectedRevision: workspace.revision,
        ...(certificateId ? { certificateId } : {}),
      })
      pushToast({
        title: certificateId ? bi(locale, 'Certificate renewed', 'تم تجديد الشهادة') : bi(locale, 'Certificate issued', 'تم إصدار الشهادة'),
        description: domain,
        tone: 'ok',
      })
      setIssueOpen(false)
      await loadWorkspace()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Certificate request failed', 'فشل طلب الشهادة'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setIssuing(false)
    }
  }

  const handleDeleteCert = async () => {
    if (!deleteCert || !workspace) return
    await apiDelete(`/api/certificate-workspace/${encodeURIComponent(deleteCert.id)}`, {
      expectedRevision: workspace.revision,
    })
    pushToast({
      title: bi(locale, 'Certificate removed', 'تم حذف الشهادة'),
      description: deleteCert.names[0] ?? deleteCert.id,
      tone: 'ok',
    })
    setDeleteCert(null)
    setDetailCert(null)
    await loadWorkspace()
  }

  const handleSaveAutoSsl = async () => {
    if (!autoSsl || savingAutoSsl) return
    setSavingAutoSsl(true)
    try {
      await apiPut('/api/server/sec/autossl', {
        expectedRevision: autoSsl.revision,
        policy: {
          enabled: autoEnabled,
          renewDays: Math.min(60, Math.max(1, Number.parseInt(autoRenewDays, 10) || 30)),
          replaceInvalid: autoReplaceInvalid,
          adminNotify: autoAdminNotify,
          userNotify: autoUserNotify,
          excludedAccounts: autoExcludedAccounts.split(/[\r\n,]+/).map(s => s.trim().toLowerCase()).filter(Boolean),
          excludedDomains: autoExcludedDomains.split(/[\r\n,]+/).map(s => s.trim().toLowerCase()).filter(Boolean),
        },
      })
      pushToast({ title: bi(locale, 'AutoSSL settings saved', 'تم حفظ إعدادات AutoSSL'), tone: 'ok' })
      await loadAutoSsl()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Failed to save AutoSSL', 'فشل حفظ إعدادات AutoSSL'), description: info.message, tone: 'bad' })
    } finally {
      setSavingAutoSsl(false)
    }
  }

  const handleInstallMailServiceCert = async (certId: string) => {
    try {
      await apiPost(`/api/server/ssl/certificates/${encodeURIComponent(certId)}/install`, { service: 'mail' })
      pushToast({ title: bi(locale, 'Mail service certificate installed', 'تم تثبيت شهادة خدمة البريد'), tone: 'ok' })
      await Promise.all([loadWorkspace(), loadServerSslStore()])
    } catch (err) {
      pushToast({ title: bi(locale, 'Install failed', 'فشل التثبيت'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    }
  }

  const nowMs = Date.now()
  const filteredCerts = useMemo(() => {
    const certs = workspace?.certificates ?? []
    return certs.filter((cert) => {
      if (accountFilter !== 'all' && (cert.username ?? '__server__') !== accountFilter) return false
      const exp = Date.parse(cert.notAfter)
      if (statusFilter === 'expired') return exp <= nowMs
      if (statusFilter === 'expiring') return exp > nowMs && exp <= nowMs + SOON_MS
      if (statusFilter === 'valid') return exp > nowMs + SOON_MS
      return true
    })
  }, [workspace, accountFilter, statusFilter, nowMs])

  const columns = useMemo<DataTableColumn<CertWorkspaceCert>[]>(() => [
    {
      id: 'names',
      header: bi(locale, 'Certificate names', 'الأسماء المغطاة'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-mono text-[13px] font-medium text-text">
            <Bdi>{row.names[0] ?? row.id}</Bdi>
          </div>
          {row.names.length > 1 && (
            <div className="text-[12px] text-muted">
              {bi(locale, `+${formatNumber(row.names.length - 1, locale)} SAN(s)`, `+${formatNumber(row.names.length - 1, locale)} أسماء إضافية`)}
            </div>
          )}
        </div>
      ),
      sortValue: row => row.names[0] ?? row.id,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => <Bdi className="font-mono text-[13px]">{row.username ?? bi(locale, 'Server', 'الخادم')}</Bdi>,
      sortValue: row => row.username ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'source',
      header: bi(locale, 'Source', 'المصدر'),
      cell: row => <StatusBadge tone="neutral" label={row.source} />,
      sortValue: row => row.source,
    },
    {
      id: 'expires',
      header: bi(locale, 'Expires', 'تاريخ الانتهاء'),
      cell: row => <Bdi data-ds-ts="true" className="font-mono text-[13px]">{formatTimestamp(row.notAfter, locale)}</Bdi>,
      sortValue: row => Date.parse(row.notAfter) || 0,
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: (row) => {
        const exp = Date.parse(row.notAfter)
        if (exp <= nowMs) return <StatusBadge tone="bad" label={bi(locale, 'Expired', 'منتهية')} />
        if (exp <= nowMs + SOON_MS) return <StatusBadge tone="warn" label={bi(locale, 'Expiring soon', 'تنتهي قريباً')} />
        return <StatusBadge tone="ok" label={bi(locale, 'Valid (stored)', 'صالحة (محفوظة)')} />
      },
      sortValue: row => Date.parse(row.notAfter) || 0,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" onClick={() => setDetailCert(row)}>
            {t('common.details')}
          </Button>
          {row.source === 'acme' && row.username && row.assignedDomains[0] && workspace?.capabilities.renew && (
            <Button
              variant="secondary"
              size="sm"
              disabled={issuing}
              onClick={() => void handleIssueOrRenew(row.username!, row.assignedDomains[0]!, row.id)}
            >
              {bi(locale, 'Renew', 'تجديد')}
            </Button>
          )}
          {workspace?.capabilities.remove && (
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={t('common.delete')}
              onClick={() => setDeleteCert(row)}
            >
              <Trash2 className="size-4 text-bad" aria-hidden="true" />
            </Button>
          )}
        </div>
      ),
    },
  ], [locale, t, nowMs, workspace, issuing])

  const certsTab = loading ? (
    <TableSkeleton rows={6} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadWorkspace()} />
  ) : (
    <div className="space-y-6">
      <DataTable
        rows={filteredCerts}
        columns={columns}
        getRowId={r => r.id}
        getRowLabel={r => r.names[0] ?? r.id}
        searchable
        searchPlaceholder={bi(locale, 'Search certificate names...', 'ابحث في أسماء الشهادات...')}
        searchMatcher={(row, q) =>
          row.names.some(n => n.toLowerCase().includes(q))
          || (row.username?.toLowerCase().includes(q) ?? false)}
        emptyTitle={bi(locale, 'No certificates stored', 'لا توجد شهادات محفوظة')}
        emptyDescription={bi(locale, 'Issue an ACME certificate or install a custom certificate.', 'أصدر شهادة ACME أو ثبّت شهادة مخصصة.')}
        toolbarExtra={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={statusFilter}
              onValueChange={v => setStatusFilter(v as typeof statusFilter)}
              ariaLabel={bi(locale, 'Expiry status', 'حالة الصلاحية')}
              className="w-40"
              options={[
                { value: 'all', label: bi(locale, 'All certificates', 'كل الشهادات') },
                { value: 'expired', label: bi(locale, 'Expired', 'منتهية') },
                { value: 'expiring', label: bi(locale, 'Expiring <= 30d', 'تنتهي خلال 30 يوماً') },
                { value: 'valid', label: bi(locale, 'Valid (> 30d)', 'صالحة') },
              ]}
            />
            <Select
              value={accountFilter}
              onValueChange={setAccountFilter}
              ariaLabel={bi(locale, 'Account', 'الحساب')}
              className="w-36"
              options={[
                { value: 'all', label: bi(locale, 'All accounts', 'كل الحسابات') },
                { value: '__server__', label: bi(locale, 'Server', 'الخادم') },
                ...(workspace?.accounts ?? []).map(a => ({ value: a.username, label: a.username })),
              ]}
            />
            <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setIssueOpen(true)} disabled={!workspace?.capabilities.issue}>
              {bi(locale, 'Issue ACME', 'إصدار ACME')}
            </Button>
            <Link to="/whm/ssl/install" className="ds-btn ds-btn--secondary ds-btn--sm">
              {bi(locale, 'Install PEM', 'تثبيت شهادة')}
            </Link>
          </div>
        }
      />

      {workspace && (
        <StatStrip
          items={[
            { id: 'total', label: bi(locale, 'Stored certificates', 'الشهادات المحفوظة'), value: formatNumber(workspace.certificates.length, locale) },
            {
              id: 'expiring',
              label: bi(locale, 'Expiring within 30d', 'تنتهي خلال 30 يوماً'),
              value: formatNumber(workspace.certificates.filter(c => Date.parse(c.notAfter) > nowMs && Date.parse(c.notAfter) <= nowMs + SOON_MS).length, locale),
              badge: { tone: 'warn', label: bi(locale, 'Due', 'مستحقة') },
            },
            {
              id: 'expired',
              label: bi(locale, 'Expired', 'منتهية الصلاحية'),
              value: formatNumber(workspace.certificates.filter(c => Date.parse(c.notAfter) <= nowMs).length, locale),
              badge: { tone: 'bad', label: bi(locale, 'Action needed', 'يتطلب إجراء') },
            },
            {
              id: 'scheduler',
              label: bi(locale, 'AutoSSL scheduler', 'مجدول AutoSSL'),
              value: workspace.renewalScheduler.state,
              helper: workspace.renewalScheduler.nextRunAt ? <Bdi data-ds-ts="true">{formatTimestamp(workspace.renewalScheduler.nextRunAt, locale)}</Bdi> : undefined,
            },
          ]}
        />
      )}
    </div>
  )

  const autoSslTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title="AutoSSL"
          subtitle={bi(locale, 'Automated Let\'s Encrypt HTTP-01 issuance and renewal policy.', 'سياسة الإصدار والتجديد التلقائي عبر Let\'s Encrypt HTTP-01.')}
          actions={
            <div className="flex gap-2">
              <Button variant="secondary" size="sm" onClick={() => void loadAutoSsl()} loading={autoSslLoading}>
                {t('common.refresh')}
              </Button>
              <Button variant="primary" size="sm" leadingIcon={<Play className="size-4" />} onClick={() => void handleRunAutoSsl()} loading={runningAutoSsl}>
                {bi(locale, 'Run now', 'تشغيل الآن')}
              </Button>
            </div>
          }
        />
        <CardBody>
          {!autoSsl ? (
            <Button variant="secondary" onClick={() => void loadAutoSsl()} loading={autoSslLoading}>
              {bi(locale, 'Load AutoSSL settings', 'تحميل إعدادات AutoSSL')}
            </Button>
          ) : (
            <div className="ds-form">
              <Switch
                checked={autoEnabled}
                onCheckedChange={setAutoEnabled}
                label={bi(locale, 'Enable automatic SSL issuance and renewal', 'تفعيل الإصدار والتجديد التلقائي لشهادات SSL')}
              />
              <Switch
                checked={autoReplaceInvalid}
                onCheckedChange={setAutoReplaceInvalid}
                label={bi(locale, 'Replace expiring uploaded certificates', 'استبدال الشهادات المرفوعة المنتهية')}
              />
              <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                <Field label={bi(locale, 'Renew before expiry (days)', 'التجديد قبل الانتهاء (أيام)')}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={60} technicalLtr value={autoRenewDays} onChange={e => setAutoRenewDays(e.target.value)} />
                  )}
                </Field>
                <Field label={bi(locale, 'Admin notifications', 'إشعارات المسؤول')}>
                  {({ id, describedBy, invalid }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      invalid={invalid}
                      value={autoAdminNotify}
                      onValueChange={setAutoAdminNotify}
                      options={[
                        { value: 'all', label: bi(locale, 'All events', 'كل الأحداث') },
                        { value: 'problems', label: bi(locale, 'Problems & failures', 'المشاكل والإخفاقات') },
                        { value: 'failures', label: bi(locale, 'Failures only', 'الإخفاقات فقط') },
                        { value: 'none', label: t('common.none') },
                      ]}
                    />
                  )}
                </Field>
                <Field label={bi(locale, 'User notifications', 'إشعارات المستخدم')}>
                  {({ id, describedBy, invalid }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      invalid={invalid}
                      value={autoUserNotify}
                      onValueChange={setAutoUserNotify}
                      options={[
                        { value: 'all', label: bi(locale, 'All events', 'كل الأحداث') },
                        { value: 'problems', label: bi(locale, 'Problems & failures', 'المشاكل والإخفاقات') },
                        { value: 'failures', label: bi(locale, 'Failures only', 'الإخفاقات فقط') },
                        { value: 'none', label: t('common.none') },
                      ]}
                    />
                  )}
                </Field>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Excluded accounts (one per line)', 'الحسابات المستثناة (واحد لكل سطر)')}>
                  {({ id }) => (
                    <Textarea id={id} technicalLtr rows={3} value={autoExcludedAccounts} onChange={e => setAutoExcludedAccounts(e.target.value)} />
                  )}
                </Field>
                <Field label={bi(locale, 'Excluded domains (one per line)', 'النطاقات المستثناة (واحد لكل سطر)')}>
                  {({ id }) => (
                    <Textarea id={id} technicalLtr rows={3} value={autoExcludedDomains} onChange={e => setAutoExcludedDomains(e.target.value)} />
                  )}
                </Field>
              </div>
            </div>
          )}
        </CardBody>
        {autoSsl && (
          <CardFooter>
            <Button variant="primary" loading={savingAutoSsl} onClick={() => void handleSaveAutoSsl()}>
              {t('common.save')}
            </Button>
          </CardFooter>
        )}
      </Card>

      {autoSsl && (
        <Card>
          <CardHeader title={bi(locale, 'Renewal log', 'سجل التجديد التلقائي')} />
          <CardBody>
            <DataTable
              rows={autoSsl.log}
              getRowId={r => `${r.at}-${r.domain}-${r.trigger}`}
              getRowLabel={r => r.domain}
              searchable
              columns={[
                { id: 'at', header: bi(locale, 'Time', 'الوقت'), cell: r => <Bdi data-ds-ts="true">{formatTimestamp(r.at, locale)}</Bdi>, mobileRole: 'secondary' },
                { id: 'domain', header: bi(locale, 'Domain', 'النطاق'), cell: r => <Bdi className="font-mono">{r.domain}</Bdi>, mobileRole: 'primary' },
                { id: 'result', header: t('common.status'), cell: r => <StatusBadge tone={r.result === 'issued' || r.result === 'renewed' ? 'ok' : r.result === 'failed' ? 'bad' : 'warn'} label={r.result} />, mobileRole: 'metric' },
                { id: 'message', header: t('common.details'), cell: r => <span className="text-[13px] text-text-2">{r.message}</span> },
              ]}
            />
          </CardBody>
        </Card>
      )}
    </div>
  )

  const storageTab = (
    <Card>
      <CardHeader
        title={bi(locale, 'Server SSL storage', 'مخزن شهادات الخادم')}
        subtitle={bi(locale, 'Manage root SSL keys, CSRs, and service certificates (Postfix / Dovecot).', 'إدارة مفاتيح SSL وطلبات التوقيع والشهادات الخاصة بالخدمات.')}
        actions={
          <Button variant="secondary" size="sm" onClick={() => void loadServerSslStore()} loading={storeLoading}>
            {t('common.refresh')}
          </Button>
        }
      />
      <CardBody>
        {!sslStore ? (
          <Button variant="secondary" onClick={() => void loadServerSslStore()} loading={storeLoading}>
            {bi(locale, 'Load server SSL store', 'تحميل مخزن شهادات الخادم')}
          </Button>
        ) : (
          <DataTable
            rows={sslStore.certificates}
            getRowId={r => r.id}
            getRowLabel={r => r.commonName ?? r.id}
            searchable
            columns={[
              { id: 'cn', header: bi(locale, 'Common name', 'الاسم الشائع'), cell: r => <Bdi className="font-mono">{r.commonName ?? r.label ?? r.id}</Bdi>, mobileRole: 'primary' },
              { id: 'issuer', header: bi(locale, 'Issuer', 'الجهة المصدرة'), cell: r => <span className="text-[13px] text-text-2">{r.issuer ?? '—'}</span>, mobileRole: 'secondary' },
              { id: 'notAfter', header: bi(locale, 'Expires', 'تنتهي في'), cell: r => <Bdi data-ds-ts="true">{formatTimestamp(r.notAfter, locale)}</Bdi>, mobileRole: 'metric' },
              {
                id: 'actions',
                header: t('common.actions'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button variant="secondary" size="sm" onClick={() => void handleInstallMailServiceCert(r.id)}>
                    {bi(locale, 'Use for mail', 'تعيين للبريد')}
                  </Button>
                ),
              },
            ]}
          />
        )}
      </CardBody>
    </Card>
  )

  const tabItems: TabItem[] = isRoot
    ? [
        { value: 'certs', label: bi(locale, 'Certificates', 'الشهادات'), content: certsTab },
        { value: 'autossl', label: 'AutoSSL', content: autoSslTab },
        { value: 'storage', label: bi(locale, 'SSL storage', 'مخزن SSL'), content: storageTab },
      ]
    : []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state="verified" />}
        primaryAction={{
          label: isRoot ? bi(locale, 'Run automatic SSL', 'تشغيل SSL التلقائي') : bi(locale, 'Issue certificate', 'إصدار شهادة'),
          icon: isRoot ? <Play className="size-4" /> : <ShieldCheck className="size-4" />,
          onClick: () => {
            if (isRoot) {
              void handleRunAutoSsl()
            } else {
              setIssueOpen(true)
            }
          },
          disabled: isRoot ? runningAutoSsl : !workspace?.capabilities.issue,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadWorkspace()
            },
          },
        ]}
      />

      {isRoot ? (
        <Tabs
          items={tabItems}
          onValueChange={(val) => {
            if (val === 'autossl' && !autoSsl) void loadAutoSsl()
            if (val === 'storage' && !sslStore) void loadServerSslStore()
          }}
        />
      ) : (
        certsTab
      )}

      <Dialog
        open={issueOpen}
        onOpenChange={setIssueOpen}
        title={bi(locale, 'Issue ACME certificate', 'إصدار شهادة ACME')}
        description={bi(locale, 'Request a Let\'s Encrypt HTTP-01 certificate for a hosted domain.', 'طلب شهادة HTTP-01 من Let\'s Encrypt لنطاق مستضاف.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setIssueOpen(false)} disabled={issuing}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={issuing}
              disabled={!issueAccount || !issueDomain}
              onClick={() => void handleIssueOrRenew(issueAccount, issueDomain)}
            >
              {bi(locale, 'Issue certificate', 'إصدار الشهادة')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Account', 'الحساب')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={issueAccount}
                onValueChange={setIssueAccount}
                options={(workspace?.accounts ?? []).map(a => ({ value: a.username, label: a.username }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Hosted domain', 'النطاق المستضاف')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={issueDomain}
                onValueChange={setIssueDomain}
                options={issueDomains.map(d => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Drawer
        open={Boolean(detailCert)}
        onOpenChange={(open) => {
          if (!open) setDetailCert(null)
        }}
        title={detailCert?.names[0] ?? ''}
        description={detailCert ? `${detailCert.source} · ${detailCert.username ?? bi(locale, 'Server', 'الخادم')}` : undefined}
        footer={
          detailCert && (
            <>
              {workspace?.capabilities.remove && (
                <Button variant="danger" onClick={() => setDeleteCert(detailCert)}>
                  {t('common.delete')}
                </Button>
              )}
              <Button variant="secondary" onClick={() => setDetailCert(null)}>
                {t('common.close')}
              </Button>
            </>
          )
        }
      >
        {detailCert && (
          <dl className="space-y-3 text-[13px]">
            <div>
              <dt className="text-muted">{bi(locale, 'Covered names (SANs)', 'الأسماء المغطاة')}</dt>
              <dd className="m-0 font-mono text-text"><Bdi>{detailCert.names.join(', ')}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">{bi(locale, 'Assigned domains', 'النطاقات المرتبطة')}</dt>
              <dd className="m-0 font-mono text-text"><Bdi>{detailCert.assignedDomains.join(', ') || '—'}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">{bi(locale, 'Expires', 'تنتهي في')}</dt>
              <dd className="m-0 font-mono text-text"><Bdi data-ds-ts="true">{formatTimestamp(detailCert.notAfter, locale)}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">SHA-256</dt>
              <dd className="m-0 font-mono text-[12px] break-all text-text-2"><Bdi>{detailCert.fingerprintSha256 ?? '—'}</Bdi></dd>
            </div>
          </dl>
        )}
      </Drawer>

      <ConfirmDialog
        open={Boolean(deleteCert)}
        onOpenChange={(open) => {
          if (!open) setDeleteCert(null)
        }}
        title={bi(locale, 'Remove stored certificate', 'حذف الشهادة المحفوظة')}
        description={bi(locale, 'Removing this stored certificate unbinds it from its assigned domains.', 'إزالة هذه الشهادة ستفك ارتباطها بالنطاقات المعينة.')}
        targetLabel={deleteCert?.names[0] ?? deleteCert?.id}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteCert}
      />
    </div>
  )
}
