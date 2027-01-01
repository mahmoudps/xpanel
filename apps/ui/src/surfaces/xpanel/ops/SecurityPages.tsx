import {
  KeyRound,
  Plus,
  RefreshCw,
  ShieldCheck,
  Trash2,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { useNavigate, useSearchParams } from 'react-router'
import { apiDelete, apiGet, apiPost, apiPut, readIfAllowed } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { isCertificatePem, PASSWORD_MIN, privateKeyMessage } from '../../../lib/form-rules.ts'
import { formatDateTime, formatDuration, formatMib, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { AiCrawlerNames, type AiCrawlerList } from '../../AiCrawlers.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard } from '../../../components/Wizard.tsx'
import {
  formatApiError,
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  useOwnedDomains,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { ApiAccessPanel } from '../../ApiAccess.tsx'
import { issuedToast, type IssuedCertificate } from '../../auto-ssl.ts'
import { CertExpiry, useSslStore, type SslCertificateItem, type SslStoreView } from '../../SslStore.tsx'
import { PasskeysPanel } from '../../Passkeys.tsx'
import { ExternalIdentitiesPanel, SecurityQuestionsPanel, TwoFactorPanel } from '../../SignInSecurity.tsx'
import './messages.ts'

// ---------------------------------------------------------------------------
// Shared Certificate & SSL types
// ---------------------------------------------------------------------------

interface CertificateRow {
  readonly id: string
  readonly accountId: string | null
  readonly username: string | null
  readonly names: readonly string[]
  readonly source: 'acme' | 'upload' | 'self-signed' | string
  readonly challenge: string | null
  readonly notBefore: string | null
  readonly notAfter: string
  readonly autoRenew: boolean
  readonly fingerprintSha256: string
  readonly renewedAt: string | null
  readonly assignedDomains: readonly string[]
}

interface CertificateWorkspaceView {
  readonly revision: number
  readonly accounts: readonly { readonly id: string; readonly username: string; readonly status: string }[]
  readonly domains: readonly { readonly id: string; readonly accountId: string; readonly name: string; readonly certificateId: string | null }[]
  readonly certificates: readonly CertificateRow[]
  readonly capabilities: { readonly issue: boolean; readonly renew: boolean; readonly install: boolean; readonly remove: boolean }
  readonly renewalScheduler?: { readonly enabled?: boolean; readonly lastRunAt?: string | null }
}

// ---------------------------------------------------------------------------
// 1. SSL/TLS (/security/ssl)
// ---------------------------------------------------------------------------

export function SslPage({ surface, section, page }: WorkspacePageProps) {
  const { principal } = useAuth()
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const username = principal?.username ?? ''

  const { data: loaded, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => {
      if (!username) return null
      const res = await apiGet<CertificateWorkspaceView>(`/api/accounts/${encodeURIComponent(username)}/certificates`, { signal })
      let storeCerts: readonly SslCertificateItem[] = []
      try {
        storeCerts = (await apiGet<SslStoreView>(`/api/accounts/${encodeURIComponent(username)}/ssl`, { signal })).certificates
      } catch {
        storeCerts = []
      }
      return { res, storeCerts }
    },
    { deps: [username] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const data = loaded?.res ?? null
  const storeCerts = useMemo(() => loaded?.storeCerts ?? [], [loaded])

  const [installOpen, setInstallOpen] = useState(false)
  const [installRevision, setInstallRevision] = useState<number | null>(null)
  const [installMode, setInstallMode] = useState<'paste' | 'store'>('paste')
  const [installDomain, setInstallDomain] = useState('')
  const [storeCertId, setStoreCertId] = useState('')
  const [caBundlePem, setCaBundlePem] = useState('')
  const [fullchainPem, setFullchainPem] = useState('')
  const [privateKeyPem, setPrivateKeyPem] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<CertificateRow | null>(null)

  useEffect(() => {
    if (!installDomain && data && data.domains.length > 0) {
      setInstallDomain(data.domains[0]!.name)
    }
    if (!storeCertId && storeCerts.length > 0) {
      setStoreCertId(storeCerts[0]!.id)
    }
  }, [data, installDomain, storeCertId, storeCerts])

  // A renewal waits on the certificate authority, so it runs as a job with its own meter.
  const renewJob = useJobRun()
  const handleRenew = async (cert: CertificateRow) => {
    if (!data || !username) return
    const targetDomain = cert.assignedDomains[0] ?? cert.names[0]
    if (!targetDomain) return
    try {
      const issued = await renewJob.follow<IssuedCertificate>(apiPost<JobStarted>(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
        domain: targetDomain,
        certificateId: cert.id,
        expectedRevision: data.revision,
      }))
      pushToast(issuedToast(locale, translate(locale, 'xpanelOps.security.certificateRenewed'), issued))
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const handleForceHttps = async (domainId: string, enabled: boolean) => {
    if (!data) return
    try {
      await apiPost('/api/domains/force-https', {
        domainIds: [domainId],
        enabled,
        expectedRevision: data.revision,
      })
      pushToast({
        title: enabled ? translate(locale, 'xpanelOps.security.forceHttpsEnabled') : translate(locale, 'xpanelOps.security.forceHttpsDisabled'),
        tone: 'ok',
      })
      await load()
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const columns = useMemo<DataTableColumn<CertificateRow>[]>(() => [
    {
      id: 'names',
      header: translate(locale, 'xpanelOps.security.domainsCovered'),
      cell: row => (
        <div className="space-y-1">
          <div className="font-medium text-text">
            <TechnicalCode>{row.names.join(', ')}</TechnicalCode>
          </div>
          {row.assignedDomains.length > 0 && (
            <div className="text-[12px] leading-[18px] text-muted">
              {translate(locale, 'xpanelOps.security.assigned')}: <Bdi>{row.assignedDomains.join(', ')}</Bdi>
            </div>
          )}
        </div>
      ),
      sortValue: row => row.names[0] ?? '',
      mobileRole: 'primary',
    },
    {
      id: 'source',
      header: translate(locale, 'xpanelOps.security.source'),
      cell: row => <StatusBadge tone={row.source === 'acme' ? 'ok' : 'info'} label={row.source.toUpperCase()} />,
      sortValue: row => row.source,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: translate(locale, 'xpanelOps.security.expires'),
      cell: row => <CertExpiry notAfter={row.notAfter} />,
      sortValue: row => row.notAfter,
      mobileRole: 'metric',
    },
  ], [data, locale])

  const rowActions: readonly RowAction<CertificateRow>[] = [
    {
      id: 'renew',
      action: row => row.source === 'acme' && data?.capabilities.renew && (
        <Button variant="secondary" size="sm" onClick={() => { void handleRenew(row) }}>
          {translate(locale, 'xpanelOps.security.renew')}
        </Button>
      ),
    },
    {
      id: 'https',
      action: (row) => {
        const domain = data?.domains.find(d => d.certificateId === row.id)
        return domain && (
          <Button variant="secondary" size="sm" onClick={() => { void handleForceHttps(domain.id, true) }}>
            {translate(locale, 'xpanelOps.security.forceHttps')}
          </Button>
        )
      },
    },
    {
      id: 'delete',
      action: row => data?.capabilities.remove && (
        <Button variant="danger" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveTarget(row)}>
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      skeletonMode="table"
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.security.installCertificate'),
        icon: <Plus className="size-4" />,
        disabled: !data?.capabilities.install,
        onClick: () => {
          setInstallRevision(data?.revision ?? null)
          setInstallOpen(true)
        },
      }}
      secondaryActions={[
        {
          id: 'wizard',
          label: translate(locale, 'xpanelOps.security.certificateWizardAutossl'),
          onSelect: () => { void navigate('/security/ssl/issue') },
        },
        {
          id: 'files',
          label: translate(locale, 'xpanelOps.security.certificateFilesKeys'),
          onSelect: () => { void navigate('/security/ssl/files') },
        },
      ]}
    >
      {renewJob.job && <JobProgress job={renewJob.job} />}
      <RunningJobs kindPrefix="ssl.issue" except={renewJob.job?.id} />
      {data && (
        <DataTable
          rows={data.certificates}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.names.join(', ')}
          searchMatcher={(r, q) => r.names.some(n => n.toLowerCase().includes(q)) || r.fingerprintSha256.toLowerCase().includes(q)}
          emptyTitle={translate(locale, 'xpanelOps.security.noSslCertificatesInstalled')}
          emptyDescription={translate(locale, 'xpanelOps.security.issueAutomaticCertificateInstallCustom')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={() => { void navigate('/security/ssl/issue') }}>
              {translate(locale, 'xpanelOps.security.issueCertificate')}
            </Button>
          }
        />
      )}

      <Dialog
        open={installOpen}
        onOpenChange={setInstallOpen}
        title={translate(locale, 'xpanelOps.security.installSslTlsCertificate')}
        description={translate(locale, 'xpanelOps.security.bindCertificatePrivateKeyOne')}
      >
        <Form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || !username || installRevision === null || submitting) return
            setSubmitting(true)
            try {
              const payload = installMode === 'store'
                ? {
                    domain: installDomain,
                    expectedRevision: installRevision,
                    storeCertificateId: storeCertId,
                    ...(caBundlePem.trim() ? { caBundlePem } : {}),
                  }
                : {
                    domain: installDomain,
                    expectedRevision: installRevision,
                    fullchainPem,
                    privateKeyPem,
                  }
              await apiPost(`/api/accounts/${encodeURIComponent(username)}/certificates/install`, payload)
              pushToast({ title: translate(locale, 'xpanelOps.security.certificateInstalled'), description: installDomain, tone: 'ok' })
              setInstallOpen(false)
              setFullchainPem('')
              setPrivateKeyPem('')
              setCaBundlePem('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={translate(locale, 'xpanelOps.common.domain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={installDomain}
                onValueChange={setInstallDomain}
                options={(data?.domains ?? []).map(d => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>

          <Tabs
            value={installMode}
            onValueChange={(v) => setInstallMode(v as 'paste' | 'store')}
            items={[
              {
                value: 'paste',
                label: translate(locale, 'xpanelOps.security.pastePem'),
                content: (
                  <div className="ds-form">
                    <Field
                      label={translate(locale, 'xpanelOps.security.certificateCaChainPem')}
                      required
                      problem={isCertificatePem(fullchainPem) ? null : t('forms.certificatePem')}
                    >
                      {({ id }) => (
                        <textarea
                          id={id}
                          dir="ltr"
                          rows={4}
                          value={fullchainPem}
                          onChange={(e) => setFullchainPem(e.target.value)}
                          placeholder="-----BEGIN CERTIFICATE-----"
                          className="ds-input font-mono text-[12px]"
                          required
                        />
                      )}
                    </Field>
                    <Field label={translate(locale, 'xpanelOps.security.privateKeyPem')} required problem={privateKeyMessage(t, privateKeyPem)}>
                      {({ id }) => (
                        <textarea
                          id={id}
                          dir="ltr"
                          rows={4}
                          value={privateKeyPem}
                          onChange={(e) => setPrivateKeyPem(e.target.value)}
                          placeholder={translate(locale, 'xpanelOps.security.pastePemPrivateKeyPkcs')}
                          className="ds-input font-mono text-[12px]"
                          required
                        />
                      )}
                    </Field>
                  </div>
                ),
              },
              {
                value: 'store',
                label: translate(locale, 'xpanelOps.security.sslStorage'),
                content: (
                  <div className="ds-form">
                    <Field label={translate(locale, 'xpanelOps.security.storedCertificate')} required>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={storeCertId}
                          onValueChange={setStoreCertId}
                          options={storeCerts.map(c => ({ value: c.id, label: `${c.label ?? c.commonName ?? c.id} (${c.id})` }))}
                        />
                      )}
                    </Field>
                    <Field
                      label={translate(locale, 'xpanelOps.security.optionalCaBundlePem')}
                      problem={isCertificatePem(caBundlePem) ? null : t('forms.certificatePem')}
                    >
                      {({ id }) => (
                        <textarea
                          id={id}
                          dir="ltr"
                          rows={3}
                          value={caBundlePem}
                          onChange={(e) => setCaBundlePem(e.target.value)}
                          className="ds-input font-mono text-[12px]"
                        />
                      )}
                    </Field>
                  </div>
                ),
              },
            ]}
          />

          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setInstallOpen(false)} disabled={submitting}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" variant="primary" loading={submitting} disabled={!installDomain || (installMode === 'store' && !storeCertId)}>
              {translate(locale, 'xpanelOps.security.installCertificateButton')}
            </Button>
          </div>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.security.removeCertificate')}
        description={translate(locale, 'xpanelOps.security.certificateRemovedFilesStay')}
        targetLabel={removeTarget?.names.join(', ') ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data || !username) return
          await apiDelete(`/api/accounts/${encodeURIComponent(username)}/certificates/${removeTarget.id}`, {
            expectedRevision: data.revision,
          })
          pushToast({ title: translate(locale, 'xpanelOps.security.certificateRemoved'), tone: 'ok' })
          await load()
        }}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 2. Certificate wizard (/security/ssl/issue)
// ---------------------------------------------------------------------------

export function IssueCertificatePage({ surface, section, page }: WorkspacePageProps) {
  const { principal } = useAuth()
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const username = principal?.username ?? ''

  const [selectedDomain, setSelectedDomain] = useState('')
  const [everySubdomain, setEverySubdomain] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const issueJob = useJobRun()
  const [submitError, setError] = useState<{ message: string; unknownOutcome?: boolean; action?: string } | null>(null)
  // The revision the wizard's choice is based on; reset after a retry so the next read applies.
  const [targetRevision, setTargetRevision] = useState<number | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) =>
      username ? apiGet<CertificateWorkspaceView>(`/api/accounts/${encodeURIComponent(username)}/certificates`, { signal }) : null,
    { deps: [username] },
  )
  const error = submitError ?? (loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null)

  useEffect(() => {
    if (!selectedDomain && data && data.domains.length > 0) {
      setSelectedDomain(data.domains[0]!.name)
    }
  }, [data, selectedDomain])

  useEffect(() => {
    if (data && targetRevision === null) setTargetRevision(data.revision)
  }, [data, targetRevision])

  const domainRecord = useMemo(() =>
    data?.domains.find(d => d.name === selectedDomain) ?? null,
    [data?.domains, selectedDomain],
  )
  const existingCert = useMemo(() =>
    domainRecord?.certificateId ? data?.certificates.find(c => c.id === domainRecord.certificateId) ?? null : null,
    [data?.certificates, domainRecord],
  )
  // A certificate that covers every subdomain is renewed as one.
  const hasWildcard = existingCert?.source === 'acme' && existingCert.names.includes(`*.${selectedDomain}`)
  const wildcard = everySubdomain || hasWildcard
  const requested = wildcard ? `*.${selectedDomain}` : selectedDomain

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data && !data.capabilities.issue ? 'host-gated' : 'verified'}
      loading={loading && !data}
      error={error}
      onRetry={() => {
        setError(null)
        return load().then(() => setTargetRevision(null))
      }}
    >
      {data && (
        <Wizard
          steps={[
            {
              id: 'target',
              title: translate(locale, 'xpanelOps.security.selectDomain'),
              description: translate(locale, 'xpanelOps.security.chooseDomainIssueRenewAcme'),
              validate: () => Boolean(selectedDomain),
              content: (
                <div className="grid grid-cols-1 items-end gap-4 @min-[50rem]/page:grid-cols-2">
                  <Field label={translate(locale, 'xpanelOps.common.targetDomain')} required>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={selectedDomain}
                        onValueChange={(name) => {
                          setSelectedDomain(name)
                          setTargetRevision(data.revision)
                        }}
                        options={data.domains.map(d => ({ value: d.name, label: d.name }))}
                      />
                    )}
                  </Field>
                  {existingCert && (
                    <div className="rounded-control border border-line bg-subtle p-4 text-[13px] leading-[20px] text-text-2">
                      {translate(locale, 'xpanelOps.security.currentCertificateExpires')}:{' '}
                      <FormattedTime value={existingCert.notAfter} locale={locale} />
                    </div>
                  )}
                  {selectedDomain && (
                    <Switch
                      checked={wildcard}
                      disabled={hasWildcard}
                      onCheckedChange={setEverySubdomain}
                      label={translate(locale, 'sslStore.run.wildcard')}
                      description={translate(locale, 'sslStore.run.wildcardHint', { name: `\u2066*.${selectedDomain}\u2069` })}
                    />
                  )}
                </div>
              ),
            },
            {
              id: 'review',
              title: translate(locale, 'xpanelOps.security.reviewIssue'),
              description: translate(locale, 'xpanelOps.security.confirmAcmeIssuanceDetailsBefore'),
              content: (
                <div className="space-y-2 text-[14px] leading-[22px] text-text-2">
                  <p>
                    {translate(locale, wildcard ? 'xpanelOps.security.challengeMethodDns01' : 'xpanelOps.security.challengeMethodHttp01OverPort')}
                  </p>
                  {!data.capabilities.issue && (
                    <ErrorState
                      title={t('states.hostGated')}
                      message={translate(locale, 'xpanelOps.security.hostAcmeIssuanceAgentNot')}
                    />
                  )}
                </div>
              ),
            },
          ]}
          dryRunPlan={selectedDomain ? [
            `${translate(locale, 'xpanelOps.security.issueRenewAcmeCertificate')}: ${requested}`,
            translate(locale, 'xpanelOps.security.reconcileNginxTlsServerBlock'),
          ] : []}
          summaryItems={[
            { label: translate(locale, 'xpanelOps.common.domain'), value: <Bdi>{requested || '—'}</Bdi> },
            { label: translate(locale, 'xpanelOps.security.challenge'), value: <Bdi>{wildcard ? 'DNS-01' : 'HTTP-01'}</Bdi> },
            {
              label: translate(locale, 'xpanelOps.security.revision'),
              value: String(targetRevision ?? data.revision),
            },
          ]}
          submitLabel={translate(locale, 'xpanelOps.security.issueCertificate')}
          submitting={submitting}
          onSubmit={async () => {
            if (!selectedDomain || !username || targetRevision === null) return
            setSubmitting(true)
            setError(null)
            try {
              // The order runs as a job: its meter shows each step until the certificate is installed.
              const issued = await issueJob.follow<IssuedCertificate>(apiPost<JobStarted>(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
                domain: requested,
                expectedRevision: targetRevision,
                ...(existingCert?.source === 'acme' ? { certificateId: existingCert.id } : {}),
              }))
              pushToast(issuedToast(locale, translate(locale, 'xpanelOps.security.certificateIssued'), issued))
              void navigate('/security/ssl')
            } catch (err) {
              setError({ ...formatApiError(err, t('states.errorDefaultBody')), action: translate(locale, 'xpanelOps.security.issueCertificate') })
            } finally {
              setSubmitting(false)
            }
          }}
        />
      )}
      {issueJob.job && <JobProgress job={issueJob.job} />}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 3. Certificate files (/security/ssl/files)
// ---------------------------------------------------------------------------

export function CertificateFilesPage({ surface, section, page }: WorkspacePageProps) {
  const { principal } = useAuth()
  const store = useSslStore(principal?.username ? `/api/accounts/${encodeURIComponent(principal.username)}/ssl` : null)
  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={store.loading && !store.ready}
      skeletonMode="table"
      error={store.error}
      onRetry={store.reload}
      primaryAction={store.createAction}
    >
      {store.view}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 4. Account security (/security/account)
// ---------------------------------------------------------------------------

interface AccountSecuritySummaryResponse {
  readonly accountSecuritySummary: {
    readonly totpEnabled: boolean
    readonly activeSessions: number | null
    readonly apiTokens: number | null
    readonly sshKeys: number | null
  } | null
  readonly authPersonal: {
    readonly state: 'ready' | 'denied'
    readonly canChangePassword: boolean
    readonly canReadSessions: boolean
    readonly canRevokeSessions: boolean
    readonly canReadSshKeys: boolean
    readonly canReadApiTokens: boolean
    readonly canManageApiTokens: boolean
    readonly username: string
  }
}

interface SessionItem {
  readonly id: string
  readonly current: boolean
  readonly ip: string | null
  readonly userAgent: string | null
  readonly mfaVerified: boolean
  readonly createdAt: string
  readonly lastSeenAt: string
  readonly expiresAt: string
}

export function AccountSecurityPage(props: WorkspacePageProps) {
  const { principal } = useAuth()
  if (principal?.kind === 'team') {
    return (
      <OpsPageShell {...props}>
        <ApiAccessPanel surface="account" />
      </OpsPageShell>
    )
  }
  return <OwnerSecurity {...props} />
}

function OwnerSecurity({ surface, section, page }: WorkspacePageProps) {
  const [searchParams] = useSearchParams()
  const { me, logout } = useAuth()
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const sum = await apiGet<AccountSecuritySummaryResponse>('/api/account/security/summary', { signal })
    const sessRes = sum.authPersonal.canReadSessions
      ? await readIfAllowed(apiGet<{ sessions: readonly SessionItem[] }>('/api/auth/sessions', { signal }), { sessions: [] })
      : { sessions: [] }
    return { summary: sum, sessions: sessRes.sessions }
  })
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const summary = data?.summary ?? null
  const sessions = useMemo<readonly SessionItem[]>(() => data?.sessions ?? [], [data])

  // Password form
  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [pwBusy, setPwBusy] = useState(false)

  const mfaMode = me?.mfaMode ?? 'disabled'
  const totpEnabled = summary?.accountSecuritySummary?.totpEnabled ?? me?.totpEnabled ?? false

  const stats = useMemo<StatItem[]>(() => {
    const s = summary?.accountSecuritySummary
    return [
      {
        id: 'totp',
        label: translate(locale, 'xpanelOps.security.twofactorAuth'),
        value: totpEnabled ? translate(locale, 'xpanelOps.security.enabled') : translate(locale, 'xpanelOps.security.off'),
        badge: {
          tone: totpEnabled ? 'ok' : mfaMode === 'disabled' ? 'neutral' : 'warn',
          label: mfaMode === 'disabled' ? translate(locale, 'xpanelOps.security.devDisabled') : totpEnabled ? t('common.active') : translate(locale, 'xpanelOps.security.optional'),
        },
      },
      {
        id: 'sessions',
        label: translate(locale, 'xpanelOps.security.activeSessions'),
        value: s?.activeSessions !== null && s?.activeSessions !== undefined ? formatNumber(s.activeSessions, locale) : '—',
      },
      ...(summary?.authPersonal.canReadApiTokens ? [{
        id: 'tokens',
        label: translate(locale, 'xpanelOps.security.apiTokens'),
        value: s?.apiTokens !== null && s?.apiTokens !== undefined ? formatNumber(s.apiTokens, locale) : '—',
      }] : []),
      ...(summary?.authPersonal.canReadSshKeys ? [{
        id: 'ssh',
        label: translate(locale, 'xpanelOps.security.sshKeys'),
        value: s?.sshKeys !== null && s?.sshKeys !== undefined ? formatNumber(s.sshKeys, locale) : '—',
      }] : []),
    ]
  }, [summary, totpEnabled, mfaMode, locale, t])

  const sessionColumns = useMemo<DataTableColumn<SessionItem>[]>(() => [
    {
      id: 'agent',
      header: translate(locale, 'xpanelOps.security.client'),
      cell: r => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">
            {r.userAgent || translate(locale, 'xpanelOps.security.browserSession')}{' '}
            {r.current && <StatusBadge tone="ok" label={translate(locale, 'xpanelOps.security.current')} />}
          </div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.ip ?? '—'}</TechnicalCode></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'lastSeen',
      header: translate(locale, 'xpanelOps.security.lastActive'),
      cell: r => <FormattedTime value={r.lastSeenAt} locale={locale} />,
      sortValue: r => r.lastSeenAt,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: translate(locale, 'xpanelOps.security.expiresHeader'),
      cell: r => <FormattedTime value={r.expiresAt} locale={locale} />,
      mobileRole: 'metric',
    },
  ], [locale])

  const sessionActions: readonly RowAction<SessionItem>[] = [
    {
      id: 'revoke',
      action: r => (
        <Button
          variant="danger"
          size="sm"
          disabled={!summary?.authPersonal.canRevokeSessions || r.current}
          onClick={async () => {
            try {
              await apiDelete(`/api/auth/sessions/${r.id}`)
              pushToast({ title: translate(locale, 'xpanelOps.security.sessionRevoked'), tone: 'ok' })
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            }
          }}
        >
          {translate(locale, 'xpanelOps.security.revoke')}
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !summary}
      error={error}
      onRetry={load}
    >
      {summary && (
        <div className="space-y-6">
          <StatStrip items={stats} />

          <Tabs
            defaultValue={searchParams.has('external') ? 'identities' : '2fa'}
            items={[
              {
                value: '2fa',
                label: translate(locale, 'xpanelOps.security.twofactorAuth'),
                content: <TwoFactorPanel onChanged={load} />,
              },
              {
                value: 'passkeys',
                label: translate(locale, 'xpanelOps.security.passkeys'),
                content: <PasskeysPanel />,
              },
              {
                value: 'questions',
                label: translate(locale, 'xpanelOps.security.securityQuestions'),
                content: <SecurityQuestionsPanel totpEnabled={totpEnabled} />,
              },
              {
                value: 'identities',
                label: translate(locale, 'xpanelOps.security.linkedIdentities'),
                content: <ExternalIdentitiesPanel />,
              },
              {
                value: 'sessions',
                label: translate(locale, 'xpanelOps.security.activeSessions'),
                content: (
                  <DataTable
                    rows={sessions}
                    columns={sessionColumns}
                    rowActions={sessionActions}
                    getRowId={r => r.id}
                    getRowLabel={r => r.ip ?? r.id}
                    toolbarExtra={
                      summary.authPersonal.canRevokeSessions ? (
                        <Button
                          variant="secondary"
                          size="sm"
                          disabled={sessions.filter(s => !s.current).length === 0}
                          onClick={async () => {
                            try {
                              await apiPost('/api/auth/sessions/revoke-others', {})
                              pushToast({ title: translate(locale, 'xpanelOps.security.otherSessionsRevoked'), tone: 'ok' })
                              await load()
                            } catch (err) {
                              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                            }
                          }}
                        >
                          {translate(locale, 'xpanelOps.security.revokeOtherSessions')}
                        </Button>
                      ) : null
                    }
                  />
                ),
              },
              {
                value: 'tokens',
                label: t('apiAccess.title'),
                content: (
                  <ApiAccessPanel surface="account" canManage={summary.authPersonal.canManageApiTokens} />
                ),
              },
              {
                value: 'password',
                label: translate(locale, 'xpanelOps.security.password'),
                content: (
                  <Card>
                    <CardHeader title={t('auth.changePasswordTitle')} />
                    <CardBody>
                      <Form
                        className="ds-form"
                        onSubmit={async (e: FormEvent) => {
                          e.preventDefault()
                          setPwBusy(true)
                          try {
                            await apiPost('/api/auth/change-password', { currentPassword, newPassword }, { silentAuth: true })
                            pushToast({ title: t('auth.updatePasswordButton'), tone: 'ok' })
                            await logout()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setPwBusy(false)
                          }
                        }}
                      >
                        <div className="grid grid-cols-1 gap-4 @min-[50rem]/page:grid-cols-3">
                          <Field label={t('auth.currentPasswordLabel')} required>
                            {({ id }) => (
                              <Input id={id} type="password" value={currentPassword} onChange={(e) => setCurrentPassword(e.target.value)} allowPasswordToggle required />
                            )}
                          </Field>
                          <Field label={t('auth.newPasswordLabel')} required problem={newPassword.length < PASSWORD_MIN ? t('auth.passwordMinLength') : null}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="password"
                                value={newPassword}
                                onChange={(e) => setNewPassword(e.target.value)}
                                onGenerate={generated => {
                                  setNewPassword(generated)
                                  setConfirmPassword(generated)
                                }}
                                required
                              />
                            )}
                          </Field>
                          <Field label={t('auth.confirmPasswordLabel')} required problem={newPassword === confirmPassword ? null : t('auth.passwordMismatch')}>
                            {({ id }) => (
                              <Input id={id} type="password" value={confirmPassword} onChange={(e) => setConfirmPassword(e.target.value)} allowPasswordToggle required />
                            )}
                          </Field>
                        </div>
                        <div>
                          <Button type="submit" variant="primary" loading={pwBusy} disabled={!summary.authPersonal.canChangePassword}>
                            {t('auth.updatePasswordButton')}
                          </Button>
                        </div>
                      </Form>
                    </CardBody>
                  </Card>
                ),
              },
            ].filter(item =>
              item.value === 'tokens' ? summary.authPersonal.canReadApiTokens
                : item.value === 'questions' || item.value === 'identities' ? !me?.impersonation : true)}
          />
        </div>
      )}

    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 5. Web application firewall (/security/waf)
