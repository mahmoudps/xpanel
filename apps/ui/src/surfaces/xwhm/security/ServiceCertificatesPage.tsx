import { useMemo, useState } from 'react'
import { BadgeCheck, KeyRound, RefreshCw, ShieldCheck } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Drawer,
  Field,
  Input,
  LiveFormNotice,
  MessageText,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { isCertificatePem, privateKeyMessage } from '../../../lib/form-rules.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { runToast, type AutoSslRun } from '../../auto-ssl.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface ServiceCertificate {
  readonly subject: string
  readonly issuer: string
  readonly names: readonly string[]
  readonly notBefore: string
  readonly notAfter: string
  readonly daysLeft: number
  readonly fingerprint256: string
  readonly chainLength: number
  readonly coversHostname: boolean | null
}

interface CertificateEndpoint {
  readonly id: 'panel' | 'postfix' | 'dovecot' | 'pure-ftpd'
  readonly ports: readonly number[]
  readonly configPath: string | null
  readonly state: 'observed' | 'missing' | 'unavailable' | 'not-configured' | 'not-installed'
  readonly reason: string | null
  readonly certPath: string | null
  readonly keyPath: string | null
  readonly keyPresent: boolean | null
  readonly certificate: ServiceCertificate | null
  readonly warnings: readonly string[]
}

const SERVICES: Readonly<Record<CertificateEndpoint['id'], string>> = {
  panel: 'xPanel',
  postfix: 'Postfix',
  dovecot: 'Dovecot',
  'pure-ftpd': 'Pure-FTPd',
}

interface CertificatesServiceDetail {
  readonly kind: 'certificates'
  readonly observedAt: string
  readonly hostname: string | null
  readonly endpoints: readonly CertificateEndpoint[]
  /** Why mail programs outside cannot send, with the step that ends it. */
  readonly mailClosed: string | null
}

interface WebdiskTlsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly policy: { readonly protocols: readonly string[]; readonly ciphers: string }
  readonly observation: {
    readonly application: 'applied' | 'drift' | 'no_listener'
    readonly listeners: number
    readonly matching: number
  }
}

interface CertificateWorkspaceResp {
  readonly revision: number
  readonly accounts: readonly { readonly id: string; readonly username: string }[]
  readonly domains: readonly { readonly id: string; readonly accountId: string; readonly name: string }[]
  readonly capabilities: { readonly install: boolean }
}

