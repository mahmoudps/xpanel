import { Play, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  Textarea,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import {
  countsText, issuedToast, reasonText, rowText, runToast,
  type AutoSslCounts, type AutoSslRow, type AutoSslRun, type IssuedCertificate,
} from '../../auto-ssl.ts'
import { useSslStore } from '../../SslStore.tsx'
import './messages.ts'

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
  readonly scheduler: CertWorkspaceResponse['renewalScheduler'] & {
    readonly stopped: string | null
    readonly counts: AutoSslCounts | null
  }
  readonly queue: readonly {
    readonly username: string
    readonly domain: string
    readonly reason: string
    readonly trigger: string
    readonly attempts: number
    readonly nextAttemptAt: string
    readonly lastCode: string | null
  }[]
  readonly log: readonly (AutoSslRow & {
    readonly at: string
    readonly trigger: string
    readonly username: string
  })[]
}

const SOON_MS = 30 * 86_400_000

/** Whose certificate it is. AutoSSL's own ones without an account are those of forwarded domains; the others were installed for mail. */
function holder(cert: CertWorkspaceCert, locale: LocaleCode): string {
  return cert.username ?? translate(locale, cert.source === 'acme' ? 'xwhmMail.common.server' : 'xwhmMail.sslCertificates.serverForMail')
}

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

  const workspaceResource = useLiveResource((signal) =>
    apiGet<CertWorkspaceResponse>('/api/certificate-workspace', { signal }),
  )
  const { data: workspace, loading, reload: loadWorkspace } = workspaceResource
  const error = workspaceResource.error ? extractErrorMessage(workspaceResource.error, locale) : null
  const [statusFilter, setStatusFilter] = useState<'all' | 'expired' | 'expiring' | 'valid'>('all')
  const [accountFilter, setAccountFilter] = useState('all')

  const [detailCert, setDetailCert] = useState<CertWorkspaceCert | null>(null)
  const [deleteCert, setDeleteCert] = useState<CertWorkspaceCert | null>(null)

  // Issue ACME dialog
  const [issueOpen, setIssueOpenState] = useState(false)
  // The issue dialog sends the workspace revision it opened on: a concurrent change is refused, not overwritten.
  const [issueRevision, setIssueRevision] = useState<number | undefined>(undefined)
  const setIssueOpen = (open: boolean) => {
    if (open) setIssueRevision(workspace?.revision)
    setIssueOpenState(open)
  }
  const [issueAccountChoice, setIssueAccount] = useState('')
  const issueAccount = issueAccountChoice || workspace?.accounts[0]?.username || ''
  const [issueDomain, setIssueDomain] = useState('')
  const [issueWildcard, setIssueWildcard] = useState(false)
  const [issuing, setIssuing] = useState(false)

  // AutoSSL state (root)
  // AutoSSL: loaded on first visit to its tab, then kept live.
  const [autoSslRequested, setAutoSslRequested] = useState(false)
  const autoSslResource = useLiveResource(
    async (signal) => {
      if (!isRoot || !autoSslRequested) return null
      try {
        return await apiGet<AutoSslResponse>('/api/server/sec/autossl', { signal })
      } catch (err) {
        if (!signal.aborted) {
          pushToast({ title: translate(locale, 'xwhmMail.sslCertificates.autosslUnavailable'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
        }
        throw err
      }
    },
    { deps: [isRoot, autoSslRequested] },
  )
  const autoSsl = autoSslResource.data ?? null
  const autoSslLoading = autoSslRequested && autoSslResource.loading
  const loadAutoSsl = async () => {
    if (!isRoot) return
    if (autoSslRequested) await autoSslResource.reload()
    else setAutoSslRequested(true)
  }
  const savedAutoSsl = useMemo(
    () =>
      autoSsl
        ? {
            enabled: autoSsl.policy.enabled,
            renewDays: String(autoSsl.policy.renewDays),
            replaceInvalid: autoSsl.policy.replaceInvalid,
            adminNotify: autoSsl.policy.adminNotify as string,
            userNotify: autoSsl.policy.userNotify as string,
            excludedAccounts: autoSsl.policy.excludedAccounts.join('\n'),
            excludedDomains: autoSsl.policy.excludedDomains.join('\n'),
            revision: autoSsl.revision,
          }
        : null,
    [autoSsl],
  )
  const autoSslForm = useLiveForm(savedAutoSsl, {
    enabled: true,
    renewDays: '30',
    replaceInvalid: false,
    adminNotify: 'problems',
    userNotify: 'failures',
    excludedAccounts: '',
    excludedDomains: '',
    revision: '',
  })
  const {
    enabled: autoEnabled,
    renewDays: autoRenewDays,
    replaceInvalid: autoReplaceInvalid,
    adminNotify: autoAdminNotify,
    userNotify: autoUserNotify,
    excludedAccounts: autoExcludedAccounts,
    excludedDomains: autoExcludedDomains,
  } = autoSslForm.values
  const setAutoEnabled = (value: boolean) => autoSslForm.set('enabled', value)
  const setAutoRenewDays = (value: string) => autoSslForm.set('renewDays', value)
  const setAutoReplaceInvalid = (value: boolean) => autoSslForm.set('replaceInvalid', value)
  const setAutoAdminNotify = (value: string) => autoSslForm.set('adminNotify', value)
  const setAutoUserNotify = (value: string) => autoSslForm.set('userNotify', value)
  const setAutoExcludedAccounts = (value: string) => autoSslForm.set('excludedAccounts', value)
  const setAutoExcludedDomains = (value: string) => autoSslForm.set('excludedDomains', value)
  const [savingAutoSsl, setSavingAutoSsl] = useState(false)
  const [runningAutoSsl, setRunningAutoSsl] = useState(false)
  const autoSslJob = useJobRun()
  const issueJob = useJobRun()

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
      // The run is a job: its meter shows each domain it checks, then the outcome.
      const run = await autoSslJob.follow<AutoSslRun>(apiPost<JobStarted>('/api/server/ssl/autossl/run', {}))
      pushToast(runToast(locale, run))
      if (autoSsl) await loadAutoSsl()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmMail.sslCertificates.autosslRunFailed'), description: info.message, tone: 'bad' })
    } finally {
      setRunningAutoSsl(false)
    }
  }

  const handleIssueOrRenew = async (
    username: string,
    domain: string,
    certificateId?: string,
    expectedRevision?: number,
  ) => {
    if (!workspace || issuing) return
    setIssuing(true)
    try {
      // A refusal answers at once; the order itself runs as a job.
      const started = await apiPost<JobStarted>(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
        domain,
        expectedRevision: expectedRevision ?? workspace.revision,
        ...(certificateId ? { certificateId } : {}),
      })
      setIssueOpen(false)
      const issued = await issueJob.follow<IssuedCertificate>(Promise.resolve(started))
      const title = certificateId ? translate(locale, 'xwhmMail.sslCertificates.certificateRenewed') : translate(locale, 'xwhmMail.sslCertificates.certificateIssued')
      pushToast(issuedToast(locale, title, issued))
      await loadWorkspace()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmMail.sslCertificates.certificateRequestFailed'),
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
      title: translate(locale, 'xwhmMail.sslCertificates.certificateRemoved'),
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
        expectedRevision: autoSslForm.values.revision,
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
      autoSslForm.markSaved()
      pushToast({ title: translate(locale, 'xwhmMail.sslCertificates.autosslSettingsSaved'), tone: 'ok' })
      await loadAutoSsl()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmMail.sslCertificates.failedSaveAutossl'), description: info.message, tone: 'bad' })
    } finally {
      setSavingAutoSsl(false)
    }
  }

  const nowMs = Date.now()
  const expiries = (workspace?.certificates ?? []).map(cert => Date.parse(cert.notAfter))
  const expired = expiries.filter(at => at <= nowMs).length
  const expiring = expiries.filter(at => at > nowMs && at <= nowMs + SOON_MS).length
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
      header: translate(locale, 'xwhmMail.sslCertificates.certificateNames'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-mono text-[13px] font-medium text-text">
            <Bdi>{row.names[0] ?? row.id}</Bdi>
          </div>
          {row.names.length > 1 && (
            <div className="text-[12px] text-muted">
              {translate(locale, 'xwhmMail.sslCertificates.namescountSanS', { namesCount: formatNumber(row.names.length - 1, locale) })}
            </div>
          )}
        </div>
      ),
      sortValue: row => row.names[0] ?? row.id,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmMail.common.account'),
      cell: row => <Bdi className="font-mono text-[13px]">{holder(row, locale)}</Bdi>,
      sortValue: row => row.username ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'source',
      header: translate(locale, 'xwhmMail.sslCertificates.source'),
      cell: row => <StatusBadge tone="neutral" label={stateLabel(locale, row.source)} />,
      sortValue: row => row.source,
    },
    {
      id: 'expires',
      header: translate(locale, 'xwhmMail.sslCertificates.expires'),
      cell: row => <Bdi data-ds-ts="true" className="font-mono text-[13px]">{formatTimestamp(row.notAfter, locale)}</Bdi>,
      sortValue: row => Date.parse(row.notAfter) || 0,
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: (row) => {
        const exp = Date.parse(row.notAfter)
        if (exp <= nowMs) return <StatusBadge tone="bad" label={translate(locale, 'xwhmMail.sslCertificates.expired')} />
        if (exp <= nowMs + SOON_MS) return <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.sslCertificates.expiringSoon')} />
        return <StatusBadge tone="ok" label={translate(locale, 'xwhmMail.sslCertificates.validStored')} />
      },
      sortValue: row => Date.parse(row.notAfter) || 0,
      mobileRole: 'metric',
    },
  ], [locale, t, nowMs])

  const rowActions: readonly RowAction<CertWorkspaceCert>[] = [
    {
      id: 'details',
      action: row => (
        <Button variant="secondary" size="sm" onClick={() => setDetailCert(row)}>
          {t('common.details')}
        </Button>
      ),
    },
    {
      id: 'renew',
      action: row => row.source === 'acme' && row.username && row.assignedDomains[0] && workspace?.capabilities.renew && (
        <Button
          variant="secondary"
          size="sm"
          disabled={issuing}
          onClick={() => void handleIssueOrRenew(row.username!, row.assignedDomains[0]!, row.id)}
        >
          {translate(locale, 'xwhmMail.sslCertificates.renew')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => workspace?.capabilities.remove && (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteCert(row)}
        >
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const certsTab = loading ? (
    <TableSkeleton rows={6} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadWorkspace()} />
  ) : (
    <div className="space-y-6">
      <DataTable
        rows={filteredCerts}
        columns={columns}
        rowActions={rowActions}
        getRowId={r => r.id}
        getRowLabel={r => r.names[0] ?? r.id}
        searchable
        searchPlaceholder={translate(locale, 'xwhmMail.sslCertificates.searchCertificateNames')}
        searchMatcher={(row, q) =>
          row.names.some(n => n.toLowerCase().includes(q))
          || (row.username?.toLowerCase().includes(q) ?? false)}
        emptyTitle={translate(locale, 'xwhmMail.sslCertificates.noCertificatesStored')}
        emptyDescription={translate(locale, 'xwhmMail.sslCertificates.issueAcmeCertificateInstallCustom')}
        toolbarExtra={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={statusFilter}
              onValueChange={v => setStatusFilter(v as typeof statusFilter)}
              ariaLabel={translate(locale, 'xwhmMail.sslCertificates.expiryStatus')}
              className="w-40"
              options={[
                { value: 'all', label: translate(locale, 'xwhmMail.sslCertificates.allCertificates') },
                { value: 'expired', label: translate(locale, 'xwhmMail.sslCertificates.expired') },
                { value: 'expiring', label: translate(locale, 'xwhmMail.sslCertificates.expiring30d') },
                { value: 'valid', label: translate(locale, 'xwhmMail.sslCertificates.valid30d') },
              ]}
            />
            <Select
              value={accountFilter}
              onValueChange={setAccountFilter}
              ariaLabel={translate(locale, 'xwhmMail.common.account')}
              className="w-36"
              options={[
                { value: 'all', label: translate(locale, 'xwhmMail.common.allAccounts') },
                { value: '__server__', label: translate(locale, 'xwhmMail.common.server') },
                ...(workspace?.accounts ?? []).map(a => ({ value: a.username, label: a.username })),
              ]}
            />
            <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setIssueOpen(true)} disabled={!workspace?.capabilities.issue}>
              {translate(locale, 'xwhmMail.sslCertificates.issueAcme')}
            </Button>
            <Link to="/whm/ssl/install" className="ds-btn ds-btn--secondary ds-btn--sm">
              {translate(locale, 'xwhmMail.sslCertificates.installPem')}
            </Link>
          </div>
        }
      />

      {workspace && (
        <StatStrip
          items={[
            { id: 'total', label: translate(locale, 'xwhmMail.sslCertificates.storedCertificates'), value: formatNumber(workspace.certificates.length, locale) },
            {
              id: 'expiring',
              label: translate(locale, 'xwhmMail.sslCertificates.expiringWithin30d'),
              value: formatNumber(expiring, locale),
              badge: expiring > 0 ? { tone: 'warn', label: translate(locale, 'xwhmMail.sslCertificates.due') } : undefined,
            },
            {
              id: 'expired',
              label: translate(locale, 'xwhmMail.sslCertificates.expiredLabel'),
              value: formatNumber(expired, locale),
              badge: expired > 0 ? { tone: 'bad', label: translate(locale, 'xwhmMail.sslCertificates.actionNeeded') } : undefined,
            },
            {
              id: 'scheduler',
              label: translate(locale, 'xwhmMail.sslCertificates.autosslScheduler'),
              value: stateLabel(locale, workspace.renewalScheduler.state),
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
          subtitle={translate(locale, 'xwhmMail.sslCertificates.automatedLetsEncryptHttp01Issuance')}
          actions={
            <div className="flex gap-2">
              <Button variant="secondary" size="sm" onClick={() => void loadAutoSsl()} loading={autoSslLoading}>
                {t('common.refresh')}
              </Button>
              <Button variant="primary" size="sm" leadingIcon={<Play className="size-4" />} onClick={() => void handleRunAutoSsl()} loading={runningAutoSsl}>
                {translate(locale, 'xwhmMail.sslCertificates.runNow')}
              </Button>
            </div>
          }
        />
        <CardBody>
          {!autoSsl ? (
            <Button variant="secondary" onClick={() => void loadAutoSsl()} loading={autoSslLoading}>
              {translate(locale, 'xwhmMail.sslCertificates.loadAutosslSettings')}
            </Button>
          ) : (
            <div className="ds-form">
              {autoSsl.scheduler.stopped && (
                <div role="status" className="rounded-control border border-warn-line bg-warn-soft p-3 text-[13px] leading-[20px] text-text">
                  <p>{reasonText(locale, autoSsl.scheduler.stopped)}</p>
                  {autoSsl.scheduler.nextRunAt && (
                    <p data-ds-ts="true">{translate(locale, 'sslStore.run.nextRun', { time: formatTimestamp(autoSsl.scheduler.nextRunAt, locale) })}</p>
                  )}
                </div>
              )}
              <LiveFormNotice form={autoSslForm} />
              <div className="flex flex-wrap gap-x-8 gap-y-2">
                <Switch
                  className="max-sm:w-full"
                  checked={autoEnabled}
                  onCheckedChange={setAutoEnabled}
                  label={translate(locale, 'xwhmMail.sslCertificates.enableAutomaticSslIssuanceRenewal')}
                />
                <Switch
                  className="max-sm:w-full"
                  checked={autoReplaceInvalid}
                  onCheckedChange={setAutoReplaceInvalid}
                  label={translate(locale, 'xwhmMail.sslCertificates.replaceExpiringUploadedCertificates')}
                />
              </div>
              <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                <Field label={translate(locale, 'xwhmMail.sslCertificates.renewBeforeExpiryDays')}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={60} technicalLtr value={autoRenewDays} onChange={e => setAutoRenewDays(e.target.value)} />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmMail.sslCertificates.adminNotifications')}>
                  {({ id, describedBy, invalid }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      invalid={invalid}
                      value={autoAdminNotify}
                      onValueChange={setAutoAdminNotify}
                      options={[
                        { value: 'all', label: translate(locale, 'xwhmMail.sslCertificates.allEvents') },
                        { value: 'problems', label: translate(locale, 'xwhmMail.sslCertificates.problemsFailures') },
                        { value: 'failures', label: translate(locale, 'xwhmMail.sslCertificates.failuresOnly') },
                        { value: 'none', label: t('common.none') },
                      ]}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmMail.sslCertificates.userNotifications')}>
                  {({ id, describedBy, invalid }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      invalid={invalid}
                      value={autoUserNotify}
                      onValueChange={setAutoUserNotify}
                      options={[
                        { value: 'all', label: translate(locale, 'xwhmMail.sslCertificates.allEvents') },
                        { value: 'problems', label: translate(locale, 'xwhmMail.sslCertificates.problemsFailures') },
                        { value: 'failures', label: translate(locale, 'xwhmMail.sslCertificates.failuresOnly') },
                        { value: 'none', label: t('common.none') },
                      ]}
                    />
                  )}
                </Field>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xwhmMail.sslCertificates.excludedAccountsOnePerLine')}>
                  {({ id }) => (
                    <Textarea id={id} technicalLtr rows={3} value={autoExcludedAccounts} onChange={e => setAutoExcludedAccounts(e.target.value)} />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmMail.sslCertificates.excludedDomainsOnePerLine')}>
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
          <CardHeader
            title={translate(locale, 'xwhmMail.sslCertificates.renewalLog')}
            subtitle={autoSsl.scheduler.counts
              ? `${translate(locale, 'sslStore.run.lastRun')}: ${countsText(locale, autoSsl.scheduler.counts)}`
              : undefined}
          />
          <CardBody>
            <DataTable
              rows={autoSsl.log}
              getRowId={r => `${r.at}-${r.domain}-${r.trigger}`}
              getRowLabel={r => r.domain}
              searchable
              columns={[
                { id: 'at', header: translate(locale, 'xwhmMail.common.time'), cell: r => <DateCell>{formatTimestamp(r.at, locale)}</DateCell>, mobileRole: 'secondary' },
                { id: 'domain', header: translate(locale, 'xwhmMail.common.domain'), cell: r => <Bdi className="font-mono">{r.domain}</Bdi>, mobileRole: 'primary' },
                { id: 'result', header: t('common.status'), cell: r => <StatusBadge tone={r.result === 'issued' || r.result === 'renewed' ? 'ok' : r.result === 'failed' ? 'bad' : 'warn'} label={stateLabel(locale, r.result)} />, mobileRole: 'metric' },
                { id: 'message', header: t('common.details'), cell: r => <span className="text-[13px] text-text-2">{rowText(locale, r)}</span> },
              ]}
            />
          </CardBody>
        </Card>
      )}
    </div>
  )

  const tabItems: TabItem[] = isRoot
    ? [
        { value: 'certs', label: translate(locale, 'xwhmMail.sslCertificates.certificates'), content: certsTab },
        { value: 'autossl', label: 'AutoSSL', content: autoSslTab },
        { value: 'storage', label: translate(locale, 'xwhmMail.sslCertificates.sslStorage'), content: <ServerSslStore onInstalled={loadWorkspace} /> },
      ]
    : []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state="verified" />}
        primaryAction={{
          label: isRoot ? translate(locale, 'xwhmMail.sslCertificates.runAutomaticSsl') : translate(locale, 'xwhmMail.sslCertificates.issueCertificate'),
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
      {autoSslJob.job && <JobProgress job={autoSslJob.job} />}
      {isRoot && <RunningJobs kindPrefix="ssl.autossl" except={autoSslJob.job?.id} />}
      {issueJob.job && <JobProgress job={issueJob.job} />}
      <RunningJobs kindPrefix="ssl.issue" except={issueJob.job?.id} />

      {isRoot ? (
        <Tabs
          items={tabItems}
          onValueChange={(val) => {
            if (val === 'autossl' && !autoSsl) void loadAutoSsl()
          }}
        />
      ) : (
        certsTab
      )}

      <Dialog
        open={issueOpen}
        onOpenChange={setIssueOpen}
        title={translate(locale, 'xwhmMail.sslCertificates.issueAcmeCertificate')}
        description={translate(locale, 'xwhmMail.sslCertificates.requestLetsEncryptHttp01Certificate')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setIssueOpen(false)} disabled={issuing}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={issuing}
              disabled={!issueAccount || !issueDomain}
              onClick={() => void handleIssueOrRenew(issueAccount, issueWildcard ? `*.${issueDomain}` : issueDomain, undefined, issueRevision)}
            >
              {translate(locale, 'xwhmMail.sslCertificates.issueCertificateButton')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmMail.common.account')} required>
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
          <Field label={translate(locale, 'xwhmMail.common.hostedDomain')} required>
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
          {issueDomain && (
            <Switch
              checked={issueWildcard}
              onCheckedChange={setIssueWildcard}
              label={translate(locale, 'sslStore.run.wildcard')}
              description={translate(locale, 'sslStore.run.wildcardHint', { name: `\u2066*.${issueDomain}\u2069` })}
            />
          )}
        </div>
      </Dialog>

      <Drawer
        open={Boolean(detailCert)}
        onOpenChange={(open) => {
          if (!open) setDetailCert(null)
        }}
        title={detailCert?.names[0] ?? ''}
        description={detailCert ? `${stateLabel(locale, detailCert.source)} · ${holder(detailCert, locale)}` : undefined}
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
              <dt className="text-muted">{translate(locale, 'xwhmMail.sslCertificates.coveredNamesSans')}</dt>
              <dd className="font-mono text-text"><Bdi>{detailCert.names.join(', ')}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">{translate(locale, 'xwhmMail.sslCertificates.assignedDomains')}</dt>
              <dd className="font-mono text-text"><Bdi>{detailCert.assignedDomains.join(', ') || '—'}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">{translate(locale, 'xwhmMail.common.expires')}</dt>
              <dd className="font-mono text-text"><Bdi data-ds-ts="true">{formatTimestamp(detailCert.notAfter, locale)}</Bdi></dd>
            </div>
            <div>
              <dt className="text-muted">SHA-256</dt>
              <dd className="font-mono text-[12px] break-all text-text-2"><Bdi>{detailCert.fingerprintSha256 ?? '—'}</Bdi></dd>
            </div>
          </dl>
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteCert)}
        onOpenChange={(open) => {
          if (!open) setDeleteCert(null)
        }}
        title={translate(locale, 'xwhmMail.sslCertificates.removeStoredCertificate')}
        description={translate(locale, 'xwhmMail.sslCertificates.certificateRemovedFilesStay')}
        targetLabel={deleteCert?.names[0] ?? deleteCert?.id ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteCert}
      />
    </div>
  )
}

/** The server's own keys, signing requests and certificates; a certificate can serve mail. */
function ServerSslStore({ onInstalled }: { readonly onInstalled: () => Promise<unknown> }) {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [installing, setInstalling] = useState<string | null>(null)

  const useForMail = async (id: string) => {
    setInstalling(id)
    try {
      const { mailUses } = await apiPost<{ readonly mailUses: boolean }>(`/api/server/ssl/certificates/${encodeURIComponent(id)}/install`, { service: 'mail' })
      pushToast({ title: translate(locale, `xwhmMail.sslCertificates.${mailUses ? 'mailServiceCertificateInstalled' : 'mailKeepsLongerCertificate'}`), tone: mailUses ? 'ok' : 'warn' })
      await onInstalled()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.sslCertificates.installFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setInstalling(null)
    }
  }

  const store = useSslStore('/api/server/ssl', certificate => (
    <Button variant="secondary" size="sm" loading={installing === certificate.id} disabled={installing !== null} onClick={() => void useForMail(certificate.id)}>
      {translate(locale, 'xwhmMail.sslCertificates.useMail')}
    </Button>
  ))
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmMail.sslCertificates.serverSslStorage')}
        subtitle={translate(locale, 'xwhmMail.sslCertificates.keysSigningRequestsCertificatesServer')}
        actions={
          <Button variant="primary" size="sm" leadingIcon={store.createAction.icon} disabled={!store.ready} onClick={store.createAction.onClick}>
            {store.createAction.label}
          </Button>
        }
      />
      <CardBody>
        {store.error
          ? <ErrorState message={store.error.message} onRetry={() => void store.reload()} />
          : store.ready ? store.view : <TableSkeleton />}
      </CardBody>
    </Card>
  )
}