// ---------------------------------------------------------------------------

interface AccountWafView {
  readonly server: {
    readonly requestsPerSecond: number
    readonly burst: number
    readonly deniedResponse: number
    readonly modsecurity: boolean
    readonly lists: { readonly addresses: number; readonly paths: number; readonly userAgents: number }
  } | null
  readonly live: {
    readonly crsVersion: string | null
    readonly active: { readonly lists: boolean | null; readonly modsecurity: boolean | null }
  } | null
  readonly clientMaxBodyMb: number
  readonly revision: string
  readonly domains: readonly ProtectedDomain[]
  readonly aiCrawlers: AiCrawlerList
}

interface ProtectedDomain {
  readonly domain: string
  readonly modsecurity: boolean
  readonly blockAiCrawlers: boolean
}

export function WafPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [busyDomain, setBusyDomain] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountWafView>('/api/account/sec/waf', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'modsec',
      label: translate(locale, 'xpanelOps.security.serverModsecurity'),
      value: data?.server?.modsecurity ? t('common.enabled') : t('common.disabled'),
      badge: { tone: data?.server?.modsecurity ? 'ok' : 'neutral', label: data?.server?.modsecurity ? t('common.active') : t('common.disabled') },
    },
    {
      id: 'crs',
      label: translate(locale, 'xpanelOps.security.owaspCrsVersion'),
      value: data?.live?.crsVersion ? <Bdi>{toAsciiDigits(data.live.crsVersion)}</Bdi> : '—',
    },
    {
      id: 'rate',
      label: translate(locale, 'xpanelOps.security.rateLimitReqS'),
      value: data?.server ? formatNumber(data.server.requestsPerSecond, locale) : '—',
    },
    {
      id: 'body',
      label: t('common.largestUpload'),
      value: data ? formatMib(data.clientMaxBodyMb, locale) : '—',
    },
  ], [data, locale, t])

  const save = async (row: ProtectedDomain, choice: { readonly modsecurity: boolean } | { readonly blockAiCrawlers: boolean }) => {
    if (!data) return
    setBusyDomain(row.domain)
    try {
      await apiPut<Omit<AccountWafView, 'live'>>('/api/account/sec/waf', { domain: row.domain, ...choice, expectedRevision: data.revision })
      await load()
      pushToast({ title: translate(locale, 'xpanelOps.security.wafSettingUpdated'), description: row.domain, tone: 'ok' })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setBusyDomain(null)
    }
  }

  const choice = (row: ProtectedDomain, on: boolean, label: string, change: (on: boolean) => Parameters<typeof save>[1]) => (
    <Switch checked={on} disabled={busyDomain !== null} label={`${label}: ${row.domain}`} labelHidden onCheckedChange={next => void save(row, change(next))} />
  )
  const wafLabel = translate(locale, 'xpanelOps.security.wafProtection')
  const crawlersLabel = translate(locale, 'xpanelOps.security.blockAiCrawlers')
  const columns: DataTableColumn<ProtectedDomain>[] = [
    {
      id: 'domain',
      header: translate(locale, 'xpanelOps.common.domain'),
      cell: r => <TechnicalCode>{r.domain}</TechnicalCode>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    { id: 'waf', header: wafLabel, mobileRole: 'detail', cell: r => choice(r, r.modsecurity, wafLabel, modsecurity => ({ modsecurity })) },
    { id: 'crawlers', header: crawlersLabel, mobileRole: 'detail', cell: r => choice(r, r.blockAiCrawlers, crawlersLabel, blockAiCrawlers => ({ blockAiCrawlers })) },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: t('common.refresh'),
        icon: <RefreshCw className="size-4" />,
        onClick: () => { void load() },
      }}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.domains}
            columns={columns}
            getRowId={r => r.domain}
            getRowLabel={r => r.domain}
          />
          <StatStrip items={stats} />
          <Card>
            <CardHeader title={translate(locale, 'xpanelOps.security.aiCrawlers')} subtitle={translate(locale, 'xpanelOps.security.aiCrawlersHint')} />
            <CardBody className="@container/crawlers"><AiCrawlerNames list={data.aiCrawlers} /></CardBody>
          </Card>
        </div>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 6. IP blocker (/security/ip-blocker)