export function ServiceCertificatesPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'endpoints' | 'tls'>('endpoints')
  const [saving, setSaving] = useState(false)
  const autoSslJob = useJobRun()

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [detailRes, tlsRes, wsRes] = await Promise.allSettled([
      apiGet<CertificatesServiceDetail>('/api/server/services/certificates', { signal }),
      apiGet<WebdiskTlsView>('/api/server/sec/webdisk-tls', { signal }),
      apiGet<CertificateWorkspaceResp>('/api/certificate-workspace', { signal }),
    ])
    if (tlsRes.status === 'rejected' && detailRes.status === 'rejected') throw tlsRes.reason
    return {
      certsDetail: detailRes.status === 'fulfilled' ? detailRes.value : null,
      webdiskTls: tlsRes.status === 'fulfilled' ? tlsRes.value : null,
      workspace: wsRes.status === 'fulfilled' ? wsRes.value : null,
    }
  })
  const certsDetail = data?.certsDetail ?? null
  const webdiskTls = data?.webdiskTls ?? null
  const workspace = data?.workspace ?? null

  const savedTls = useMemo(
    () =>
      webdiskTls
        ? {
            tls12: webdiskTls.policy.protocols.includes('TLSv1.2'),
            tls13: webdiskTls.policy.protocols.includes('TLSv1.3'),
            ciphers: webdiskTls.policy.ciphers,
            revision: webdiskTls.revision,
          }
        : null,
    [webdiskTls],
  )
  const tlsForm = useLiveForm(savedTls, {
    tls12: true,
    tls13: true,
    ciphers: 'ECDHE+AESGCM:ECDHE+CHACHA20',
    revision: '',
  })
  const { tls12, tls13, ciphers } = tlsForm.values
  const setTls12 = (value: boolean) => tlsForm.set('tls12', value)
  const setTls13 = (value: boolean) => tlsForm.set('tls13', value)
  const setCiphers = (value: string) => tlsForm.set('ciphers', value)

  // Install certificate drawer
  // The revision the install drawer was opened on, so a concurrent change is refused (409)
  const [installOpen, setInstallOpenState] = useState(false)
  const [installRevision, setInstallRevision] = useState<number | null>(null)
  const setInstallOpen = (open: boolean) => {
    if (open) setInstallRevision(workspace?.revision ?? null)
    setInstallOpenState(open)
  }
  const [chosenDomain, setSelectedDomain] = useState('')
  const selectedDomain = chosenDomain || (workspace?.domains[0]?.name ?? '')
  const [panelOpen, setPanelOpen] = useState(false)
  // This page is open at the panel's name.
  const [panelName, setPanelName] = useState(window.location.hostname)
  const [termsAccepted, setTermsAccepted] = useState(false)
  const panelJob = useJobRun()
  const panelMoves = panelName !== '' && panelName !== window.location.hostname
  const [fullchainPem, setFullchainPem] = useState('')
  const [privateKeyPem, setPrivateKeyPem] = useState('')

  const tlsStatus = (view: WebdiskTlsView): { readonly tone: StatusTone; readonly label: string } => {
    if (view.state === 'invalid') {
      return { tone: 'warn', label: t('xwhmSecurity.serviceCertificates.savedPolicyNotValidDefault') }
    }
    if (view.observation.application === 'applied') {
      return { tone: 'ok', label: t('xwhmSecurity.serviceCertificates.appliedHost') }
    }
    return view.observation.application === 'no_listener'
      ? { tone: 'neutral', label: t('xwhmSecurity.serviceCertificates.noWebDiskCalendarListener') }
      : { tone: 'warn', label: t('xwhmSecurity.common.hostDiffersPolicy') }
  }

  const handleSaveTls = async () => {
    if (!webdiskTls) return
    const protocols: string[] = []
    if (tls12) protocols.push('TLSv1.2')
    if (tls13) protocols.push('TLSv1.3')
    if (!protocols.length) {
      pushToast({ tone: 'bad', title: t('xwhmSecurity.common.selectLeastOneTlsProtocol') })
      return
    }
    setSaving(true)
    try {
      await apiPut<WebdiskTlsView>('/api/server/sec/webdisk-tls', {
        expectedRevision: tlsForm.values.revision,
        policy: { protocols, ciphers: ciphers.trim() },
      })
      tlsForm.markSaved()
      pushToast({ tone: 'ok', title: t('xwhmSecurity.serviceCertificates.webDiskTlsPolicyApplied') })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleInstall = async () => {
    if (!workspace) return
    const domainObj = workspace.domains.find((d) => d.name === selectedDomain)
    const accountObj = domainObj ? workspace.accounts.find((a) => a.id === domainObj.accountId) : null
    if (!domainObj || !accountObj) return
    setSaving(true)
    try {
      await apiPost('/api/certificate-workspace/install', {
        username: accountObj.username,
        domain: domainObj.name,
        expectedRevision: installRevision ?? workspace.revision,
        fullchainPem: fullchainPem.trim(),
        privateKeyPem: privateKeyPem.trim(),
      })
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.serviceCertificates.certificateInstalled'),
        description: domainObj.name,
      })
      setInstallOpen(false)
      setFullchainPem('')
      setPrivateKeyPem('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.serviceCertificates.certificateInstallationFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handlePanelCertificate = async () => {
    setSaving(true)
    try {
      const started = await apiPost<JobStarted>('/api/server/panel-access/certificate', { name: panelName, acceptTerms: termsAccepted })
      setPanelOpen(false)
      await panelJob.follow(Promise.resolve(started))
      pushToast({ tone: 'ok', title: t('xwhmSecurity.serviceCertificates.panelCertificateIssued'), description: panelName })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.serviceCertificates.panelCertificateFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRunAutoSsl = async () => {
    setSaving(true)
    try {
      pushToast(runToast(locale, await autoSslJob.follow<AutoSslRun>(apiPost<JobStarted>('/api/server/ssl/autossl/run', {}))))
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.serviceCertificates.autosslFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const columns = useMemo<DataTableColumn<CertificateEndpoint>[]>(
    () => [
      {
        id: 'endpoint',
        header: t('xwhmSecurity.serviceCertificates.serviceEndpoint'),
        sortValue: (row) => row.id,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text"><Bdi>{SERVICES[row.id]}</Bdi></span>
            {row.ports.length > 0 && (
              <span className="text-[12px] text-muted font-mono tabular-nums">
                <Bdi>{row.ports.map((p) => `:${p}`).join(', ')}</Bdi>
              </span>
            )}
          </div>
        ),
      },
      {
        id: 'names',
        header: t('xwhmSecurity.serviceCertificates.certificate'),
        className: 'sm:min-w-48',
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="flex min-w-0 flex-col gap-1 text-[13px] leading-(--ds-lh-13) wrap-anywhere">
            {row.certificate ? (
              <>
                <span className="font-mono text-text-2">
                  <Bdi>{row.certificate.names.join(', ') || row.certificate.subject}</Bdi>
                </span>
                <span className="text-muted">
                  {t('xwhmSecurity.serviceCertificates.issuedBy')} <Bdi>{row.certificate.issuer}</Bdi>
                </span>
              </>
            ) : (
              <span className="text-muted">{reasonLabel(locale, row.reason) ?? '—'}</span>
            )}
            {row.certPath && <span className="font-mono text-[12px] leading-(--ds-lh-12) text-muted"><Bdi>{row.certPath}</Bdi></span>}
          </div>
        ),
      },
      {
        id: 'expires',
        header: t('xwhmSecurity.serviceCertificates.validUntil'),
        className: 'sm:min-w-44',
        sortValue: (row) => row.certificate?.daysLeft ?? -999,
        cell: (row) =>
          row.certificate ? (
            <div className="flex flex-col gap-0.5">
              <span className="text-[13px] text-text" data-ds-ts="true">
                <Bdi>{formatTs(row.certificate.notAfter)}</Bdi>
              </span>
              <span className="text-[12px] text-muted tabular-nums">
                {t('xwhmSecurity.serviceCertificates.daysDaysRemaining', { days: formatNum(row.certificate.daysLeft) })}
              </span>
            </div>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'state',
        header: t('common.status'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        className: 'sm:min-w-60',
        cell: (row) => {
          if (row.state !== 'observed') {
            return <StatusBadge tone={row.state === 'not-installed' ? 'neutral' : 'bad'} label={stateLabel(locale, row.state)} />
          }
          if (row.warnings.length === 0) return <StatusBadge tone="ok" label={t('xwhmSecurity.serviceCertificates.valid')} />
          return (
            <div className="flex flex-wrap gap-2">
              {row.warnings.map(code => <StatusBadge key={code} tone={code === 'expired' ? 'bad' : 'warn'} label={stateLabel(locale, code)} />)}
            </div>
          )
        },
      },
    ],
    [locale, t, formatTs, formatNum],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.serviceCertificates.installCertificate'),
        icon: <KeyRound className="size-4" aria-hidden="true" />,
        disabled: !workspace?.capabilities.install || (workspace?.domains.length ?? 0) === 0,
        onClick: () => setInstallOpen(true),
      }}
      secondaryActions={[
        {
          id: 'autossl',
          label: t('xwhmSecurity.serviceCertificates.runAutossl'),
          icon: <ShieldCheck className="size-4" aria-hidden="true" />,
          onSelect: () => void handleRunAutoSsl(),
        },
        {
          id: 'panel-certificate',
          label: t('xwhmSecurity.serviceCertificates.panelCertificate'),
          icon: <BadgeCheck className="size-4" aria-hidden="true" />,
          onSelect: () => setPanelOpen(true),
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      {autoSslJob.job && <JobProgress job={autoSslJob.job} />}
      {panelJob.job && <JobProgress job={panelJob.job} />}
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'endpoints' | 'tls')}
        items={[
          {
            value: 'endpoints',
            label: t('xwhmSecurity.serviceCertificates.serviceTlsEndpoints'),
            content: certsDetail ? (
              <div className="space-y-4">
                {certsDetail.mailClosed && (
                  <div role="status" className="rounded-control border border-warn-line bg-warn-soft p-4 text-[13px] leading-(--ds-lh-13) text-text wrap-anywhere">
                    <MessageText message={certsDetail.mailClosed} />
                  </div>
                )}
                <DataTable
                  rows={certsDetail.endpoints}
                  columns={columns}
                  getRowId={(row) => `${row.id} ${row.certPath ?? ''}`}
                  getRowLabel={(row) => SERVICES[row.id]}
                  searchPlaceholder={t('xwhmSecurity.serviceCertificates.searchEndpoints')}
                  searchMatcher={(row, q) =>
                    SERVICES[row.id].toLowerCase().includes(q) ||
                    (row.certificate?.names.some((n) => n.toLowerCase().includes(q)) ?? false)
                  }
                />
              </div>
            ) : (
              <HostNoticeCard
                title={t('xwhmSecurity.serviceCertificates.serviceCertificateObservationUnavailable')}
                message={t('xwhmSecurity.serviceCertificates.connectHostAgentInspectLive')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'tls',
            label: t('xwhmSecurity.serviceCertificates.tlsProtocolCipherPolicy'),
            content: (
              <Card>
                <CardHeader
                  title={t('xwhmSecurity.serviceCertificates.webDiskCalendarTlsPolicy')}
                  subtitle={t('xwhmSecurity.serviceCertificates.tlsVersionsOpensslCiphersPorts')}
                  actions={webdiskTls && <StatusBadge {...tlsStatus(webdiskTls)} />}
                />
                <CardBody>
                  <div className="ds-form">
                    <LiveFormNotice form={tlsForm} />
                    <div className="grid gap-x-8 gap-y-4 sm:grid-cols-2">
                      <Switch checked={tls12} onCheckedChange={setTls12} label="TLSv1.2" />
                      <Switch checked={tls13} onCheckedChange={setTls13} label="TLSv1.3" />
                    </div>
                    <Field label={t('xwhmSecurity.serviceCertificates.opensslCipherList')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={ciphers}
                          onChange={(e) => setCiphers(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSaveTls()}>
                    {t('xwhmSecurity.common.savePolicy')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
        ]}
      />

      <Drawer
        open={panelOpen}
        onOpenChange={setPanelOpen}
        title={t('xwhmSecurity.serviceCertificates.panelCertificate')}
        description={t('xwhmSecurity.serviceCertificates.panelCertificateText')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPanelOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} disabled={!panelName || !termsAccepted} onClick={() => void handlePanelCertificate()}>
              {t('xwhmSecurity.serviceCertificates.requestCertificate')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={t('xwhmSecurity.serviceCertificates.panelName')} hint={t('xwhmSecurity.serviceCertificates.panelNameHint')} required>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={panelName}
                maxLength={248}
                technicalLtr
                onChange={(e) => setPanelName(e.target.value.trim().toLowerCase())}
              />
            )}
          </Field>
          {panelMoves && (
            <p role="status" className="rounded-control border border-warn-line bg-warn-soft p-4 text-[13px] leading-(--ds-lh-13) text-text wrap-anywhere">
              {t('xwhmSecurity.serviceCertificates.panelMoves', { name: `\u2066https://${panelName}${window.location.port ? `:${window.location.port}` : ''}\u2069` })}
            </p>
          )}
          <label className="flex min-h-11 cursor-pointer items-center gap-3 text-[14px] leading-(--ds-lh-14)">
            <input type="checkbox" className="size-5 shrink-0 accent-accent" checked={termsAccepted} onChange={(e) => setTermsAccepted(e.target.checked)} />
            <span>
              {t('xwhmSecurity.serviceCertificates.acceptTerms')}{' '}
              <a className="text-accent underline underline-offset-4" href="https://letsencrypt.org/repository/" target="_blank" rel="noopener noreferrer">
                {t('xwhmSecurity.serviceCertificates.readTerms')}<span className="sr-only"> {t('shell.opensInNewTab')}</span>
              </a>
            </span>
          </label>
        </div>
      </Drawer>

      <Drawer
        open={installOpen}
        onOpenChange={setInstallOpen}
        title={t('xwhmSecurity.serviceCertificates.installCertificate')}
        description={t('xwhmSecurity.serviceCertificates.uploadPemFullchainCertificateMatching')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setInstallOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleInstall()}>
              {t('xwhmSecurity.serviceCertificates.installCertificateButton')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={t('xwhmSecurity.serviceCertificates.targetDomain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={selectedDomain}
                onValueChange={setSelectedDomain}
                options={(workspace?.domains ?? []).map((d) => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>
          <Field
            label={t('xwhmSecurity.serviceCertificates.fullchainPemCertificateChain')}
            required
            problem={isCertificatePem(fullchainPem) ? null : t('forms.certificatePem')}
          >
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                value={fullchainPem}
                onChange={(e) => setFullchainPem(e.target.value)}
                placeholder="-----BEGIN CERTIFICATE-----"
                dir="ltr"
                className="ds-input font-mono py-2"
              />
            )}
          </Field>
          <Field label={t('xwhmSecurity.serviceCertificates.privateKeyPem')} required problem={privateKeyMessage(t, privateKeyPem)}>
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                value={privateKeyPem}
                onChange={(e) => setPrivateKeyPem(e.target.value)}
                placeholder={t('xwhmSecurity.serviceCertificates.pastePemPrivateKeyPkcs')}
                dir="ltr"
                className="ds-input font-mono py-2"
              />
            )}
          </Field>
        </div>
      </Drawer>
    </SecurityPageShell>
  )
}
