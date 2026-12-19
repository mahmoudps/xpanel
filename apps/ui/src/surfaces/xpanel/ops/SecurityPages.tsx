import {
  Copy,
  KeyRound,
  Plus,
  RefreshCw,
  Shield,
  ShieldCheck,
  Trash2,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { useNavigate } from 'react-router'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatDuration, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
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
  tr,
  useOwnedDomains,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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

interface SslKeyItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly keyType: 'rsa' | 'ec' | null
  readonly bits: number | null
  readonly curve: string | null
}

interface SslCsrItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly commonName: string | null
  readonly names: readonly string[]
}

interface SslCertificateItem {
  readonly id: string
  readonly label: string | null
  readonly modifiedAt: string
  readonly valid: boolean
  readonly publicKeySha256: string | null
  readonly commonName: string | null
  readonly names: readonly string[]
  readonly issuer: string | null
  readonly selfSigned: boolean | null
  readonly notBefore: string | null
  readonly notAfter: string | null
  readonly fingerprintSha256: string | null
}

interface SslStoreView {
  readonly directory: 'absent' | 'ready' | 'unmanageable'
  readonly keys: readonly SslKeyItem[]
  readonly csrs: readonly SslCsrItem[]
  readonly certificates: readonly SslCertificateItem[]
  readonly keyTypes?: readonly string[]
  readonly defaultKeyType?: string | null
}

function certExpiryTone(notAfter: string): 'ok' | 'warn' | 'bad' {
  const ms = Date.parse(notAfter) - Date.now()
  if (!Number.isFinite(ms) || ms <= 0) return 'bad'
  if (ms <= 30 * 86_400_000) return 'warn'
  return 'ok'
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

  const handleRenew = async (cert: CertificateRow) => {
    if (!data || !username) return
    const targetDomain = cert.assignedDomains[0] ?? cert.names[0]
    if (!targetDomain) return
    try {
      await apiPost(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
        domain: targetDomain,
        certificateId: cert.id,
        expectedRevision: data.revision,
      })
      pushToast({ title: tr(locale, 'Certificate renewed', 'تم تجديد الشهادة'), description: targetDomain, tone: 'ok' })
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
        title: enabled ? tr(locale, 'Force HTTPS enabled', 'تم تفعيل فرض HTTPS') : tr(locale, 'Force HTTPS disabled', 'تم إيقاف فرض HTTPS'),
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
      header: tr(locale, 'Domains covered', 'النطاقات المشمولة'),
      cell: row => (
        <div className="space-y-1">
          <div className="font-medium text-text">
            <TechnicalCode>{row.names.join(', ')}</TechnicalCode>
          </div>
          {row.assignedDomains.length > 0 && (
            <div className="text-[12px] leading-[18px] text-muted">
              {tr(locale, 'Assigned', 'معيّنة')}: <Bdi>{row.assignedDomains.join(', ')}</Bdi>
            </div>
          )}
        </div>
      ),
      sortValue: row => row.names[0] ?? '',
      mobileRole: 'primary',
    },
    {
      id: 'source',
      header: tr(locale, 'Source', 'المصدر'),
      cell: row => <StatusBadge tone={row.source === 'acme' ? 'ok' : 'info'} label={row.source.toUpperCase()} />,
      sortValue: row => row.source,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: tr(locale, 'Expires', 'تنتهي في'),
      cell: row => (
        <div className="inline-flex items-center gap-2">
          <StatusBadge tone={certExpiryTone(row.notAfter)} label={formatDateTime(row.notAfter, locale)} />
        </div>
      ),
      sortValue: row => row.notAfter,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => {
        const domainObj = data?.domains.find(d => d.certificateId === row.id)
        return (
          <div className="inline-flex flex-wrap items-center justify-end gap-2">
            {row.source === 'acme' && data?.capabilities.renew && (
              <Button variant="secondary" size="sm" onClick={() => { void handleRenew(row) }}>
                {tr(locale, 'Renew', 'تجديد')}
              </Button>
            )}
            {domainObj && (
              <Button variant="secondary" size="sm" onClick={() => { void handleForceHttps(domainObj.id, true) }}>
                {tr(locale, 'Force HTTPS', 'فرض HTTPS')}
              </Button>
            )}
            {data?.capabilities.remove && (
              <Button
                variant="danger"
                size="sm"
                iconOnly
                aria-label={t('common.delete')}
                onClick={() => setRemoveTarget(row)}
              >
                <Trash2 className="size-3.5" aria-hidden="true" />
              </Button>
            )}
          </div>
        )
      },
    },
  ], [data, locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      skeletonMode="table"
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Install certificate', 'تثبيت شهادة'),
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
          label: tr(locale, 'Certificate wizard (AutoSSL)', 'معالج إصدار شهادة (AutoSSL)'),
          onSelect: () => { void navigate('/security/ssl/issue') },
        },
        {
          id: 'files',
          label: tr(locale, 'Certificate files & keys', 'ملفات الشهادات والمفاتيح'),
          onSelect: () => { void navigate('/security/ssl/files') },
        },
      ]}
    >
      {data && (
        <DataTable
          rows={data.certificates}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.names.join(', ')}
          searchMatcher={(r, q) => r.names.some(n => n.toLowerCase().includes(q)) || r.fingerprintSha256.toLowerCase().includes(q)}
          emptyTitle={tr(locale, 'No SSL certificates installed', 'لا توجد شهادات SSL مثبتة')}
          emptyDescription={tr(locale, 'Issue an automatic certificate or install a custom PEM certificate.', 'أصدر شهادة تلقائية أو ثبّت شهادة PEM مخصصة.')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={() => { void navigate('/security/ssl/issue') }}>
              {tr(locale, 'Issue certificate', 'إصدار شهادة')}
            </Button>
          }
        />
      )}

      <Dialog
        open={installOpen}
        onOpenChange={setInstallOpen}
        title={tr(locale, 'Install SSL/TLS certificate', 'تثبيت شهادة SSL/TLS')}
        description={tr(locale, 'Bind a certificate and private key to one of your domains.', 'ربط شهادة ومفتاح خاص بأحد نطاقاتك.')}
      >
        <form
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
              pushToast({ title: tr(locale, 'Certificate installed', 'تم تثبيت الشهادة'), description: installDomain, tone: 'ok' })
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
          <Field label={tr(locale, 'Domain', 'النطاق')} required>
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
                label: tr(locale, 'Paste PEM', 'لصق PEM'),
                content: (
                  <div className="ds-form">
                    <Field label={tr(locale, 'Certificate & CA chain (PEM)', 'سلسلة الشهادة (PEM)')} required>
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
                    <Field label={tr(locale, 'Private key (PEM)', 'المفتاح الخاص (PEM)')} required>
                      {({ id }) => (
                        <textarea
                          id={id}
                          dir="ltr"
                          rows={4}
                          value={privateKeyPem}
                          onChange={(e) => setPrivateKeyPem(e.target.value)}
                          placeholder={tr(locale, 'Paste PEM private key (PKCS#8 / RSA)', 'الصق المفتاح الخاص بصيغة PEM (PKCS#8 / RSA)')}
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
                label: tr(locale, 'From SSL storage', 'من مخزن SSL'),
                content: (
                  <div className="ds-form">
                    <Field label={tr(locale, 'Stored certificate', 'الشهادة المحفوظة')} required>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={storeCertId}
                          onValueChange={setStoreCertId}
                          options={storeCerts.map(c => ({ value: c.id, label: `${c.label ?? c.commonName ?? c.id} (${c.id})` }))}
                        />
                      )}
                    </Field>
                    <Field label={tr(locale, 'Optional CA bundle (PEM)', 'حزمة المرجع الاختيارية (PEM)')}>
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
              {tr(locale, 'Install certificate', 'تثبيت الشهادة')}
            </Button>
          </div>
        </form>
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Remove certificate', 'إزالة الشهادة')}
        description={tr(locale, 'Unbind and delete this certificate configuration.', 'فصل هذه الشهادة وحذف إعداداتها.')}
        targetLabel={removeTarget?.names.join(', ')}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data || !username) return
          await apiDelete(`/api/accounts/${encodeURIComponent(username)}/certificates/${removeTarget.id}`, {
            expectedRevision: data.revision,
          })
          pushToast({ title: tr(locale, 'Certificate removed', 'تمت إزالة الشهادة'), tone: 'ok' })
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
  const [submitting, setSubmitting] = useState(false)
  const [submitError, setError] = useState<{ message: string; unknownOutcome?: boolean } | null>(null)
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
        void load().then(() => setTargetRevision(null))
      }}
    >
      {data && (
        <Wizard
          steps={[
            {
              id: 'target',
              title: tr(locale, 'Select domain', 'اختيار النطاق'),
              description: tr(locale, 'Choose the domain to issue or renew an ACME HTTP-01 certificate for.', 'اختر النطاق لإصدار أو تجديد شهادة ACME عبر HTTP-01.'),
              validate: () => Boolean(selectedDomain),
              content: (
                <div className="ds-form">
                  <Field label={tr(locale, 'Target domain', 'النطاق المستهدف')} required>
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
                      {tr(locale, 'Current certificate expires', 'تنتهي الشهادة الحالية في')}:{' '}
                      <FormattedTime value={existingCert.notAfter} locale={locale} />
                    </div>
                  )}
                </div>
              ),
            },
            {
              id: 'review',
              title: t('wizard.summaryTitle'),
              description: tr(locale, 'Confirm ACME issuance details before submitting.', 'تأكيد تفاصيل إصدار ACME قبل الإرسال.'),
              content: (
                <div className="space-y-2 text-[14px] leading-[22px] text-text-2">
                  <p>
                    {tr(locale, 'Challenge method: HTTP-01 over port 80.', 'طريقة التحقق: HTTP-01 عبر المنفذ 80.')}
                  </p>
                  {!data.capabilities.issue && (
                    <ErrorState
                      title={t('states.hostGated')}
                      message={tr(locale, 'Host ACME issuance agent is not connected on this server.', 'وكيل إصدار الشهادات غير متصل على هذا الخادم.')}
                    />
                  )}
                </div>
              ),
            },
          ]}
          dryRunPlan={selectedDomain ? [
            `${tr(locale, 'Issue/renew ACME certificate for', 'إصدار/تجديد شهادة ACME للنطاق')}: ${selectedDomain}`,
            tr(locale, 'Reconcile NGINX TLS server block', 'تحديث إعدادات NGINX TLS'),
          ] : []}
          summaryItems={[
            { label: tr(locale, 'Domain', 'النطاق'), value: <Bdi>{selectedDomain || '—'}</Bdi> },
            { label: tr(locale, 'Challenge', 'التحقق'), value: <Bdi>HTTP-01</Bdi> },
            {
              label: tr(locale, 'Revision', 'المراجعة'),
              value: formatNumber(targetRevision ?? data.revision, locale),
            },
          ]}
          submitLabel={tr(locale, 'Issue certificate', 'إصدار شهادة')}
          submitting={submitting}
          onSubmit={async () => {
            if (!selectedDomain || !username || targetRevision === null) return
            setSubmitting(true)
            setError(null)
            try {
              await apiPost(`/api/accounts/${encodeURIComponent(username)}/certificates`, {
                domain: selectedDomain,
                expectedRevision: targetRevision,
                ...(existingCert?.source === 'acme' ? { certificateId: existingCert.id } : {}),
              })
              pushToast({ title: tr(locale, 'Certificate issued', 'تم إصدار الشهادة'), description: selectedDomain, tone: 'ok' })
              void navigate('/security/ssl')
            } catch (err) {
              setError(formatApiError(err, t('states.errorDefaultBody')))
            } finally {
              setSubmitting(false)
            }
          }}
        />
      )}
    </OpsPageShell>
  )
}