// ---------------------------------------------------------------------------

interface IpBlockerView {
  readonly revision: string
  readonly limit: number
  readonly updatedAt: string | null
  readonly entries: readonly { readonly entry: string; readonly first: string; readonly last: string }[]
}

export function IpBlockerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [addOpen, setAddOpen] = useState(false)
  const [addRevision, setAddRevision] = useState<string | null>(null)
  const [addressInput, setAddressInput] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<IpBlockerView>('/api/account/ip-blocker', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const columns = useMemo<DataTableColumn<IpBlockerView['entries'][number]>[]>(() => [
    {
      id: 'entry',
      header: translate(locale, 'xpanelOps.security.blockedRule'),
      cell: r => <TechnicalCode>{r.entry}</TechnicalCode>,
      sortValue: r => r.entry,
      mobileRole: 'primary',
    },
    {
      id: 'range',
      header: translate(locale, 'xpanelOps.security.ipRange'),
      cell: r => <TechnicalCode>{r.first === r.last ? r.first : `${r.first} — ${r.last}`}</TechnicalCode>,
      mobileRole: 'secondary',
    },
  ], [locale])

  const rowActions: readonly RowAction<IpBlockerView['entries'][number]>[] = [
    {
      id: 'unblock',
      action: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveTarget(r.entry)}>
          {translate(locale, 'xpanelOps.security.unblock')}
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      skeletonMode="table"
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.security.blockAddress'),
        icon: <Plus className="size-4" />,
        onClick: () => {
          setAddRevision(data?.revision ?? null)
          setAddOpen(true)
        },
      }}
    >
      {data && (
        <DataTable
          rows={data.entries}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.entry}
          getRowLabel={r => r.entry}
          emptyTitle={translate(locale, 'xpanelOps.security.noBlockedAddresses')}
          emptyDescription={translate(locale, 'xpanelOps.security.blockIpv4Ipv6CidrBlock')}
        />
      )}

      <Dialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title={translate(locale, 'xpanelOps.security.blockIpAddressRange')}
      >
        <Form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || !addRevision || submitting) return
            setSubmitting(true)
            try {
              await apiPost<IpBlockerView>('/api/account/ip-blocker', {
                expectedRevision: addRevision,
                add: addressInput.trim(),
              })
              await load()
              setAddressInput('')
              setAddOpen(false)
              pushToast({ title: translate(locale, 'xpanelOps.security.addressBlocked'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field
            label={translate(locale, 'xpanelOps.security.ipAddressRangeCidrDomain')}
            hint={translate(locale, 'xpanelOps.security.examples20301135')}
            required
          >
            {({ id }) => (
              <Input id={id} value={addressInput} onChange={(e) => setAddressInput(e.target.value)} technicalLtr required />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{translate(locale, 'xpanelOps.security.blockAddressButton')}</Button>
          </div>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.security.unblockAddress')}
        description={translate(locale, 'xpanelOps.security.addressOpenSitesAgainBlock')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={translate(locale, 'xpanelOps.security.unblock')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiPost<IpBlockerView>('/api/account/ip-blocker', {
            expectedRevision: data.revision,
            remove: removeTarget,
          })
          await load()
          pushToast({ title: translate(locale, 'xpanelOps.security.addressUnblocked'), tone: 'ok' })
        }}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 7. Hotlink protection (/security/hotlink)
// ---------------------------------------------------------------------------

interface HotlinkDirectiveView {
  readonly context: { readonly domainId: string; readonly domainName: string; readonly engine: string }
  readonly document: { readonly exists: boolean; readonly revision: string }
  readonly managed: boolean
  readonly model: {
    readonly enabled: boolean
    readonly allowedHosts: readonly string[]
    readonly extensions: readonly string[]
    readonly allowEmptyReferrer: boolean
    readonly redirectUrl: string | null
  }
  readonly capabilities: { readonly canSave: boolean; readonly reason: string | null }
}

export function HotlinkProtectionPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { domains, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()
  const [domainId, setDomainId] = useState('')
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    if (!domainId && domains.length > 0) setDomainId(domains[0]!.id)
  }, [domains, domainId])

  const { data: view, loading, error: loadError, reload: loadDirective } = useLiveResource(
    async (signal) =>
      domainId ? apiGet<HotlinkDirectiveView>(`/api/domains/${domainId}/web-directives/hotlink`, { signal }) : null,
    { deps: [domainId] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const savedPolicy = useMemo(
    () =>
      view
        ? {
            enabled: view.model.enabled,
            hostsText: view.model.allowedHosts.join('\n'),
            extensionsText: view.model.extensions.join(', '),
            allowEmpty: view.model.allowEmptyReferrer,
            redirectUrl: view.model.redirectUrl ?? '',
            revision: view.document.revision,
          }
        : null,
    [view],
  )
  const policyForm = useLiveForm(savedPolicy, {
    enabled: false,
    hostsText: '',
    extensionsText: '',
    allowEmpty: true,
    redirectUrl: '',
    revision: '',
  })
  const { enabled, hostsText, extensionsText, allowEmpty, redirectUrl } = policyForm.values
  const setEnabled = (value: boolean) => policyForm.set('enabled', value)
  const setHostsText = (value: string) => policyForm.set('hostsText', value)
  const setExtensionsText = (value: string) => policyForm.set('extensionsText', value)
  const setAllowEmpty = (value: boolean) => policyForm.set('allowEmpty', value)
  const setRedirectUrl = (value: string) => policyForm.set('redirectUrl', value)
  const selectDomain = (id: string) => {
    policyForm.discard()
    setDomainId(id)
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={view && !view.capabilities.canSave ? 'host-gated' : 'verified'}
      loading={domainsLoading || (loading && !view)}
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : loadDirective}
    >
      {view && (
        <Card>
          <CardHeader
            title={translate(locale, 'xpanelOps.security.hotlinkPolicy')}
            subtitle={view.capabilities.canSave
              ? `${translate(locale, 'xpanelOps.common.domain')}: ${view.context.domainName}`
              : translate(locale, 'xpanelOps.security.apacheHtaccessHotlinkDirectivesUnavailable')}
            actions={
              domains.length > 0 ? (
                <div className="min-w-[200px]">
                  <Select
                    value={domainId}
                    ariaLabel={translate(locale, 'xpanelOps.common.domain')}
                    options={domains.map(d => ({ value: d.id, label: d.name }))}
                    onValueChange={selectDomain}
                  />
                </div>
              ) : null
            }
          />
          <CardBody>
            <Form
              className="ds-form"
              onSubmit={async (e: FormEvent) => {
                e.preventDefault()
                if (!view || saving) return
                setSaving(true)
                try {
                  const allowedHosts = hostsText.split(/[\r\n,\s]+/).map(s => s.trim()).filter(Boolean)
                  const extensions = extensionsText.split(/[,\s]+/).map(s => s.trim().replace(/^\./, '')).filter(Boolean)
                  await apiPut<HotlinkDirectiveView>(`/api/domains/${domainId}/web-directives/hotlink`, {
                    expectedRevision: policyForm.values.revision,
                    model: {
                      enabled,
                      allowedHosts,
                      extensions,
                      allowEmptyReferrer: allowEmpty,
                      redirectUrl: redirectUrl.trim() ? redirectUrl.trim() : null,
                    },
                  })
                  policyForm.markSaved()
                  await loadDirective()
                  pushToast({ title: translate(locale, 'xpanelOps.security.hotlinkProtectionSaved'), tone: 'ok' })
                } catch (err) {
                  pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                } finally {
                  setSaving(false)
                }
              }}
            >
              <LiveFormNotice form={policyForm} />
              <div className="grid grid-cols-1 gap-4 @min-[50rem]/page:grid-cols-2">
                <Switch
                  checked={enabled}
                  onCheckedChange={setEnabled}
                  disabled={!view.capabilities.canSave}
                  label={translate(locale, 'xpanelOps.security.enableHotlinkProtection')}
                />
                <Switch
                  checked={allowEmpty}
                  onCheckedChange={setAllowEmpty}
                  disabled={!view.capabilities.canSave}
                  label={translate(locale, 'xpanelOps.security.allowDirectRequestsEmptyReferer')}
                />
                <Field label={translate(locale, 'xpanelOps.security.allowedReferrerDomainsOnePer')} required={enabled}>
                  {({ id }) => (
                    <textarea
                      id={id}
                      dir="ltr"
                      rows={5}
                      value={hostsText}
                      onChange={(e) => setHostsText(e.target.value)}
                      disabled={!view.capabilities.canSave}
                      className="ds-input font-mono text-[13px]"
                    />
                  )}
                </Field>
                <div className="ds-form">
                  <Field label={translate(locale, 'xpanelOps.security.protectedExtensionsCommaseparated')} required={enabled}>
                    {({ id }) => (
                      <Input
                        id={id}
                        value={extensionsText}
                        onChange={(e) => setExtensionsText(e.target.value)}
                        disabled={!view.capabilities.canSave}
                        technicalLtr
                      />
                    )}
                  </Field>
                  <Field label={translate(locale, 'xpanelOps.security.redirectBlockedRequestsUrlOptional')}>
                    {({ id }) => (
                      <Input
                        id={id}
                        value={redirectUrl}
                        onChange={(e) => setRedirectUrl(e.target.value)}
                        disabled={!view.capabilities.canSave}
                        placeholder="https://example.com/blocked.html"
                        technicalLtr
                      />
                    )}
                  </Field>
                </div>
              </div>
              <div>
                <Button type="submit" variant="primary" loading={saving} disabled={!view.capabilities.canSave}>
                  {t('common.save')}
                </Button>
              </div>
            </Form>
          </CardBody>
        </Card>
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 7b. Leech protection (section of /files/directory-privacy)
// ---------------------------------------------------------------------------

interface LeechFolder {
  readonly path: string
  readonly maxLogins: number
  readonly redirectUrl: string
  readonly alertEmail: string | null
  readonly disableUsers: boolean
}

interface LeechFolderStatus extends LeechFolder {
  readonly state: 'applied' | 'not_protected' | 'conflict' | 'outside_document_root' | 'pending'
  readonly flagged: readonly string[]
  readonly disabled: readonly string[]
}

interface LeechProtectionView {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly limit: number
  readonly updatedAt: string | null
  readonly capabilities: { readonly canSave: boolean; readonly reason: string | null }
  readonly folders: readonly LeechFolderStatus[]
}

const emptyLeechFolder: LeechFolder = { path: '', maxLogins: 4, redirectUrl: '', alertEmail: null, disableUsers: false }

/** Leech protection of password-protected folders, shown on the Directory privacy page. */
export function LeechProtectionSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  // `revision` is the read the edit started from; a change saved meanwhile is refused, never overwritten.
  const [editing, setEditing] = useState<{ readonly folder: LeechFolder; readonly isNew: boolean; readonly revision: string } | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<LeechProtectionView>('/api/account/leech-protection', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const canSave = data?.capabilities.canSave === true && data.state !== 'invalid'
  const stateLabel = useCallback((state: LeechFolderStatus['state']): { label: string; tone: 'ok' | 'warn' | 'bad' | 'info' } => {
    switch (state) {
      case 'applied': return { label: translate(locale, 'xpanelOps.security.active'), tone: 'ok' }
      case 'pending': return { label: translate(locale, 'xpanelOps.security.pending'), tone: 'info' }
      case 'not_protected': return { label: translate(locale, 'xpanelOps.security.folderNotPasswordprotected'), tone: 'warn' }
      case 'outside_document_root': return { label: translate(locale, 'xpanelOps.security.outsideWebsiteFolders'), tone: 'warn' }
      default: return { label: translate(locale, 'xpanelOps.security.conflictingHtaccessRules'), tone: 'bad' }
    }
  }, [locale])

  const columns = useMemo<DataTableColumn<LeechFolderStatus>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xpanelOps.security.folder'),
      className: 'sm:min-w-40',
      cell: r => (
        <div className="flex min-w-0 flex-col gap-0.5">
          <TechnicalCode>{r.path}</TechnicalCode>
          <span className="text-[12px] text-muted">
            {translate(locale, 'xpanelOps.security.upCountSigninAddresses2', { count: formatNumber(r.maxLogins, locale) })}
          </span>
        </div>
      ),
      sortValue: r => r.path,
      mobileRole: 'primary',
    },
    {
      id: 'flagged',
      header: translate(locale, 'xpanelOps.security.usersOverLimit'),
      numeric: true,
      cell: r => <span className="tabular-nums text-text-2">{toAsciiDigits(formatNumber(r.flagged.length, locale))}</span>,
      sortValue: r => r.flagged.length,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: translate(locale, 'common.status'),
      cell: r => {
        const s = stateLabel(r.state)
        return <StatusBadge tone={s.tone} label={s.label} />
      },
      mobileRole: 'secondary',
    },
  ], [locale, stateLabel])

  const rowActions: readonly RowAction<LeechFolderStatus>[] = [
    {
      id: 'edit',
      action: r => (
        <Button
          variant="secondary"
          size="sm"
          disabled={!canSave}
          aria-label={translate(locale, 'xpanelOps.security.editPath').replace('{path}', r.path)}
          onClick={() => setEditing({ folder: { path: r.path, maxLogins: r.maxLogins, redirectUrl: r.redirectUrl, alertEmail: r.alertEmail, disableUsers: r.disableUsers }, isNew: false, revision: data?.revision ?? '' })}
        >
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="danger"
          size="sm"
          disabled={!canSave}
          aria-label={translate(locale, 'xpanelOps.security.removeProtectionPath').replace('{path}', r.path)}
          onClick={() => setRemoveTarget(r.path)}
        >
          {translate(locale, 'xpanelOps.security.remove')}
        </Button>
      ),
    },
  ]

  const save = async (e: FormEvent) => {
    e.preventDefault()
    if (!data || !editing || !editing.revision || submitting) return
    setSubmitting(true)
    try {
      const folder = {
        ...editing.folder,
        path: editing.folder.path.trim().replace(/^\/+|\/+$/g, ''),
        redirectUrl: editing.folder.redirectUrl.trim(),
        alertEmail: editing.folder.alertEmail?.trim() ? editing.folder.alertEmail.trim() : null,
      }
      await apiPost<LeechProtectionView>('/api/account/leech-protection', { expectedRevision: editing.revision, folder })
      await load()
      setEditing(null)
      pushToast({ title: translate(locale, 'xpanelOps.security.leechProtectionSaved'), tone: 'ok' })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const reason = data?.capabilities.reason
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xpanelOps.security.leechProtection')}
        subtitle={translate(locale, 'xpanelOps.security.redirectUsersProtectedFolderWho')}
        actions={
          <Button
            variant="secondary"
            disabled={!canSave || (data !== null && data.folders.length >= data.limit)}
            leadingIcon={<Plus className="size-4" aria-hidden="true" />}
            onClick={() => setEditing({ folder: emptyLeechFolder, isNew: true, revision: data?.revision ?? '' })}
          >
            {translate(locale, 'xpanelOps.security.protectFolder')}
          </Button>
        }
      />
      <CardBody className="space-y-4">
      {loading && !data && <TableSkeleton rows={3} columns={4} />}
      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={load} />}
      {data && !data.capabilities.canSave && (
        <EmptyState
          title={translate(locale, 'xpanelOps.security.leechProtectionUnavailableServer')}
          description={reason === 'engine'
            ? translate(locale, 'xpanelOps.security.needsApacheWebServerWhich')
            : translate(locale, 'xpanelOps.security.signinMonitorNotRunningServer')}
        />
      )}
      {data?.state === 'invalid' && (
        <ErrorState title={translate(locale, 'xpanelOps.security.savedLeechProtectionSettingsNeed')} />
      )}
      {data && (data.capabilities.canSave || data.folders.length > 0) && (
        <DataTable
          rows={data.folders}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.path}
          getRowLabel={r => r.path}
          emptyTitle={translate(locale, 'xpanelOps.security.noFoldersUnderLeechProtection')}
          emptyDescription={translate(locale, 'xpanelOps.security.protectPasswordprotectedFolderUserWho')}
        />
      )}

      <Dialog
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing?.isNew ? translate(locale, 'xpanelOps.security.protectFolder') : translate(locale, 'xpanelOps.security.editLeechProtection')}
        description={translate(locale, 'xpanelOps.security.folderMustAlreadyPasswordprotectedDirectory')}
      >
        {editing && (
          <Form className="ds-form" onSubmit={(e) => { void save(e) }}>
            <FolderPathField
              label={translate(locale, 'xpanelOps.security.folder')}
              hint={translate(locale, 'xpanelOps.security.relativeHomeFolderExamplePublic')}
              value={editing.folder.path}
              onChange={path => setEditing({ ...editing, folder: { ...editing.folder, path } })}
              disabled={!editing.isNew}
              placeholder="public_html/members"
              required
            />
            <Field
              label={translate(locale, 'xpanelOps.security.signinAddressesAllowed2Hours')}
              hint={translate(locale, 'xpanelOps.security.11000DifferentIpAddresses')}
              required
            >
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={1000}
                  value={String(editing.folder.maxLogins)}
                  onChange={(e) => setEditing({ ...editing, folder: { ...editing.folder, maxLogins: Number(e.target.value) } })}
                  technicalLtr
                  required
                />
              )}
            </Field>
            <Field label={translate(locale, 'xpanelOps.security.redirectUrl')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="url"
                  value={editing.folder.redirectUrl}
                  onChange={(e) => setEditing({ ...editing, folder: { ...editing.folder, redirectUrl: e.target.value } })}
                  placeholder="https://example.com/limit.html"
                  technicalLtr
                  required
                />
              )}
            </Field>
            <Field label={translate(locale, 'xpanelOps.security.alertEmailOptional')}>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  value={editing.folder.alertEmail ?? ''}
                  onChange={(e) => setEditing({ ...editing, folder: { ...editing.folder, alertEmail: e.target.value } })}
                  technicalLtr
                />
              )}
            </Field>
            <Switch
              checked={editing.folder.disableUsers}
              onCheckedChange={(checked) => setEditing({ ...editing, folder: { ...editing.folder, disableUsers: checked } })}
              label={translate(locale, 'xpanelOps.security.disableUsersWhoPassLimit')}
            />
            <div className="flex justify-end gap-3 pt-2">
              <Button variant="secondary" onClick={() => setEditing(null)} disabled={submitting}>{t('common.cancel')}</Button>
              <Button type="submit" variant="primary" loading={submitting}>{t('common.save')}</Button>
            </div>
          </Form>
        )}
      </Dialog>

      <ConfirmDialog
        reversible
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.security.removeLeechProtection')}
        description={translate(locale, 'xpanelOps.security.usersFolderNoLongerRedirected')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={translate(locale, 'xpanelOps.security.remove')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiPost<LeechProtectionView>('/api/account/leech-protection', { expectedRevision: data.revision, remove: removeTarget })
          await load()
          pushToast({ title: translate(locale, 'xpanelOps.security.leechProtectionRemoved'), tone: 'ok' })
        }}
      />
      </CardBody>
    </Card>
  )
}

