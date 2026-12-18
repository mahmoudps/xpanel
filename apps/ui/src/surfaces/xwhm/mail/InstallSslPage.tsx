import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { Wizard } from '../../../components/Wizard.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  Textarea,
  type WorkspacePageProps,
} from './shared.tsx'

interface WorkspaceAccount {
  readonly id: string
  readonly username: string
  readonly status: string
}

interface WorkspaceDomain {
  readonly id: string
  readonly accountId: string
  readonly name: string
  readonly certificateId: string | null
}

interface CertWorkspaceData {
  readonly revision: number
  readonly accounts: readonly WorkspaceAccount[]
  readonly domains: readonly WorkspaceDomain[]
  readonly capabilities: { readonly install: boolean }
}

interface InstallDraft {
  readonly certPem: string
  readonly caBundlePem: string
  readonly keyPem: string
  readonly requiredNames: readonly string[]
  readonly storeCertChoice: string
  readonly revision: number
}

const EMPTY_DRAFT: InstallDraft = { certPem: '', caBundlePem: '', keyPem: '', requiredNames: [], storeCertChoice: '', revision: 0 }

interface AccountSslStoreCert {
  readonly id: string
  readonly label: string | null
  readonly commonName: string | null
  readonly names: readonly string[]
  readonly notAfter: string | null
  readonly valid: boolean
}