// ---------------------------------------------------------------------------
// 3. Certificate files (/security/ssl/files)
// ---------------------------------------------------------------------------

export function CertificateFilesPage({ surface, section, page }: WorkspacePageProps) {
  const { principal } = useAuth()
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const username = principal?.username ?? ''

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => (username ? apiGet<SslStoreView>(`/api/accounts/${encodeURIComponent(username)}/ssl`, { signal }) : null),
    { deps: [username] },
  )
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const [tab, setTab] = useState<'keys' | 'csrs' | 'certificates'>('keys')

  const [createOpen, setCreateOpen] = useState(false)
  const [keyType, setKeyType] = useState('rsa-2048')
  const [labelInput, setLabelInput] = useState('')
  const [namesInput, setNamesInput] = useState('')
  const [submitting, setSubmitting] = useState(false)

  const [pemView, setPemView] = useState<{ readonly id: string; readonly pem: string } | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<{ readonly segment: 'keys' | 'csrs' | 'certificates'; readonly id: string; readonly modifiedAt: string } | null>(null)

  const defaultKeyType = data?.defaultKeyType
  useEffect(() => {
    if (defaultKeyType) setKeyType(defaultKeyType)
  }, [defaultKeyType])

  const viewPem = async (segment: 'keys' | 'csrs' | 'certificates', id: string) => {
    if (!username) return
    try {
      const res = await apiGet<{ pem: string }>(`/api/accounts/${encodeURIComponent(username)}/ssl/${segment}/${id}`)
      setPemView({ id, pem: res.pem })
    } catch (err) {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    }
  }

  const keyCols = useMemo<DataTableColumn<SslKeyItem>[]>(() => [
    {
      id: 'id',
      header: tr(locale, 'Key ID / Label', 'معرّف المفتاح / التسمية'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.label ?? r.id}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.id}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.label ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: tr(locale, 'Algorithm', 'الخوارزمية'),
      cell: r => (
        <Bdi>{toAsciiDigits(`${r.keyType?.toUpperCase() ?? '—'} ${r.bits ? `${r.bits}b` : r.curve ?? ''}`.trim())}</Bdi>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'modified',
      header: tr(locale, 'Modified', 'التعديل'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('keys', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'keys', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const csrCols = useMemo<DataTableColumn<SslCsrItem>[]>(() => [
    {
      id: 'cn',
      header: tr(locale, 'Common name / Domains', 'الاسم الشائع / النطاقات'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><Bdi>{r.label ?? r.commonName ?? r.id}</Bdi></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.names.join(', ')}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.commonName ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'modified',
      header: tr(locale, 'Modified', 'التعديل'),
      cell: r => <FormattedTime value={r.modifiedAt} locale={locale} />,
      sortValue: r => r.modifiedAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('csrs', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'csrs', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const certCols = useMemo<DataTableColumn<SslCertificateItem>[]>(() => [
    {
      id: 'cn',
      header: tr(locale, 'Certificate', 'الشهادة'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><Bdi>{r.label ?? r.commonName ?? r.id}</Bdi></div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.names.join(', ')}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.commonName ?? r.id,
      mobileRole: 'primary',
    },
    {
      id: 'issuer',
      header: tr(locale, 'Issuer', 'الجهة المُصدرة'),
      cell: r => <Bdi>{r.issuer ?? '—'}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: tr(locale, 'Expires', 'تنتهي'),
      cell: r => r.notAfter ? <StatusBadge tone={certExpiryTone(r.notAfter)} label={formatDateTime(r.notAfter, locale)} /> : <span>—</span>,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex gap-2">
          <Button variant="secondary" size="sm" onClick={() => { void viewPem('certificates', r.id) }}>
            {tr(locale, 'View PEM', 'عرض PEM')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget({ segment: 'certificates', id: r.id, modifiedAt: r.modifiedAt })}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      skeletonMode="table"
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tab === 'keys'
          ? tr(locale, 'Generate key', 'إنشاء مفتاح')
          : tab === 'csrs'
            ? tr(locale, 'Generate CSR', 'إنشاء CSR')
            : tr(locale, 'Generate self-signed', 'إنشاء شهادة ذاتية'),
        icon: <Plus className="size-4" />,
        onClick: () => setCreateOpen(true),
      }}
    >
      {data && (
        <Tabs
          value={tab}
          onValueChange={(v) => setTab(v as typeof tab)}
          items={[
            {
              value: 'keys',
              label: `${tr(locale, 'Private keys', 'المفاتيح الخاصة')} (${formatNumber(data.keys.length, locale)})`,
              content: <DataTable rows={data.keys} columns={keyCols} getRowId={r => r.id} getRowLabel={r => r.label ?? r.id} />,
            },
            {
              value: 'csrs',
              label: `${tr(locale, 'CSRs', 'طلبات التوقيع')} (${formatNumber(data.csrs.length, locale)})`,
              content: <DataTable rows={data.csrs} columns={csrCols} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
            {
              value: 'certificates',
              label: `${tr(locale, 'Certificates', 'الشهادات')} (${formatNumber(data.certificates.length, locale)})`,
              content: <DataTable rows={data.certificates} columns={certCols} getRowId={r => r.id} getRowLabel={r => r.commonName ?? r.id} />,
            },
          ]}
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={tab === 'keys'
          ? tr(locale, 'Generate private key', 'إنشاء مفتاح خاص')
          : tab === 'csrs'
            ? tr(locale, 'Generate CSR', 'إنشاء طلب توقيع شهادة')
            : tr(locale, 'Generate self-signed certificate', 'إنشاء شهادة موقعة ذاتيًا')}
      >
        <form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (!username || submitting) return
            setSubmitting(true)
            try {
              const names = namesInput.split(/[,\s]+/).map(s => s.trim()).filter(Boolean)
              const body = tab === 'keys'
                ? { keyType, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
                : tab === 'csrs'
                  ? { keyType, names, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
                  : { keyType, names, days: 365, ...(labelInput.trim() ? { label: labelInput.trim() } : {}) }
              await apiPost(`/api/accounts/${encodeURIComponent(username)}/ssl/${tab}`, body)
              pushToast({ title: tr(locale, 'Created in SSL storage', 'تم الإنشاء في مخزن SSL'), tone: 'ok' })
              setCreateOpen(false)
              setLabelInput('')
              setNamesInput('')
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field label={tr(locale, 'Key type', 'نوع المفتاح')} required>
            {({ id }) => (
              <Select
                id={id}
                value={keyType}
                onValueChange={setKeyType}
                options={(data?.keyTypes ?? ['rsa-2048', 'rsa-4096', 'ecdsa-prime256v1', 'ecdsa-secp384r1']).map(k => ({ value: k, label: k }))}
              />
            )}
          </Field>
          {tab !== 'keys' && (
            <Field label={tr(locale, 'Domain names (comma-separated)', 'النطاقات (مفصولة بفاصلة)')} required>
              {({ id }) => (
                <Input
                  id={id}
                  value={namesInput}
                  onChange={(e) => setNamesInput(e.target.value)}
                  placeholder="example.com, www.example.com"
                  technicalLtr
                  required
                />
              )}
            </Field>
          )}
          <Field label={tr(locale, 'Friendly label', 'التسمية')}>
            {({ id }) => (
              <Input
                id={id}
                value={labelInput}
                onChange={(e) => setLabelInput(e.target.value)}
                placeholder={tr(locale, 'Optional description', 'وصف اختياري')}
              />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{t('common.create')}</Button>
          </div>
        </form>
      </Dialog>

      <Dialog
        open={pemView !== null}
        onOpenChange={(open) => { if (!open) setPemView(null) }}
        title={pemView ? `${tr(locale, 'PEM content', 'محتوى PEM')}: ${pemView.id}` : ''}
      >
        {pemView && (
          <div className="space-y-4">
            <pre dir="ltr" className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] overflow-x-auto max-h-80">
              {pemView.pem}
            </pre>
            <div className="flex justify-end gap-2">
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Copy className="size-3.5" />}
                onClick={() => {
                  void navigator.clipboard?.writeText(pemView.pem)
                  pushToast({ title: tr(locale, 'Copied to clipboard', 'تم النسخ للحافظة'), tone: 'ok' })
                }}
              >
                {tr(locale, 'Copy PEM', 'نسخ PEM')}
              </Button>
              <Button variant="primary" size="sm" onClick={() => setPemView(null)}>{t('common.close')}</Button>
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={t('common.delete')}
        description={tr(locale, 'Remove this SSL file from your account storage.', 'حذف ملف SSL هذا من مخزن حسابك.')}
        targetLabel={deleteTarget?.id}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteTarget || !username) return
          await apiDelete(
            `/api/accounts/${encodeURIComponent(username)}/ssl/${deleteTarget.segment}/${deleteTarget.id}`,
            { modifiedAt: deleteTarget.modifiedAt },
          )
          pushToast({ title: tr(locale, 'Deleted', 'تم الحذف'), tone: 'ok' })
          await load()
        }}
      />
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

interface ApiTokenItem {
  readonly id: string
  readonly name: string
  readonly scopes: readonly string[]
  readonly allowedIps: readonly string[]
  readonly createdAt: string
  readonly expiresAt: string
  readonly lastUsedAt: string | null
  readonly lastUsedIp: string | null
  readonly revokedAt: string | null
  readonly state: 'active' | 'expired' | 'revoked'
}

interface TotpSetupReply {
  readonly secret: string
  readonly otpauthUrl: string
  readonly qrCodeSvg?: string
  readonly recoveryCodes: readonly string[]
  readonly expiresAt: string
}

const TOKEN_SCOPE_OPTIONS = [
  'files:read', 'files:write',
  'databases:read', 'databases:write',
  'dns:read', 'dns:write',
  'mail:read', 'mail:write',
  'backups:read', 'backups:write',
  'cron:read', 'cron:write',
] as const

function parseQrSvgPaths(svg: string | undefined): { viewBox: string; path: string } | null {
  if (!svg) return null
  const vb = /viewBox="([^"]+)"/.exec(svg)?.[1]
  const d = /<path[^>]*\sd="([^"]+)"/.exec(svg)?.[1]
  if (!vb || !d) return null
  return { viewBox: vb, path: d }
}

export function AccountSecurityPage({ surface, section, page }: WorkspacePageProps) {
  const { me, logout, refreshSession } = useAuth()
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const sum = await apiGet<AccountSecuritySummaryResponse>('/api/account/security/summary', { signal })
    const [sessRes, tokRes] = await Promise.all([
      sum.authPersonal.canReadSessions
        ? apiGet<{ sessions: readonly SessionItem[] }>('/api/auth/sessions', { signal }).catch(() => ({ sessions: [] }))
        : Promise.resolve({ sessions: [] }),
      sum.authPersonal.canReadApiTokens
        ? apiGet<{ tokens: readonly ApiTokenItem[] }>('/api/auth/api-tokens', { signal }).catch(() => ({ tokens: [] }))
        : Promise.resolve({ tokens: [] }),
    ])
    return { summary: sum, sessions: sessRes.sessions, tokens: tokRes.tokens }
  })
  const error = loadError ? formatApiError(loadError, t('states.errorDefaultBody')) : null
  const summary = data?.summary ?? null
  const sessions = useMemo<readonly SessionItem[]>(() => data?.sessions ?? [], [data])
  const tokens = useMemo<readonly ApiTokenItem[]>(() => data?.tokens ?? [], [data])

  // 2FA state
  const [mfaPassword, setMfaPassword] = useState('')
  const [setupData, setSetupData] = useState<TotpSetupReply | null>(null)
  const [totpCode, setTotpCode] = useState('')
  const [disableCode, setDisableCode] = useState('')
  const [mfaBusy, setMfaBusy] = useState(false)

  // Token create dialog
  const [tokenOpen, setTokenOpen] = useState(false)
  const [tokenName, setTokenName] = useState('')
  const [tokenDays, setTokenDays] = useState('90')
  const [tokenIps, setTokenIps] = useState('')
  const [tokenScopes, setTokenScopes] = useState<string[]>(['files:read', 'dns:read'])
  const [tokenReadOnly, setTokenReadOnly] = useState(false)
  const [createdSecret, setCreatedSecret] = useState<string | null>(null)
  const [tokenBusy, setTokenBusy] = useState(false)

  // Password form
  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [pwBusy, setPwBusy] = useState(false)

  const mfaMode = me?.mfaMode ?? 'disabled'
  const totpEnabled = summary?.accountSecuritySummary?.totpEnabled ?? me?.totpEnabled ?? false
  const parsedQr = useMemo(() => parseQrSvgPaths(setupData?.qrCodeSvg), [setupData?.qrCodeSvg])

  const stats = useMemo<StatItem[]>(() => {
    const s = summary?.accountSecuritySummary
    return [
      {
        id: 'totp',
        label: tr(locale, 'Two-factor auth', 'المصادقة الثنائية'),
        value: totpEnabled ? tr(locale, 'Enabled', 'مفعّلة') : tr(locale, 'Off', 'متوقفة'),
        badge: {
          tone: totpEnabled ? 'ok' : mfaMode === 'disabled' ? 'neutral' : 'warn',
          label: mfaMode === 'disabled' ? tr(locale, 'Dev disabled', 'معطل بالتطوير') : totpEnabled ? t('common.active') : tr(locale, 'Optional', 'اختيارية'),
        },
      },
      {
        id: 'sessions',
        label: tr(locale, 'Active sessions', 'الجلسات النشطة'),
        value: s?.activeSessions !== null && s?.activeSessions !== undefined ? formatNumber(s.activeSessions, locale) : '—',
      },
      ...(summary?.authPersonal.canReadApiTokens ? [{
        id: 'tokens',
        label: tr(locale, 'API tokens', 'رموز API'),
        value: s?.apiTokens !== null && s?.apiTokens !== undefined ? formatNumber(s.apiTokens, locale) : '—',
      }] : []),
      ...(summary?.authPersonal.canReadSshKeys ? [{
        id: 'ssh',
        label: tr(locale, 'SSH keys', 'مفاتيح SSH'),
        value: s?.sshKeys !== null && s?.sshKeys !== undefined ? formatNumber(s.sshKeys, locale) : '—',
      }] : []),
    ]
  }, [summary, totpEnabled, mfaMode, locale, t])

  const sessionColumns = useMemo<DataTableColumn<SessionItem>[]>(() => [
    {
      id: 'agent',
      header: tr(locale, 'Client', 'الجهاز'),
      cell: r => (
        <div className="space-y-0.5">
          <div className="flex items-center gap-2 font-medium text-text">
            <span>{r.userAgent ? r.userAgent.slice(0, 64) : tr(locale, 'Browser session', 'جلسة متصفح')}</span>
            {r.current && <StatusBadge tone="ok" label={tr(locale, 'Current', 'الحالية')} />}
          </div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.ip ?? '—'}</TechnicalCode></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'lastSeen',
      header: tr(locale, 'Last active', 'آخر نشاط'),
      cell: r => <FormattedTime value={r.lastSeenAt} locale={locale} />,
      sortValue: r => r.lastSeenAt,
      mobileRole: 'secondary',
    },
    {
      id: 'expires',
      header: tr(locale, 'Expires', 'تنتهي'),
      cell: r => <FormattedTime value={r.expiresAt} locale={locale} />,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button
          variant="danger"
          size="sm"
          disabled={!summary?.authPersonal.canRevokeSessions || r.current}
          onClick={async () => {
            try {
              await apiDelete(`/api/auth/sessions/${r.id}`)
              pushToast({ title: tr(locale, 'Session revoked', 'تم إلغاء الجلسة'), tone: 'ok' })
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            }
          }}
        >
          {tr(locale, 'Revoke', 'إلغاء')}
        </Button>
      ),
    },
  ], [load, locale, pushToast, summary?.authPersonal.canRevokeSessions, t])

  const tokenColumns = useMemo<DataTableColumn<ApiTokenItem>[]>(() => [
    {
      id: 'name',
      header: tr(locale, 'Token name', 'اسم الرمز'),
      cell: r => (
        <div>
          <div className="font-medium text-text"><TechnicalCode>{r.name}</TechnicalCode></div>
          <div className="text-[12px] text-muted"><Bdi>{r.scopes.join(', ')}</Bdi></div>
        </div>
      ),
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: r => (
        <StatusBadge
          tone={r.state === 'active' ? 'ok' : r.state === 'expired' ? 'warn' : 'bad'}
          label={stateLabel(locale, r.state)}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'expires',
      header: tr(locale, 'Expires', 'ينتهي في'),
      cell: r => <FormattedTime value={r.expiresAt} locale={locale} />,
      sortValue: r => r.expiresAt,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button
          variant="danger"
          size="sm"
          disabled={r.state !== 'active' || !summary?.authPersonal.canManageApiTokens}
          onClick={async () => {
            try {
              await apiPost(`/api/auth/api-tokens/${r.id}/revoke`, {})
              pushToast({ title: tr(locale, 'API token revoked', 'تم إلغاء رمز API'), tone: 'ok' })
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            }
          }}
        >
          {tr(locale, 'Revoke', 'إلغاء')}
        </Button>
      ),
    },
  ], [load, locale, pushToast, summary?.authPersonal.canManageApiTokens, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !summary}
      error={error}
      onRetry={() => { void load() }}
    >
      {summary && (
        <div className="space-y-6">
          <StatStrip items={stats} />

          {createdSecret && (
            <Card>
              <CardHeader
                title={tr(locale, 'New API token secret', 'سر رمز API الجديد')}
                subtitle={tr(locale, 'Copy this secret now — it will not be displayed again.', 'انسخ هذا السر الآن — لن يُعرض مرة أخرى.')}
                actions={
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<Copy className="size-3.5" />}
                    onClick={() => {
                      void navigator.clipboard?.writeText(createdSecret)
                      pushToast({ title: tr(locale, 'Copied to clipboard', 'تم النسخ'), tone: 'ok' })
                    }}
                  >
                    {tr(locale, 'Copy', 'نسخ')}
                  </Button>
                }
              />
              <CardBody>
                <div className="rounded-control bg-code text-code-text p-3 font-mono text-[13px] break-all">
                  <Bdi>{createdSecret}</Bdi>
                </div>
              </CardBody>
            </Card>
          )}

          <Tabs
            defaultValue="2fa"
            items={[
              {
                value: '2fa',
                label: tr(locale, 'Two-factor auth', 'المصادقة الثنائية'),
                content: (
                  <Card>
                    <CardHeader
                      title={tr(locale, 'Authenticator app (TOTP)', 'تطبيق المصادقة (TOTP)')}
                      actions={
                        <LiveReadState state={mfaMode === 'disabled' ? 'unavailable' : 'verified'} />
                      }
                    />
                    <CardBody className="space-y-4">
                      {mfaMode === 'disabled' ? (
                        <EmptyState
                          icon={<Shield className="size-5" />}
                          title={tr(locale, 'Two-factor enrollment disabled in development mode', 'تفعيل المصادقة الثنائية معطل في وضع التطوير')}
                          description={tr(locale, 'Enable optional MFA in production configuration to enroll authenticator apps.', 'فعّل وضع المصادقة الاختياري في إعدادات الإنتاج لتسجيل تطبيقات المصادقة.')}
                        />
                      ) : totpEnabled ? (
                        <form
                          className="ds-form max-w-md"
                          onSubmit={async (e: FormEvent) => {
                            e.preventDefault()
                            setMfaBusy(true)
                            try {
                              await apiPost('/api/auth/2fa/disable', {
                                password: mfaPassword,
                                code: disableCode.trim(),
                              })
                              setMfaPassword('')
                              setDisableCode('')
                              await refreshSession()
                              await load()
                              pushToast({ title: tr(locale, 'Two-factor disabled', 'تم إيقاف المصادقة الثنائية'), tone: 'ok' })
                            } catch (err) {
                              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                            } finally {
                              setMfaBusy(false)
                            }
                          }}
                        >
                          <Field label={t('auth.currentPasswordLabel')} required>
                            {({ id }) => (
                              <Input id={id} type="password" value={mfaPassword} onChange={(e) => setMfaPassword(e.target.value)} allowPasswordToggle required />
                            )}
                          </Field>
                          <Field label={t('auth.totpLabel')} required>
                            {({ id }) => (
                              <Input id={id} value={disableCode} onChange={(e) => setDisableCode(e.target.value)} placeholder="000000" technicalLtr required />
                            )}
                          </Field>
                          <div>
                            <Button type="submit" variant="danger" loading={mfaBusy}>
                              {tr(locale, 'Disable two-factor', 'إيقاف المصادقة الثنائية')}
                            </Button>
                          </div>
                        </form>
                      ) : setupData ? (
                        <div className="space-y-4">
                          <div className="flex flex-wrap gap-6 items-start">
                            {parsedQr && (
                              <div className="p-2 rounded-control border border-line bg-surface">
                                <svg
                                  width="168"
                                  height="168"
                                  viewBox={parsedQr.viewBox}
                                  role="img"
                                  aria-label={tr(locale, 'Authenticator QR code', 'رمز الاستجابة السريعة للمصادقة')}
                                  shapeRendering="crispEdges"
                                >
                                  <rect width="100%" height="100%" className="fill-surface" />
                                  <path className="fill-text" d={parsedQr.path} />
                                </svg>
                              </div>
                            )}
                            <div className="space-y-3 flex-1 min-w-[240px]">
                              <div>
                                <div className="text-[12px] text-muted">{tr(locale, 'Manual key', 'المفتاح اليدوي')}</div>
                                <TechnicalCode>{setupData.secret}</TechnicalCode>
                              </div>
                              <div>
                                <div className="text-[12px] text-muted">{tr(locale, 'Recovery codes (save securely)', 'رموز الاسترداد (احفظها بأمان)')}</div>
                                <pre dir="ltr" className="mt-1 rounded-control bg-subtle border border-line p-3 font-mono text-[12px]">
                                  {setupData.recoveryCodes.join('\n')}
                                </pre>
                              </div>
                            </div>
                          </div>
                          <form
                            className="ds-form max-w-sm"
                            onSubmit={async (e: FormEvent) => {
                              e.preventDefault()
                              setMfaBusy(true)
                              try {
                                await apiPost('/api/auth/2fa/enable', { code: totpCode.trim() })
                                setSetupData(null)
                                setTotpCode('')
                                await refreshSession()
                                await load()
                                pushToast({ title: tr(locale, 'Two-factor enabled', 'تم تفعيل المصادقة الثنائية'), tone: 'ok' })
                              } catch (err) {
                                pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                              } finally {
                                setMfaBusy(false)
                              }
                            }}
                          >
                            <Field label={t('auth.totpLabel')} required>
                              {({ id }) => (
                                <Input id={id} value={totpCode} onChange={(e) => setTotpCode(e.target.value)} placeholder="000000" technicalLtr required />
                              )}
                            </Field>
                            <div className="flex gap-2">
                              <Button type="submit" variant="primary" loading={mfaBusy}>{tr(locale, 'Verify & enable', 'تحقق وتفعيل')}</Button>
                              <Button variant="secondary" onClick={() => setSetupData(null)}>{t('common.cancel')}</Button>
                            </div>
                          </form>
                        </div>
                      ) : (
                        <form
                          className="ds-form max-w-md"
                          onSubmit={async (e: FormEvent) => {
                            e.preventDefault()
                            setMfaBusy(true)
                            try {
                              const res = await apiPost<TotpSetupReply>('/api/auth/2fa/setup', { password: mfaPassword })
                              setSetupData(res)
                              setMfaPassword('')
                            } catch (err) {
                              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                            } finally {
                              setMfaBusy(false)
                            }
                          }}
                        >
                          <Field label={t('auth.currentPasswordLabel')} required>
                            {({ id }) => (
                              <Input id={id} type="password" value={mfaPassword} onChange={(e) => setMfaPassword(e.target.value)} allowPasswordToggle required />
                            )}
                          </Field>
                          <div>
                            <Button type="submit" variant="primary" loading={mfaBusy}>
                              {tr(locale, 'Set up two-factor', 'إعداد المصادقة الثنائية')}
                            </Button>
                          </div>
                        </form>
                      )}
                    </CardBody>
                  </Card>
                ),
              },
              {
                value: 'sessions',
                label: tr(locale, 'Active sessions', 'الجلسات النشطة'),
                content: (
                  <DataTable
                    rows={sessions}
                    columns={sessionColumns}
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
                              pushToast({ title: tr(locale, 'Other sessions revoked', 'تم إلغاء الجلسات الأخرى'), tone: 'ok' })
                              await load()
                            } catch (err) {
                              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                            }
                          }}
                        >
                          {tr(locale, 'Revoke other sessions', 'إلغاء الجلسات الأخرى')}
                        </Button>
                      ) : null
                    }
                  />
                ),
              },
              {
                value: 'tokens',
                label: tr(locale, 'API tokens', 'رموز API'),
                content: (
                  <DataTable
                    rows={tokens}
                    columns={tokenColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.name}
                    toolbarExtra={
                      summary.authPersonal.canManageApiTokens ? (
                        <Button variant="primary" size="sm" leadingIcon={<Plus className="size-3.5" />} onClick={() => setTokenOpen(true)}>
                          {tr(locale, 'Create token', 'إنشاء رمز')}
                        </Button>
                      ) : null
                    }
                    emptyTitle={tr(locale, 'No API tokens yet', 'لا توجد رموز API بعد')}
                    emptyDescription={summary.authPersonal.canManageApiTokens
                      ? tr(locale, 'Create a scoped API token for automation.', 'أنشئ رمز API بصلاحيات محددة للأتمتة.')
                      : tr(locale, 'API tokens are restricted by your current plan or session.', 'رموز API مقيدة بخطتك الحالية أو جلستك.')}
                  />
                ),
              },
              {
                value: 'password',
                label: tr(locale, 'Password', 'كلمة المرور'),
                content: (
                  <Card>
                    <CardHeader title={t('auth.changePasswordTitle')} />
                    <CardBody>
                      <form
                        className="ds-form max-w-md"
                        onSubmit={async (e: FormEvent) => {
                          e.preventDefault()
                          if (newPassword.length < 8) {
                            pushToast({ title: t('auth.passwordMinLength'), tone: 'bad' })
                            return
                          }
                          if (newPassword !== confirmPassword) {
                            pushToast({ title: t('auth.passwordMismatch'), tone: 'bad' })
                            return
                          }
                          setPwBusy(true)
                          try {
                            await apiPost('/api/auth/change-password', { currentPassword, newPassword })
                            pushToast({ title: t('auth.updatePasswordButton'), tone: 'ok' })
                            await logout()
                          } catch (err) {
                            pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                          } finally {
                            setPwBusy(false)
                          }
                        }}
                      >
                        <Field label={t('auth.currentPasswordLabel')} required>
                          {({ id }) => (
                            <Input id={id} type="password" value={currentPassword} onChange={(e) => setCurrentPassword(e.target.value)} allowPasswordToggle required />
                          )}
                        </Field>
                        <Field label={t('auth.newPasswordLabel')} required>
                          {({ id }) => (
                            <Input id={id} type="password" value={newPassword} onChange={(e) => setNewPassword(e.target.value)} allowPasswordToggle required />
                          )}
                        </Field>
                        <Field label={t('auth.confirmPasswordLabel')} required>
                          {({ id }) => (
                            <Input id={id} type="password" value={confirmPassword} onChange={(e) => setConfirmPassword(e.target.value)} allowPasswordToggle required />
                          )}
                        </Field>
                        <div>
                          <Button type="submit" variant="primary" loading={pwBusy} disabled={!summary.authPersonal.canChangePassword}>
                            {t('auth.updatePasswordButton')}
                          </Button>
                        </div>
                      </form>
                    </CardBody>
                  </Card>
                ),
              },
            ].filter(item => item.value !== 'tokens' || summary.authPersonal.canReadApiTokens)}
          />
        </div>
      )}

      <Dialog
        open={tokenOpen}
        onOpenChange={setTokenOpen}
        title={tr(locale, 'Create API token', 'إنشاء رمز API')}
      >
        <form
          className="ds-form"
          onSubmit={async (e: FormEvent) => {
            e.preventDefault()
            if (tokenBusy) return
            setTokenBusy(true)
            try {
              const allowedIps = tokenIps.split(/[,\s]+/).map(s => s.trim()).filter(Boolean)
              const scopes = tokenReadOnly ? tokenScopes.filter(s => s.endsWith(':read')) : tokenScopes
              const res = await apiPost<{ secret: string }>('/api/auth/api-tokens', {
                name: tokenName.trim(),
                scopes,
                expiresInDays: Number(tokenDays) || 90,
                allowedIps,
                readOnly: tokenReadOnly,
              })
              setCreatedSecret(res.secret)
              setTokenOpen(false)
              setTokenName('')
              setTokenIps('')
              pushToast({ title: tr(locale, 'API token created', 'تم إنشاء رمز API'), tone: 'ok' })
              await load()
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setTokenBusy(false)
            }
          }}
        >
          <Field label={tr(locale, 'Token name', 'اسم الرمز')} required>
            {({ id }) => (
              <Input id={id} value={tokenName} onChange={(e) => setTokenName(e.target.value)} placeholder="ci-deploy" technicalLtr required />
            )}
          </Field>
          <Field label={tr(locale, 'Expiry (days, 1-365)', 'مدة الصلاحية (أيام 1-365)')} required>
            {({ id }) => (
              <Input id={id} type="number" min={1} max={365} value={tokenDays} onChange={(e) => setTokenDays(e.target.value)} technicalLtr required />
            )}
          </Field>
          <Field label={tr(locale, 'Allowed IP/CIDRs (optional)', 'عناوين IP المسموحة (اختياري)')}>
            {({ id }) => (
              <Input id={id} value={tokenIps} onChange={(e) => setTokenIps(e.target.value)} placeholder="198.51.100.10/32" technicalLtr />
            )}
          </Field>
          <Switch
            checked={tokenReadOnly}
            onCheckedChange={setTokenReadOnly}
            label={tr(locale, 'Read-only token', 'رمز للقراءة فقط')}
          />
          <div className="space-y-2">
            <div className="text-[14px] font-medium text-text">{tr(locale, 'Scopes', 'الصلاحيات')}</div>
            <div className="grid grid-cols-2 gap-2">
              {TOKEN_SCOPE_OPTIONS.map((scope) => {
                const disabled = tokenReadOnly && scope.endsWith(':write')
                const checked = !disabled && tokenScopes.includes(scope)
                return (
                  <label key={scope} className="inline-flex items-center gap-2 min-h-[36px] text-[13px] text-text cursor-pointer">
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={disabled}
                      onChange={(e) => {
                        setTokenScopes(prev => e.target.checked ? [...prev, scope] : prev.filter(s => s !== scope))
                      }}
                      className="size-4 accent-accent"
                    />
                    <Bdi>{scope}</Bdi>
                  </label>
                )
              })}
            </div>
          </div>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setTokenOpen(false)} disabled={tokenBusy}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={tokenBusy}>{t('common.create')}</Button>
          </div>
        </form>
      </Dialog>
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
    readonly maxBodyMb: number
    readonly deniedResponse: number
    readonly modsecurity: boolean
    readonly lists: { readonly addresses: number; readonly paths: number; readonly userAgents: number }
  } | null
  readonly live: {
    readonly connector: boolean | null
    readonly crsVersion: string | null
    readonly active: { readonly lists: boolean | null; readonly modsecurity: boolean | null }
  } | null
  readonly revision: string
  readonly domains: readonly { readonly domain: string; readonly modsecurity: boolean }[]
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
      label: tr(locale, 'Server ModSecurity', 'جدار ModSecurity'),
      value: data?.server?.modsecurity ? t('common.enabled') : t('common.disabled'),
      badge: { tone: data?.server?.modsecurity ? 'ok' : 'neutral', label: data?.server?.modsecurity ? t('common.active') : t('common.disabled') },
    },
    {
      id: 'crs',
      label: tr(locale, 'OWASP CRS version', 'إصدار قواعد OWASP'),
      value: data?.live?.crsVersion ? <Bdi>{toAsciiDigits(data.live.crsVersion)}</Bdi> : '—',
    },
    {
      id: 'rate',
      label: tr(locale, 'Rate limit (req/s)', 'حد الطلبات/ث'),
      value: data?.server ? formatNumber(data.server.requestsPerSecond, locale) : '—',
    },
    {
      id: 'body',
      label: tr(locale, 'Max request body', 'أقصى حجم للطلب'),
      value: data?.server ? `${formatNumber(data.server.maxBodyMb, locale)} MiB` : '—',
    },
  ], [data, locale, t])

  const columns = useMemo<DataTableColumn<{ readonly domain: string; readonly modsecurity: boolean }>[]>(() => [
    {
      id: 'domain',
      header: tr(locale, 'Domain', 'النطاق'),
      cell: r => <TechnicalCode>{r.domain}</TechnicalCode>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    {
      id: 'status',
      header: tr(locale, 'WAF protection', 'حماية WAF'),
      cell: r => <StatusBadge tone={r.modsecurity ? 'ok' : 'neutral'} label={r.modsecurity ? t('common.enabled') : t('common.disabled')} />,
      mobileRole: 'metric',
    },
    {
      id: 'toggle',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Switch
          checked={r.modsecurity}
          disabled={busyDomain !== null}
          label={r.modsecurity ? t('common.enabled') : t('common.disabled')}
          onCheckedChange={async (checked) => {
            if (!data) return
            setBusyDomain(r.domain)
            try {
              await apiPut<AccountWafView>('/api/account/sec/waf', {
                domain: r.domain,
                modsecurity: checked,
                expectedRevision: data.revision,
              })
              await load()
              pushToast({ title: tr(locale, 'WAF setting updated', 'تم تحديث حماية WAF'), description: r.domain, tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setBusyDomain(null)
            }
          }}
        />
      ),
    },
  ], [busyDomain, data, locale, pushToast, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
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
      header: tr(locale, 'Blocked rule', 'قاعدة الحظر'),
      cell: r => <TechnicalCode>{r.entry}</TechnicalCode>,
      sortValue: r => r.entry,
      mobileRole: 'primary',
    },
    {
      id: 'range',
      header: tr(locale, 'IP range', 'نطاق العناوين'),
      cell: r => <TechnicalCode>{r.first === r.last ? r.first : `${r.first} — ${r.last}`}</TechnicalCode>,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveTarget(r.entry)}>
          {tr(locale, 'Unblock', 'رفع الحظر')}
        </Button>
      ),
    },
  ], [locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      skeletonMode="table"
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Block an address', 'حظر عنوان'),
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
          getRowId={r => r.entry}
          getRowLabel={r => r.entry}
          emptyTitle={tr(locale, 'No blocked addresses', 'لا توجد عناوين محظورة')}
          emptyDescription={tr(locale, 'Block an IPv4, IPv6, CIDR block, range, or hostname.', 'احظر عنوان IPv4 أو IPv6 أو نطاق CIDR أو اسم مضيف.')}
        />
      )}

      <Dialog
        open={addOpen}
        onOpenChange={setAddOpen}
        title={tr(locale, 'Block IP address or range', 'حظر عنوان IP أو نطاق')}
      >
        <form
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
              pushToast({ title: tr(locale, 'Address blocked', 'تم حظر العنوان'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field
            label={tr(locale, 'IP address, range, CIDR, or domain', 'عنوان IP أو نطاق أو CIDR أو نطاق')}
            hint={tr(locale, 'Examples: 203.0.113.5, 203.0.113.0/24, 203.0.113.1-203.0.113.20', 'أمثلة: 203.0.113.5 أو 203.0.113.0/24')}
            required
          >
            {({ id }) => (
              <Input id={id} value={addressInput} onChange={(e) => setAddressInput(e.target.value)} technicalLtr required />
            )}
          </Field>
          <div className="flex justify-end gap-3 pt-2">
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button type="submit" variant="primary" loading={submitting}>{tr(locale, 'Block address', 'حظر')}</Button>
          </div>
        </form>
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Unblock address', 'رفع الحظر')}
        description={tr(locale, 'Allow traffic from this address again.', 'السماح بحركة المرور من هذا العنوان مجددًا.')}
        targetLabel={removeTarget ?? undefined}
        confirmLabel={tr(locale, 'Unblock', 'رفع الحظر')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiPost<IpBlockerView>('/api/account/ip-blocker', {
            expectedRevision: data.revision,
            remove: removeTarget,
          })
          await load()
          pushToast({ title: tr(locale, 'Address unblocked', 'تم رفع الحظر'), tone: 'ok' })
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
      onRetry={() => { if (domainsError) void reloadDomains(); else void loadDirective() }}
    >
      {view && (
        <Card>
          <CardHeader
            title={tr(locale, 'Hotlink policy', 'سياسة حماية الروابط')}
            subtitle={view.capabilities.canSave
              ? `${tr(locale, 'Domain', 'النطاق')}: ${view.context.domainName}`
              : tr(locale, 'Apache .htaccess hotlink directives are unavailable for this domain engine.', 'توجيهات .htaccess غير متاحة لمحرك هذا النطاق.')}
            actions={
              domains.length > 0 ? (
                <div className="min-w-[200px]">
                  <Select
                    value={domainId}
                    ariaLabel={tr(locale, 'Domain', 'النطاق')}
                    options={domains.map(d => ({ value: d.id, label: d.name }))}
                    onValueChange={selectDomain}
                  />
                </div>
              ) : null
            }
          />
          <CardBody>
            <form
              className="ds-form max-w-xl"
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
                  pushToast({ title: tr(locale, 'Hotlink protection saved', 'تم حفظ حماية الروابط'), tone: 'ok' })
                } catch (err) {
                  pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
                } finally {
                  setSaving(false)
                }
              }}
            >
              <LiveFormNotice form={policyForm} />
              <Switch
                checked={enabled}
                onCheckedChange={setEnabled}
                disabled={!view.capabilities.canSave}
                label={tr(locale, 'Enable hotlink protection', 'تفعيل حماية الروابط المباشرة')}
              />
              <Field label={tr(locale, 'Allowed referrer domains (one per line)', 'النطاقات المسموح لها (سطر لكل نطاق)')} required={enabled}>
                {({ id }) => (
                  <textarea
                    id={id}
                    dir="ltr"
                    rows={4}
                    value={hostsText}
                    onChange={(e) => setHostsText(e.target.value)}
                    disabled={!view.capabilities.canSave}
                    className="ds-input font-mono text-[13px]"
                  />
                )}
              </Field>
              <Field label={tr(locale, 'Protected extensions (comma-separated)', 'الامتدادات المحمية (مفصولة بفاصلة)')} required={enabled}>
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
              <Switch
                checked={allowEmpty}
                onCheckedChange={setAllowEmpty}
                disabled={!view.capabilities.canSave}
                label={tr(locale, 'Allow direct requests (empty Referer)', 'السماح بالطلبات المباشرة (بدون Referer)')}
              />
              <Field label={tr(locale, 'Redirect blocked requests to URL (optional)', 'تحويل الطلبات المحظورة إلى رابط (اختياري)')}>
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
              <div>
                <Button type="submit" variant="primary" loading={saving} disabled={!view.capabilities.canSave}>
                  {t('common.save')}
                </Button>
              </div>
            </form>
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
      case 'applied': return { label: tr(locale, 'Active', 'مفعّلة'), tone: 'ok' }
      case 'pending': return { label: tr(locale, 'Pending', 'قيد التطبيق'), tone: 'info' }
      case 'not_protected': return { label: tr(locale, 'Folder not password-protected', 'المجلد غير محمي بكلمة مرور'), tone: 'warn' }
      case 'outside_document_root': return { label: tr(locale, 'Outside the website folders', 'خارج مجلدات الموقع'), tone: 'warn' }
      default: return { label: tr(locale, 'Conflicting .htaccess rules', 'قواعد ‎.htaccess‎ متعارضة'), tone: 'bad' }
    }
  }, [locale])

  const columns = useMemo<DataTableColumn<LeechFolderStatus>[]>(() => [
    {
      id: 'path',
      header: tr(locale, 'Folder', 'المجلد'),
      cell: r => (
        <div className="flex min-w-0 flex-col gap-0.5">
          <TechnicalCode>{r.path}</TechnicalCode>
          <span className="text-[12px] text-muted">
            {tr(locale, 'Up to {count} sign-in addresses in 2 hours', 'حتى {count} عناوين دخول خلال ساعتين').replace('{count}', toAsciiDigits(formatNumber(r.maxLogins, locale)))}
          </span>
        </div>
      ),
      sortValue: r => r.path,
      mobileRole: 'primary',
    },
    {
      id: 'flagged',
      header: tr(locale, 'Users over the limit', 'مستخدمون تجاوزوا الحد'),
      numeric: true,
      cell: r => <span className="tabular-nums text-text-2">{toAsciiDigits(formatNumber(r.flagged.length, locale))}</span>,
      sortValue: r => r.flagged.length,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: tr(locale, 'Status', 'الحالة'),
      cell: r => {
        const s = stateLabel(r.state)
        return <StatusBadge tone={s.tone} label={s.label} />
      },
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            disabled={!canSave}
            aria-label={tr(locale, 'Edit {path}', 'تعديل {path}').replace('{path}', r.path)}
            onClick={() => setEditing({ folder: { path: r.path, maxLogins: r.maxLogins, redirectUrl: r.redirectUrl, alertEmail: r.alertEmail, disableUsers: r.disableUsers }, isNew: false, revision: data?.revision ?? '' })}
          >
            {t('common.edit')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            disabled={!canSave}
            aria-label={tr(locale, 'Remove protection from {path}', 'إزالة الحماية عن {path}').replace('{path}', r.path)}
            onClick={() => setRemoveTarget(r.path)}
          >
            {tr(locale, 'Remove', 'إزالة')}
          </Button>
        </div>
      ),
    },
  ], [locale, t, canSave, stateLabel])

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
      pushToast({ title: tr(locale, 'Leech protection saved', 'تم حفظ الحماية من مشاركة الحسابات'), tone: 'ok' })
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
        title={tr(locale, 'Leech protection', 'الحماية من مشاركة الحسابات')}
        subtitle={tr(locale, 'Redirect users of a protected folder who sign in from too many addresses in two hours.', 'تحويل مستخدمي المجلد المحمي الذين يسجّلون الدخول من عناوين كثيرة خلال ساعتين.')}
        actions={
          <Button
            variant="secondary"
            disabled={!canSave || (data !== null && data.folders.length >= data.limit)}
            leadingIcon={<Plus className="size-4" aria-hidden="true" />}
            onClick={() => setEditing({ folder: emptyLeechFolder, isNew: true, revision: data?.revision ?? '' })}
          >
            {tr(locale, 'Protect a folder', 'حماية مجلد')}
          </Button>
        }
      />
      <CardBody className="space-y-4">
      {loading && !data && <TableSkeleton rows={3} columns={4} />}
      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => { void load() }} />}
      {data && !data.capabilities.canSave && (
        <EmptyState
          title={tr(locale, 'Leech protection is unavailable on this server', 'الحماية من مشاركة الحسابات غير متاحة على هذا الخادم')}
          description={reason === 'engine'
            ? tr(locale, 'It needs the Apache web server, which reads the folder .htaccess files.', 'تتطلب خادم الويب Apache الذي يقرأ ملفات ‎.htaccess‎ في المجلدات.')
            : tr(locale, 'The sign-in monitor is not running on this server.', 'مراقب تسجيل الدخول لا يعمل على هذا الخادم.')}
        />
      )}
      {data?.state === 'invalid' && (
        <ErrorState message={tr(locale, 'The saved leech protection settings need review by the server administrator before they can change.', 'تحتاج إعدادات الحماية المحفوظة إلى مراجعة مدير الخادم قبل تعديلها.')} />
      )}
      {data && (data.capabilities.canSave || data.folders.length > 0) && (
        <DataTable
          rows={data.folders}
          columns={columns}
          getRowId={r => r.path}
          getRowLabel={r => r.path}
          emptyTitle={tr(locale, 'No folders under leech protection', 'لا توجد مجلدات محمية من مشاركة الحسابات')}
          emptyDescription={tr(locale, 'Protect a password-protected folder so that a user who signs in from too many addresses is redirected.', 'احمِ مجلدًا محميًا بكلمة مرور ليُحوَّل المستخدم الذي يدخل من عناوين كثيرة.')}
        />
      )}

      <Dialog
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing?.isNew ? tr(locale, 'Protect a folder', 'حماية مجلد') : tr(locale, 'Edit leech protection', 'تعديل الحماية من مشاركة الحسابات')}
        description={tr(locale, 'The folder must already be password-protected in Directory privacy.', 'يجب أن يكون المجلد محميًا بكلمة مرور في خصوصية المجلدات.')}
      >
        {editing && (
          <form className="ds-form" onSubmit={(e) => { void save(e) }}>
            <Field
              label={tr(locale, 'Folder', 'المجلد')}
              hint={tr(locale, 'Relative to your home folder, for example public_html/members', 'نسبةً إلى مجلدك الرئيسي، مثل public_html/members')}
              required
            >
              {({ id }) => (
                <Input
                  id={id}
                  value={editing.folder.path}
                  onChange={(e) => setEditing({ ...editing, folder: { ...editing.folder, path: e.target.value } })}
                  readOnly={!editing.isNew}
                  technicalLtr
                  required
                />
              )}
            </Field>
            <Field
              label={tr(locale, 'Sign-in addresses allowed in 2 hours', 'عدد عناوين الدخول المسموح بها خلال ساعتين')}
              hint={tr(locale, 'From 1 to 1000 different IP addresses per user', 'من 1 إلى 1000 عنوان IP مختلف لكل مستخدم')}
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
            <Field label={tr(locale, 'Redirect URL', 'رابط التحويل')} required>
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
            <Field label={tr(locale, 'Alert email (optional)', 'بريد التنبيه (اختياري)')}>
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
              label={tr(locale, 'Disable users who pass the limit', 'تعطيل المستخدمين الذين يتجاوزون الحد')}
            />
            <div className="flex justify-end gap-3 pt-2">
              <Button variant="secondary" onClick={() => setEditing(null)} disabled={submitting}>{t('common.cancel')}</Button>
              <Button type="submit" variant="primary" loading={submitting}>{t('common.save')}</Button>
            </div>
          </form>
        )}
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Remove leech protection', 'إزالة الحماية من مشاركة الحسابات')}
        description={tr(locale, 'Users of this folder are no longer redirected for signing in from many addresses. The folder keeps its password.', 'لن يُحوَّل مستخدمو هذا المجلد عند الدخول من عناوين كثيرة. يبقى المجلد محميًا بكلمة المرور.')}
        targetLabel={removeTarget ?? undefined}
        confirmLabel={tr(locale, 'Remove', 'إزالة')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiPost<LeechProtectionView>('/api/account/leech-protection', { expectedRevision: data.revision, remove: removeTarget })
          await load()
          pushToast({ title: tr(locale, 'Leech protection removed', 'تمت إزالة الحماية من مشاركة الحسابات'), tone: 'ok' })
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
      label: tr(locale, 'SSH shell', 'طرفية SSH'),
      value: data?.login.enabled ? tr(locale, 'Jailed', 'معزولة') : t('common.disabled'),
      badge: { tone: data?.login.enabled ? 'ok' : 'neutral', label: data?.login.accountShell ? stateLabel(locale, data.login.accountShell) : '—' },
    },
    {
      id: 'port',
      label: tr(locale, 'SSH port', 'منفذ SSH'),
      value: data?.login.port ? formatNumber(data.login.port, locale) : '—',
    },
    {
      id: 'keys',
      label: tr(locale, 'Authorized keys', 'المفاتيح المصرح بها'),
      value: data ? `${formatNumber(data.capacity.used, locale)} / ${formatNumber(data.capacity.maxKeys, locale)}` : '0',
    },
    {
      id: 'sessions',
      label: tr(locale, 'Open SSH sessions', 'جلسات SSH المفتوحة'),
      value: data?.openSessions?.state === 'read' && data.openSessions.count !== null
        ? formatNumber(data.openSessions.count, locale)
        : '—',
    },
  ], [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountSshView['keys'][number]>[]>(() => [
    {
      id: 'comment',
      header: tr(locale, 'Key / Comment', 'المفتاح / التعليق'),
      cell: r => (
        <div>
          <div className="font-medium text-text">{r.comment || tr(locale, 'Unnamed key', 'مفتاح بلا اسم')}</div>
          <div className="text-[12px] text-muted"><TechnicalCode>{r.fingerprint}</TechnicalCode></div>
        </div>
      ),
      sortValue: r => r.comment || r.fingerprint,
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: tr(locale, 'Type', 'النوع'),
      cell: r => <TechnicalCode>{r.type}</TechnicalCode>,
      sortValue: r => r.type,
      mobileRole: 'secondary',
    },
    {
      id: 'bits',
      header: tr(locale, 'Bits', 'البتات'),
      cell: r => r.bits ? formatNumber(r.bits, locale) : '—',
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveTarget(r.fingerprint)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Add SSH key', 'إضافة مفتاح SSH'),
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
          label: tr(locale, 'Open web terminal', 'فتح الطرفية'),
          onSelect: () => { void navigate('/advanced/terminal') },
        },
      ]}
    >
      {data && (
        <div className="space-y-6">
          <DataTable
            rows={data.keys}
            columns={columns}
            getRowId={r => `${r.line}-${r.fingerprint}`}
            getRowLabel={r => r.comment || r.fingerprint}
            emptyTitle={tr(locale, 'No authorized SSH keys', 'لا توجد مفاتيح SSH مصرح بها')}
            emptyDescription={tr(locale, 'Add an Ed25519, ECDSA, or RSA (>= 3072-bit) public key.', 'أضف مفتاحًا عامًا من نوع Ed25519 أو ECDSA أو RSA (>= 3072 بت).')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog open={addOpen} onOpenChange={setAddOpen} title={tr(locale, 'Authorize SSH public key', 'تصريح مفتاح SSH عام')}>
        <form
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
              pushToast({ title: tr(locale, 'SSH key added', 'تمت إضافة مفتاح SSH'), tone: 'ok' })
            } catch (err) {
              pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
            } finally {
              setSubmitting(false)
            }
          }}
        >
          <Field
            label={tr(locale, 'Public key line', 'سطر المفتاح العام')}
            hint={tr(locale, 'Paste one OpenSSH public key line (ssh-ed25519, ecdsa-sha2-*, or ssh-rsa).', 'ألصق سطر مفتاح OpenSSH عام واحد.')}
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
        </form>
      </Dialog>

      <ConfirmDialog
        open={removeTarget !== null}
        onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
        title={tr(locale, 'Remove SSH key', 'حذف مفتاح SSH')}
        description={tr(locale, 'Revoke access for this SSH key fingerprint.', 'إلغاء صلاحية الدخول لبصمة المفتاح هذه.')}
        targetLabel={removeTarget ?? undefined}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !data) return
          await apiDelete<AccountSshView>('/api/account/ssh/keys', {
            expectedRevision: data.file.revision,
            fingerprint: removeTarget,
          })
          await load()
          pushToast({ title: tr(locale, 'SSH key removed', 'تمت إزالة مفتاح SSH'), tone: 'ok' })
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
        label: tr(locale, 'ClamAV engine', 'محرك ClamAV'),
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
        label: tr(locale, 'Definitions DB', 'قاعدة التعريفات'),
        value: eng?.signatureVersion ? formatNumber(eng.signatureVersion, locale) : '—',
        helper: eng?.signatureDate ? <Bdi>{toAsciiDigits(eng.signatureDate)}</Bdi> : undefined,
      },
      {
        id: 'cooldown',
        label: tr(locale, 'Cooldown window', 'فترة الانتظار'),
        value: data ? formatDuration(data.limits.cooldownMinutes * 60, locale) : '—',
      },
      {
        id: 'scans',
        label: tr(locale, 'Recent scans', 'الفحوصات الأخيرة'),
        value: data ? formatNumber(data.scans.length, locale) : '0',
      },
    ]
  }, [data, locale, t])

  const columns = useMemo<DataTableColumn<AccountScanRow>[]>(() => [
    {
      id: 'created',
      header: tr(locale, 'Started', 'بدأ في'),
      cell: r => <FormattedTime value={r.createdAt} locale={locale} />,
      sortValue: r => r.createdAt,
      mobileRole: 'primary',
    },
    {
      id: 'result',
      header: tr(locale, 'Result', 'النتيجة'),
      cell: r => {
        const tone = r.result === 'clean' ? 'ok' : r.result === 'infected' ? 'bad' : r.result === 'pending' ? 'info' : 'warn'
        return <StatusBadge tone={tone} label={stateLabel(locale, r.result)} />
      },
      sortValue: r => r.result,
      mobileRole: 'metric',
    },
    {
      id: 'files',
      header: tr(locale, 'Files scanned', 'الملفات المفحوصة'),
      cell: r => r.summary?.scannedFiles !== null && r.summary?.scannedFiles !== undefined
        ? formatNumber(r.summary.scannedFiles, locale)
        : '—',
      numeric: true,
      mobileRole: 'secondary',
    },
    {
      id: 'infected',
      header: tr(locale, 'Detections', 'الاكتشافات'),
      cell: r => formatNumber(r.infected.length, locale),
      numeric: true,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button
          variant="secondary"
          size="sm"
          disabled={r.infected.length === 0}
          onClick={() => setFindingsTarget(r)}
        >
          {tr(locale, 'View findings', 'عرض النتائج')}
        </Button>
      ),
    },
  ], [locale, t])

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={data?.engine.state === 'read' && data.jobsAvailable ? 'verified' : 'host-gated'}
      loading={loading && !data}
      error={error}
      onRetry={() => { void load() }}
      primaryAction={{
        label: tr(locale, 'Start scan', 'بدء الفحص'),
        icon: <ShieldCheck className="size-4" />,
        disabled: !data?.start.allowed || starting,
        onClick: async () => {
          setStarting(true)
          try {
            await apiPost<AccountVirusScanView>('/api/account/virus-scan', {})
            await load()
            pushToast({ title: tr(locale, 'Virus scan started', 'تم بدء الفحص الأمني'), tone: 'ok' })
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
            getRowId={r => r.jobId}
            getRowLabel={r => r.jobId}
            toolbarExtra={
              <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-3.5" />} onClick={() => { void load() }}>
                {t('common.refresh')}
              </Button>
            }
            emptyTitle={tr(locale, 'No scan history yet', 'لا يوجد سجل فحص بعد')}
            emptyDescription={tr(locale, 'Run a scan of your home directory to inspect files with ClamAV.', 'شغّل فحصًا لمجلدك الرئيسي عبر ClamAV.')}
          />
          <StatStrip items={stats} />
        </div>
      )}

      <Dialog
        open={findingsTarget !== null}
        onOpenChange={(open) => { if (!open) setFindingsTarget(null) }}
        title={tr(locale, 'Scan findings', 'نتائج الفحص')}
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