// ---------------------------------------------------------------------------
// 8. SSH access (/security/ssh)
// ---------------------------------------------------------------------------

interface AccountSshView {
  readonly file: { readonly exists: boolean; readonly revision: string }
  readonly keys: readonly {
    readonly line: number
    readonly type: string
    readonly fingerprint: string
    readonly comment: string
    readonly bits: number | null
    readonly hasOptions: boolean
    readonly allowed: boolean
  }[]
  readonly capacity: { readonly maxKeys: number; readonly used: number }
  readonly login: { readonly enabled: boolean; readonly accountShell: string; readonly planShell: string; readonly port: number | null }
  readonly openSessions?: { readonly state: 'read' | 'unavailable'; readonly count: number | null }
  readonly capabilities: { readonly canAdd: boolean; readonly canRemove: boolean; readonly reason: string | null }
}

export function SshAccessPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const [addOpen, setAddOpen] = useState(false)
  const [addRevision, setAddRevision] = useState<string | null>(null)
  const [keyInput, setKeyInput] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountSshView>('/api/account/ssh/keys', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'shell',
      label: translate(locale, 'xpanelOps.security.sshShell'),
      value: data?.login.enabled ? translate(locale, 'xpanelOps.common.jailed') : t('common.disabled'),
      badge: { tone: data?.login.enabled ? 'ok' : 'neutral', label: data?.login.accountShell ? stateLabel(locale, data.login.accountShell) : '—' },
    },
    {
      id: 'port',
      label: translate(locale, 'xpanelOps.security.sshPort'),
      value: data?.login.port ? String(data.login.port) : '—',
    },
    {
      id: 'keys',
      label: translate(locale, 'xpanelOps.security.authorizedKeys'),
      value: data ? `${formatNumber(data.capacity.used, locale)} / ${formatNumber(data.capacity.maxKeys, locale)}` : '0',
    },
    {
      id: 'sessions',
      label: translate(locale, 'xpanelOps.security.openSshSessions'),
      value: data?.openSessions?.state === 'read' && data.openSessions.count !== null
        ? formatNumber(data.openSessions.count, locale)
        : '—',
    },
  ], [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountSshView['keys'][number]>[]>(() => [
    {
      id: 'comment',
      header: translate(locale, 'xpanelOps.security.keyComment'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.comment || translate(locale, 'xpanelOps.security.unnamedKey')}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.fingerprint}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.comment || r.fingerprint,
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: translate(locale, 'xpanelOps.security.type'),
      cell: r => <TechnicalCode>{r.type}</TechnicalCode>,
      sortValue: r => r.type,
      mobileRole: 'secondary',
    },
    {
      id: 'bits',
      header: translate(locale, 'xpanelOps.security.bits'),
      cell: r => r.bits || '—',
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale])

  const rowActions: readonly RowAction<AccountSshView['keys'][number]>[] = [
    {
      id: 'delete',
      action: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveTarget(r.fingerprint)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.security.addSshKey'),
        icon: <KeyRound className="size-4" />,
        disabled: !data?.capabilities.canAdd,
        onClick: () => {
          setAddRevision(data?.file.revision ?? null)
          setAddOpen(true)
        },
      }}
      secondaryActions={[
        {
          id: 'terminal',
          label: translate(locale, 'xpanelOps.security.openWebTerminal'),
          onSelect: () => { void navigate('/advanced/terminal') },
        },
      ]}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.keys}
            columns={columns}
            rowActions={rowActions}
            getRowId={r => `${r.line}-${r.fingerprint}`}
            getRowLabel={r => r.comment || r.fingerprint}
            emptyTitle={translate(locale, 'xpanelOps.security.noAuthorizedSshKeys')}
            emptyDescription={translate(locale, 'xpanelOps.security.addEd25519EcdsaRsa3072bit')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog open={addOpen} onOpenChange={setAddOpen} title={translate(locale, 'xpanelOps.security.authorizeSshPublicKey')}>
        <Form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!data || addRevision === null || submitting) return
            setSubmitting(true)
            try {
              await apiPost<AccountSshView>('/api/account/ssh/keys', {
                expectedRevision: addRevision,
                key: keyInput.trim(),
              })
              await load()
              setKeyInput('')
              setAddOpen(false)
              pushToast({ title: translate(locale, 'xpanelOps.security.sshKeyAdded'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field
            label={translate(locale, 'xpanelOps.security.publicKeyLine')}
            hint={translate(locale, 'xpanelOps.security.pasteOneOpensshPublicKey')}
            required
          >
            {({ id }) => (
              <textarea
                id={id}
                dir="ltr"
                rows={4}
                value={keyInput}
                onChange={(e) => setKeyInput(e.target.value)}
                placeholder="ssh-ed25519 AAAA..."
                className="ds-input font-mono text-[12px]"
                required
              />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.add')}</Button>
          </div>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={translate(locale, 'xpanelOps.security.removeSshKey')}
        description={translate(locale, 'xpanelOps.security.whoeverUsesKeyNoLonger')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiDelete<AccountSshView>('/api/account/ssh/keys', {
            expectedRevision: data.file.revision,
            fingerprint: removeTarget,
          })
          await load()
          pushToast({ title: translate(locale, 'xpanelOps.security.sshKeyRemoved'), tone: 'ok' })
        }}
      />
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 9. Virus scanner (/security/virus-scanner)
// ---------------------------------------------------------------------------

interface VirusScanFinding {
  readonly path: string
  readonly signature: string
}

interface AccountScanRow {
  readonly jobId: string
  readonly status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
  readonly result: 'pending' | 'clean' | 'infected' | 'error' | 'cancelled' | 'unknown'
  readonly createdAt: string
  readonly finishedAt: string | null
  readonly listComplete: boolean
  readonly infected: readonly VirusScanFinding[]
  readonly summary: {
    readonly scannedDirectories: number | null
    readonly scannedFiles: number | null
    readonly infectedFiles: number
    readonly dataScanned: string | null
  } | null
}

interface AccountVirusScanView {
  readonly observedAt: string
  readonly engine: {
    readonly state: 'read' | 'not_installed' | 'unavailable'
    readonly version: string | null
    readonly signatureVersion: number | null
    readonly signatureDate: string | null
  }
  readonly jobsAvailable: boolean
  readonly limits: { readonly history: number; readonly cooldownMinutes: number; readonly findingsPerScan: number }
  readonly start: { readonly allowed: boolean; readonly reason: string | null; readonly availableAt: string | null }
  readonly scans: readonly AccountScanRow[]
}

export function VirusScannerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [starting, setStarting] = useState(false)
  const [findingsTarget, setFindingsTarget] = useState<AccountScanRow | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource((signal) =>
    apiGet<AccountVirusScanView>('/api/account/virus-scan', { signal }),
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null

  const stats = useMemo<StatItem[]>(() => {
    const eng = data?.engine
    return [
      {
        id: 'engine',
        label: translate(locale, 'xpanelOps.security.clamavEngine'),
        value: eng?.state === 'read' ? (eng.version ? <Bdi>{toAsciiDigits(eng.version)}</Bdi> : t('common.active')) : t('common.unavailable'),
        badge: eng ? {
          tone: eng.state === 'read' ? 'ok' : 'warn',
          label: eng.state === 'read'
            ? t('security.engineState.read')
            : eng.state === 'not_installed' ? t('security.engineState.notInstalled') : t('security.engineState.unavailable'),
        } : undefined,
      },
      {
        id: 'defs',
        label: translate(locale, 'xpanelOps.security.definitionsDb'),
        value: eng?.signatureVersion ? String(eng.signatureVersion) : '—',
        helper: eng?.signatureDate ? <Bdi>{formatDateTime(eng.signatureDate, locale)}</Bdi> : eng ? t('common.unavailable') : undefined,
      },
      {
        id: 'cooldown',
        label: translate(locale, 'xpanelOps.security.cooldownWindow'),
        value: data ? formatDuration(data.limits.cooldownMinutes * 60, locale) : '—',
      },
      {
        id: 'scans',
        label: translate(locale, 'xpanelOps.security.recentScans'),
        value: data ? formatNumber(data.scans.length, locale) : '0',
      },
    ]
  }, [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountScanRow>[]>(() => [
    {
      id: 'created',
      header: translate(locale, 'xpanelOps.security.started'),
      cell: r => <FormattedTime value={r.createdAt} locale={locale} />,
      sortValue: r => r.createdAt,
      mobileRole: 'primary',
    },
    {
      id: 'result',
      header: translate(locale, 'xpanelOps.common.result'),
      cell: r => {
        const tone = r.result === 'clean' ? 'ok' : r.result === 'infected' ? 'bad' : r.result === 'pending' ? 'info' : 'warn'
        return <StatusBadge tone={tone} label={stateLabel(locale, r.result)} />
      },
      sortValue: r => r.result,
      mobileRole: 'metric',
    },
    {
      id: 'files',
      header: translate(locale, 'xpanelOps.security.filesScanned'),
      cell: r => r.summary?.scannedFiles !== null && r.summary?.scannedFiles !== undefined
        ? formatNumber(r.summary.scannedFiles, locale)
        : '—',
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'infected',
      header: translate(locale, 'xpanelOps.security.detections'),
      cell: r => formatNumber(r.infected.length, locale),
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale])

  const rowActions: readonly RowAction<AccountScanRow>[] = [
    {
      id: 'findings',
      action: r => (
        <Button
          variant="secondary"
          size="sm"
          disabled={r.infected.length === 0}
          onClick={() => setFindingsTarget(r)}
        >
          {translate(locale, 'xpanelOps.security.viewFindings')}
        </Button>
      ),
    },
  ]

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.engine.state === 'read' && data.jobsAvailable ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.security.startScan'),
        icon: <ShieldCheck className="size-4" />,
        disabled: !data?.start.allowed || starting,
        onClick: async () => {
          setStarting(true)
          try {
            await apiPost<AccountVirusScanView>('/api/account/virus-scan', {})
            await load()
            pushToast({ title: translate(locale, 'xpanelOps.security.virusScanStarted'), tone: 'ok' })
          } catch (err) {
            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
          } finally {
            setStarting(false)
          }
        },
      }}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.scans}
            columns={columns}
            rowActions={rowActions}
            getRowId={r => r.jobId}
            getRowLabel={r => r.jobId}
            toolbarExtra={
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-3.5" />} onClick={() => { void load() }}>
                {t('common.refresh')}
              </Button>
            }
            emptyTitle={translate(locale, 'xpanelOps.security.noScanHistoryYet')}
            emptyDescription={translate(locale, 'xpanelOps.security.runScanHomeDirectoryInspect')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog
        open={findingsTarget !== null}
        onOpenChange={(open) => { if (!open) setFindingsTarget(null) }}
        title={translate(locale, 'xpanelOps.security.scanFindings')}
      >
        {findingsTarget && (
          <div className="space-y-3">
            {findingsTarget.infected.map((finding, i) => (
              <div key={`${finding.path}-${i}`} className="rounded-control border border-bad-line bg-bad-soft p-3 space-y-1">
                <div className="font-mono text-[13px] text-text"><Bdi>{finding.path}</Bdi></div>
                <div className="text-[12px] text-bad"><Bdi>{finding.signature}</Bdi></div>
              </div>
            ))}
          </div>
        )}
      </Dialog>
    </OpsPageShell>
  )
}
