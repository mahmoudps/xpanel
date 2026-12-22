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
import { isCertificatePem, privateKeyMessage, privateKeyProblem } from '../../../lib/form-rules.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  Textarea,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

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
      return { ok: false, message: translate(locale, 'xwhmMail.installSsl.chooseAccountDomain') }
    }
    if (sourceMode === 'store') {
      return storeCertId
        ? { ok: true, message: translate(locale, 'xwhmMail.installSsl.storedCertificateSelected') }
        : { ok: false, message: translate(locale, 'xwhmMail.installSsl.selectStoredCertificate') }
    }
    if (!isCertificatePem(certPem)) {
      return { ok: false, message: translate(locale, 'xwhmMail.installSsl.certificatePemMissing') }
    }
    const keyProblem = privateKeyProblem(keyPem)
    if (keyProblem) {
      return {
        ok: false,
        message: translate(locale, keyProblem === 'encrypted' ? 'xwhmMail.installSsl.removePassphrasePrivateKey' : 'xwhmMail.installSsl.privateKeyPemMissing'),
      }
    }
    return { ok: true, message: translate(locale, 'xwhmMail.installSsl.pemFormatLooksReady') }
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
        title: translate(locale, 'xwhmMail.installSsl.certificateInstalled'),
        description: selectedDomain,
        tone: 'ok',
      })
      await loadWorkspace()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmMail.installSsl.certificateInstallationFailed'),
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
              <StatusBadge tone="ok" label={translate(locale, 'xwhmMail.installSsl.installedBound')} />
              <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                <Bdi>{selectedDomain}</Bdi>
              </h2>
            </div>
            <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px]">
              <div>
                <dt className="text-muted">{translate(locale, 'xwhmMail.installSsl.coveredNames')}</dt>
                <dd className="font-mono text-text"><Bdi>{installedResult.names.join(', ')}</Bdi></dd>
              </div>
              <div>
                <dt className="text-muted">{translate(locale, 'xwhmMail.common.expires')}</dt>
                <dd className="font-mono text-text"><Bdi data-ds-ts="true">{formatTimestamp(installedResult.notAfter, locale)}</Bdi></dd>
              </div>
              <div className="sm:col-span-2">
                <dt className="text-muted">SHA-256</dt>
                <dd className="font-mono text-[12px] break-all text-text-2"><Bdi>{installedResult.fingerprintSha256 ?? '—'}</Bdi></dd>
              </div>
            </dl>
            <div className="flex flex-wrap gap-3">
              <Link to="/whm/ssl" className="ds-btn ds-btn--primary">
                {translate(locale, 'xwhmMail.installSsl.viewAllCertificates')}
              </Link>
              <button
                type="button"
                className="ds-btn ds-btn--secondary"
                onClick={() => {
                  setInstalledResult(null)
                  draft.discard()
                }}
              >
                {translate(locale, 'xwhmMail.installSsl.installAnotherCertificate')}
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
          submitLabel={translate(locale, 'xwhmMail.installSsl.installCertificate')}
          submitting={submitting}
          onSubmit={handleInstall}
          summaryItems={[
            { label: translate(locale, 'xwhmMail.common.account'), value: <Bdi className="font-mono">{selectedUsername || '—'}</Bdi> },
            { label: translate(locale, 'xwhmMail.common.domain'), value: <Bdi className="font-mono">{selectedDomain || '—'}</Bdi> },
            { label: translate(locale, 'xwhmMail.installSsl.additionalSans'), value: formatNumber(requiredNames.length, locale) },
            { label: translate(locale, 'xwhmMail.installSsl.materialSource'), value: sourceMode === 'paste' ? translate(locale, 'xwhmMail.installSsl.pastedPem') : translate(locale, 'xwhmMail.installSsl.accountSslStore') },
          ]}
          dryRunPlan={[
            translate(locale, 'xwhmMail.installSsl.validateX509LeafChain'),
            translate(locale, 'xwhmMail.installSsl.verifyAllCoveredSansBelong'),
            translate(locale, 'xwhmMail.installSsl.bindCertificateTargetDomainTrigger'),
          ]}
          steps={[
            {
              id: 'target',
              title: translate(locale, 'xwhmMail.installSsl.domainSanCoverage'),
              description: translate(locale, 'xwhmMail.installSsl.selectHostingAccountPrimaryDomain'),
              content: (
                <div className="ds-form">
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                    <Field label={translate(locale, 'xwhmMail.common.account')} required>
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
                    <Field label={translate(locale, 'xwhmMail.common.hostedDomain')} required>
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
                        {translate(locale, 'xwhmMail.installSsl.additionalNamesVerifyOptional')}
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
              title: translate(locale, 'xwhmMail.installSsl.certificatePrivateKey'),
              description: translate(locale, 'xwhmMail.installSsl.pastePemBlocksSelectExisting'),
              content: (
                <div className="ds-form">
                  <Field label={translate(locale, 'xwhmMail.installSsl.certificateSource')}>
                    {({ id, describedBy, invalid }) => (
                      <Select
                        id={id}
                        ariaDescribedBy={describedBy}
                        invalid={invalid}
                        value={sourceMode}
                        onValueChange={v => setSourceMode(v as 'paste' | 'store')}
                        options={[
                          { value: 'paste', label: translate(locale, 'xwhmMail.installSsl.pasteCertificatePrivateKeyPem') },
                          { value: 'store', label: translate(locale, 'xwhmMail.installSsl.installAccountSslStore') },
                        ]}
                      />
                    )}
                  </Field>

                  {sourceMode === 'paste' ? (
                    <>
                      <Field
                        label={translate(locale, 'xwhmMail.installSsl.siteCertificatePem')}
                        required
                        problem={isCertificatePem(certPem) ? null : t('forms.certificatePem')}
                      >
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
                      <Field label={translate(locale, 'xwhmMail.installSsl.caBundleOptionalPem')} problem={isCertificatePem(caBundlePem) ? null : t('forms.certificatePem')}>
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
                        label={translate(locale, 'xwhmMail.installSsl.privateKeyUnencryptedPem')}
                        required
                        problem={privateKeyMessage(t, keyPem)}
                      >
                        {({ id, describedBy }) => (
                          <Textarea
                            id={id}
                            aria-describedby={describedBy}
                            technicalLtr
                            rows={6}
                            value={keyPem}
                            onChange={e => setKeyPem(e.target.value)}
                            placeholder={translate(locale, 'xwhmMail.installSsl.pastePemPrivateKeyPkcs')}
                          />
                        )}
                      </Field>
                    </>
                  ) : (
                    <>
                      <Field label={translate(locale, 'xwhmMail.installSsl.storedCertificate')} required>
                        {({ id, describedBy, invalid }) => (
                          <Select
                            id={id}
                            ariaDescribedBy={describedBy}
                            invalid={invalid}
                            value={storeCertId}
                            onValueChange={setStoreCertId}
                            placeholder={translate(locale, 'xwhmMail.installSsl.noStoredCertificatesFound')}
                            options={storeCerts.map(c => ({
                              value: c.id,
                              label: `${c.commonName ?? c.label ?? c.id} (${c.names.join(', ')})`,
                            }))}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmMail.installSsl.additionalCaBundleOptionalPem')} problem={isCertificatePem(caBundlePem) ? null : t('forms.certificatePem')}>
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
              title: translate(locale, 'xwhmMail.installSsl.reviewInstall'),
              description: translate(locale, 'xwhmMail.installSsl.confirmTargetDomainCertificateMaterial'),
              content: (
                <p className="text-[14px] leading-[22px] text-text-2">
                  {translate(locale, 'xwhmMail.installSsl.serverParseVerifyEveryPem')}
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