export default function InstallSslPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const workspaceResource = useLiveResource((signal) =>
    apiGet<CertWorkspaceData>('/api/certificate-workspace', { signal }),
  )
  const { data: workspace, loading, reload: loadWorkspace } = workspaceResource
  const error = workspaceResource.error ? extractErrorMessage(workspaceResource.error, locale) : null

  const [selectedUsernameChoice, setSelectedUsername] = useState('')
  const selectedUsername =
    selectedUsernameChoice && workspace?.accounts.some(a => a.username === selectedUsernameChoice)
      ? selectedUsernameChoice
      : workspace?.accounts[0]?.username ?? ''
  const [selectedDomain, setSelectedDomain] = useState('')

  const [sourceMode, setSourceMode] = useState<'paste' | 'store'>('paste')
  // The certificate material is the edit; it keeps the workspace revision it began from.
  const savedDraft = useMemo(
    () => (workspace ? { ...EMPTY_DRAFT, revision: workspace.revision } : null),
    [workspace],
  )
  const draft = useLiveForm(savedDraft, EMPTY_DRAFT)
  const { certPem, caBundlePem, keyPem, requiredNames, storeCertChoice } = draft.values
  const setCertPem = (value: string) => draft.set('certPem', value)
  const setCaBundlePem = (value: string) => draft.set('caBundlePem', value)
  const setKeyPem = (value: string) => draft.set('keyPem', value)
  const setStoreCertId = (value: string) => draft.set('storeCertChoice', value)
  const setRequiredNames = (next: (current: readonly string[]) => readonly string[]) =>
    draft.setValues(current => ({ ...current, requiredNames: next(current.requiredNames) }))
  const storeResource = useLiveResource(
    async (signal) => {
      if (!selectedUsername || sourceMode !== 'store') return []
      try {
        const res = await apiGet<{ certificates: AccountSslStoreCert[] }>(
          `/api/accounts/${encodeURIComponent(selectedUsername)}/ssl`,
          { signal },
        )
        return (res.certificates ?? []).filter(c => c.valid)
      } catch (err) {
        if (signal.aborted) throw err
        return []
      }
    },
    { deps: [selectedUsername, sourceMode] },
  )
  const storeCerts: readonly AccountSslStoreCert[] = storeResource.data ?? []
  const storeCertId = storeCerts.some(c => c.id === storeCertChoice) ? storeCertChoice : storeCerts[0]?.id ?? ''

  const [submitting, setSubmitting] = useState(false)
  const [installedResult, setInstalledResult] = useState<{
    readonly names: readonly string[]
    readonly notAfter: string
    readonly fingerprintSha256: string | null
  } | null>(null)

  const selectedAccount = useMemo(
    () => workspace?.accounts.find(a => a.username === selectedUsername) ?? null,
    [workspace, selectedUsername],
  )

  const accountDomains = useMemo(() => {
    if (!workspace || !selectedAccount) return []
    return workspace.domains.filter(d => d.accountId === selectedAccount.id)
  }, [workspace, selectedAccount])

  useEffect(() => {
    if (!accountDomains.some(d => d.name === selectedDomain)) {
      setSelectedDomain(accountDomains[0]?.name ?? '')
      setRequiredNames(() => [])
    }
  }, [accountDomains, selectedDomain])

  const toggleRequiredName = (name: string) => {
    setRequiredNames(prev => (prev.includes(name) ? prev.filter(n => n !== name) : [...prev, name].slice(0, 20)))
  }

  const candidateExtraNames = useMemo(() => {
    if (!selectedDomain) return []
    const set = new Set<string>()
    if (!selectedDomain.startsWith('www.')) set.add(`www.${selectedDomain}`)
    for (const d of accountDomains) {
      if (d.name !== selectedDomain) set.add(d.name)
    }
    return [...set].slice(0, 20)
  }, [selectedDomain, accountDomains])

  const preflightKey = `${selectedUsername}|${selectedDomain}|${sourceMode}|${certPem.length}|${keyPem.length}|${storeCertId}`

  const runPreflight = useCallback(async () => {
    if (!selectedUsername || !selectedDomain) {
      return { ok: false, message: bi(locale, 'Choose an account and domain', 'اختر حساباً ونطاقاً') }
    }
    if (sourceMode === 'store') {
      return storeCertId
        ? { ok: true, message: bi(locale, 'Stored certificate selected', 'تم اختيار شهادة من المخزن') }
        : { ok: false, message: bi(locale, 'Select a stored certificate', 'اختر شهادة محفوظة') }
    }
    if (!certPem.includes('-----BEGIN CERTIFICATE-----')) {
      return { ok: false, message: bi(locale, 'Certificate PEM missing', 'نص الشهادة PEM مفقود') }
    }
    if (/ENCRYPTED PRIVATE KEY|Proc-Type:/i.test(keyPem)) {
      return { ok: false, message: bi(locale, 'Remove passphrase from private key', 'أزل عبارة المرور من المفتاح الخاص') }
    }
    if (!/-----BEGIN (?:RSA |EC )?PRIVATE KEY-----/.test(keyPem)) {
      return { ok: false, message: bi(locale, 'Private key PEM missing', 'المفتاح الخاص PEM مفقود') }
    }
    return { ok: true, message: bi(locale, 'PEM format looks ready', 'تنسيق PEM جاهز للتحقق') }
  }, [selectedUsername, selectedDomain, sourceMode, storeCertId, certPem, keyPem, locale])

  const handleInstall = async () => {
    if (!workspace || submitting) return
    setSubmitting(true)
    try {
      const fullchainPem = [certPem.trim(), caBundlePem.trim()].filter(Boolean).join('\n') + '\n'
      const body = sourceMode === 'store'
        ? {
            username: selectedUsername,
            domain: selectedDomain,
            expectedRevision: draft.values.revision,
            storeCertificateId: storeCertId,
            ...(caBundlePem.trim() ? { caBundlePem: `${caBundlePem.trim()}\n` } : {}),
            ...(requiredNames.length > 0 ? { requiredNames } : {}),
          }
        : {
            username: selectedUsername,
            domain: selectedDomain,
            expectedRevision: draft.values.revision,
            fullchainPem,
            privateKeyPem: `${keyPem.trim()}\n`,
            ...(requiredNames.length > 0 ? { requiredNames } : {}),
          }
      const res = await apiPost<{
        certificate: {
          readonly names: readonly string[]
          readonly notAfter: string
          readonly fingerprintSha256: string | null
        }
      }>('/api/certificate-workspace/install', body)
      draft.markSaved()
      setInstalledResult(res.certificate)
      pushToast({
        title: bi(locale, 'Certificate installed', 'تم تثبيت الشهادة'),
        description: selectedDomain,
        tone: 'ok',
      })
      await loadWorkspace()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Certificate installation failed', 'فشل تثبيت الشهادة'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={workspace?.capabilities.install === false ? 'host-gated' : 'verified'} />}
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

      {loading ? (
        <Card>
          <div className="space-y-4">
            <Skeleton heightClass="h-8" widthClass="w-56" />
            <Skeleton heightClass="h-40" />
          </div>
        </Card>
      ) : error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadWorkspace()} />
      ) : installedResult ? (
        <Card>
          <div className="space-y-4">
            <div className="flex items-center gap-3">
              <StatusBadge tone="ok" label={bi(locale, 'Installed & bound', 'مُثبّتة ومرتبطة')} />
              <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                <Bdi>{selectedDomain}</Bdi>
              </h2>
            </div>
            <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px]">
              <div>
                <dt className="text-muted">{bi(locale, 'Covered names', 'الأسماء المغطاة')}</dt>
                <dd className="font-mono text-text"><Bdi>{installedResult.names.join(', ')}</Bdi></dd>
              </div>
              <div>
                <dt className="text-muted">{bi(locale, 'Expires', 'تنتهي في')}</dt>
                <dd className="font-mono text-text"><Bdi data-ds-ts="true">{formatTimestamp(installedResult.notAfter, locale)}</Bdi></dd>
              </div>
              <div className="sm:col-span-2">
                <dt className="text-muted">SHA-256</dt>
                <dd className="font-mono text-[12px] break-all text-text-2"><Bdi>{installedResult.fingerprintSha256 ?? '—'}</Bdi></dd>
              </div>
            </dl>
            <div className="flex flex-wrap gap-3">
              <Link to="/whm/ssl" className="ds-btn ds-btn--primary">
                {bi(locale, 'View all certificates', 'عرض كل الشهادات')}
              </Link>
              <button
                type="button"
                className="ds-btn ds-btn--secondary"
                onClick={() => {
                  setInstalledResult(null)
                  draft.discard()
                }}
              >
                {bi(locale, 'Install another certificate', 'تثبيت شهادة أخرى')}
              </button>
            </div>
          </div>
        </Card>
      ) : (
        <>
        <LiveFormNotice form={draft} />
        <Wizard
          preflightKey={preflightKey}
          onPreflight={runPreflight}
          submitLabel={bi(locale, 'Install certificate', 'تثبيت الشهادة')}
          submitting={submitting}
          onSubmit={handleInstall}
          summaryItems={[
            { label: bi(locale, 'Account', 'الحساب'), value: <Bdi className="font-mono">{selectedUsername || '—'}</Bdi> },
            { label: bi(locale, 'Domain', 'النطاق'), value: <Bdi className="font-mono">{selectedDomain || '—'}</Bdi> },
            { label: bi(locale, 'Additional SANs', 'أسماء SAN إضافية'), value: formatNumber(requiredNames.length, locale) },
            { label: bi(locale, 'Material source', 'مصدر الشهادة'), value: sourceMode === 'paste' ? bi(locale, 'Pasted PEM', 'لصق PEM') : bi(locale, 'Account SSL store', 'مخزن SSL للحساب') },
          ]}
          dryRunPlan={[
            bi(locale, 'Validate X.509 leaf, chain order, validity window, and private key match', 'التحقق من شهادة X.509 وترتيب السلسلة والصلاحية وتطابق المفتاح الخاص'),
            bi(locale, 'Verify all covered SANs belong to the selected account', 'التأكد من ملكية الحساب لجميع الأسماء المغطاة'),
            bi(locale, 'Bind certificate to the target domain and trigger configuration reconcile', 'ربط الشهادة بالنطاق المستهدف وتطبيق الإعدادات'),
          ]}
          steps={[
            {
              id: 'target',
              title: bi(locale, 'Domain & SAN coverage', 'النطاق والأسماء المغطاة'),
              description: bi(locale, 'Select the hosting account, primary domain, and any additional SAN names the certificate must cover.', 'اختر حساب الاستضافة والنطاق الأساسي وأي أسماء إضافية يجب تغطيتها.'),
              validate: () => Boolean(selectedUsername && selectedDomain),
              content: (
                <div className="ds-form">
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <Field label={bi(locale, 'Account', 'الحساب')} required>
                      {({ id, describedBy, invalid }) => (
                        <Select
                          id={id}
                          ariaDescribedBy={describedBy}
                          invalid={invalid}
                          value={selectedUsername}
                          onValueChange={setSelectedUsername}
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
                          value={selectedDomain}
                          onValueChange={setSelectedDomain}
                          options={accountDomains.map(d => ({ value: d.name, label: d.name }))}
                        />
                      )}
                    </Field>
                  </div>

                  {candidateExtraNames.length > 0 && (
                    <div className="space-y-2">
                      <span className="text-[14px] leading-[22px] font-medium text-text">
                        {bi(locale, 'Additional names to verify (optional)', 'أسماء إضافية للتحقق (اختياري)')}
                      </span>
                      <div className="flex flex-wrap gap-2">
                        {candidateExtraNames.map((name) => {
                          const checked = requiredNames.includes(name)
                          return (
                            <label
                              key={name}
                              className={`inline-flex items-center gap-2 min-h-[44px] sm:min-h-0 rounded-control border px-3 py-1.5 text-[13px] cursor-pointer ${
                                checked ? 'border-accent-line bg-accent-soft text-accent font-medium' : 'border-line bg-subtle text-text-2'
                              }`}
                            >
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() => toggleRequiredName(name)}
                                className="size-4 accent-accent"
                              />
                              <Bdi className="font-mono">{name}</Bdi>
                            </label>
                          )
                        })}
                      </div>
                    </div>
                  )}
                </div>
              ),
            },
            {
              id: 'material',
              title: bi(locale, 'Certificate & private key', 'الشهادة والمفتاح الخاص'),
              description: bi(locale, 'Paste PEM blocks or select an existing certificate from the account SSL store.', 'الصق نصوص PEM أو اختر شهادة محفوظة في مخزن SSL للحساب.'),
              validate: () => (sourceMode === 'store' ? Boolean(storeCertId) : Boolean(certPem.trim() && keyPem.trim())),
              content: (
                <div className="ds-form">
                  <Field label={bi(locale, 'Certificate source', 'مصدر الشهادة')}>
                    {({ id, describedBy, invalid }) => (
                      <Select
                        id={id}
                        ariaDescribedBy={describedBy}
                        invalid={invalid}
                        value={sourceMode}
                        onValueChange={v => setSourceMode(v as 'paste' | 'store')}
                        options={[
                          { value: 'paste', label: bi(locale, 'Paste certificate & private key (PEM)', 'لصق الشهادة والمفتاح الخاص (PEM)') },
                          { value: 'store', label: bi(locale, 'Install from account SSL store', 'التثبيت من مخزن SSL للحساب') },
                        ]}
                      />
                    )}
                  </Field>

                  {sourceMode === 'paste' ? (
                    <>
                      <Field label={bi(locale, 'Site certificate (PEM)', 'شهادة الموقع (PEM)')} required>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={6}
                            value={certPem}
                            onChange={e => setCertPem(e.target.value)}
                            placeholder="-----BEGIN CERTIFICATE-----"
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'CA bundle (optional PEM)', 'سلسلة المرجع CA (اختياري)')}>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={4}
                            value={caBundlePem}
                            onChange={e => setCaBundlePem(e.target.value)}
                            placeholder="-----BEGIN CERTIFICATE-----"
                          />
                        )}
                      </Field>
                      <Field
                        label={bi(locale, 'Private key (unencrypted PEM)', 'المفتاح الخاص (PEM بدون عبارة مرور)')}
                        required
                      >
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={6}
                            value={keyPem}
                            onChange={e => setKeyPem(e.target.value)}
                            placeholder={bi(locale, 'Paste PEM private key (PKCS#8 / RSA)', 'الصق المفتاح الخاص بصيغة PEM (PKCS#8 / RSA)')}
                          />
                        )}
                      </Field>
                    </>
                  ) : (
                    <>
                      <Field label={bi(locale, 'Stored certificate', 'الشهادة المحفوظة')} required>
                        {({ id, describedBy, invalid }) => (
                          <Select
                            id={id}
                            ariaDescribedBy={describedBy}
                            invalid={invalid}
                            value={storeCertId}
                            onValueChange={setStoreCertId}
                            placeholder={bi(locale, 'No stored certificates found', 'لا توجد شهادات محفوظة')}
                            options={storeCerts.map(c => ({
                              value: c.id,
                              label: `${c.commonName ?? c.label ?? c.id} (${c.names.join(', ')})`,
                            }))}
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Additional CA bundle (optional PEM)', 'سلسلة CA إضافية (اختياري)')}>
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={4}
                            value={caBundlePem}
                            onChange={e => setCaBundlePem(e.target.value)}
                          />
                        )}
                      </Field>
                    </>
                  )}
                </div>
              ),
            },
            {
              id: 'review',
              title: bi(locale, 'Review & install', 'المراجعة والتثبيت'),
              description: bi(locale, 'Confirm the target domain and certificate material before installing.', 'راجع النطاق المستهدف وبيانات الشهادة قبل التثبيت.'),
              content: (
                <p className="text-[14px] leading-[22px] text-text-2">
                  {bi(
                    locale,
                    'The server will parse and verify every PEM block, ensure key strength (RSA >= 2048 or EC P-256/P-384), bind the certificate, and reconcile TLS configuration.',
                    'سيقوم الخادم بالتحقق من الشهادة وسلسلة الثقة وقوة المفتاح ومطابقته ثم ربط الشهادة وتحديث إعدادات TLS.',
                  )}
                </p>
              ),
            },
          ]}
        />
        </>
      )}
    </div>
  )
}
