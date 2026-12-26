import { AlertTriangle, CheckCircle2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { useNavigate } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  ErrorState,
  Field,
  Input,
  IsolatedText,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  useToast,
  Wizard,
  type WizardStep,
  type WizardSummaryEntry,
} from '../../../components/index.ts'
import { useWizardReview } from '../../../components/Wizard.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { hostWarningLines, type HostWarning } from '../../../lib/host-warnings.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { nameList } from '../../../lib/partial-result.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  isUnlimitedPlan,
  planOptions,
  planOptionsHint,
  type PlanRecord,
  type ResellerRecord,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

interface PreflightResult {
  readonly checkedAt: string
  readonly username: { readonly status: 'empty' | 'available' | 'invalid' | 'taken'; readonly value: string; readonly reason: string | null }
  readonly primaryDomain: { readonly status: 'empty' | 'available' | 'invalid' | 'taken'; readonly value: string; readonly reason: string | null }
  readonly capacity: {
    readonly status: 'fits' | 'exceeds' | 'unavailable'
    readonly ownerUsername: string | null
    readonly accountsAfter: number | null
    readonly reason: string | null
  }
  readonly preview: {
    readonly linuxUser: string | null
    readonly home: string | null
    readonly dnsZone: string | null
    readonly mailDomain: string | null
  }
}

interface IpAllocationResponse {
  readonly defaultSharedIpv4: { readonly poolId: string; readonly address: string } | null
  readonly dedicated: {
    readonly entitled: boolean
    readonly unallocated: readonly { readonly poolId: string; readonly address: string; readonly version: 4 | 6 }[]
    readonly count: number
  }
}

interface AccountCreateReply {
  readonly account?: { readonly id: string; readonly username: string; readonly primaryDomain: string }
  /** The skeleton files a new account starts with. */
  readonly skeleton?: { readonly copied: number; readonly failed: readonly string[]; readonly error?: string }
  readonly hostWarnings?: readonly HostWarning[]
}

/** What the account was created without, one sentence each. */
export function creationGaps({ skeleton }: AccountCreateReply, locale: LocaleCode): readonly string[] {
  if (skeleton?.error) return [translate(locale, 'xwhmAccounts.createAccount.skeletonNotRead')]
  if (!skeleton?.failed.length) return []
  return [translate(locale, 'xwhmAccounts.createAccount.skeletonFilesNotCopied', {
    count: formatNumber(skeleton.failed.length, locale), names: nameList(skeleton.failed, locale),
  })]
}

/** Whether the server answered the account it was asked to create; anything else is unknown. */
export function createdAccount(reply: AccountCreateReply | null | undefined, username: string, domain: string): boolean {
  const account = reply?.account
  return Boolean(account?.id && account.username === username && account.primaryDomain === domain)
}

export default function CreateAccountPage({ surface, section, page }: WorkspacePageProps) {
  const navigate = useNavigate()
  const { locale, t, tPage, tSection } = useI18n()
  const { principal, canAccessRoles } = useAuth()
  const canUnlimited = canAccessRoles(['root', 'reseller:allow-unlimited-plans'])
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const { data: choices, error: choicesError, reload: reloadChoices } = useLiveResource(
    async (signal) => {
      const [planRes, resellerRes] = await Promise.all([
        apiGet<{ plans: readonly PlanRecord[] }>('/api/plans', { signal }),
        isRoot ? apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }) : Promise.resolve({ resellers: [] as ResellerRecord[] }),
      ])
      return { plans: planRes.plans ?? [], resellers: resellerRes.resellers ?? [] }
    },
    { deps: [isRoot] },
  )
  const plans: readonly PlanRecord[] = choices?.plans ?? []
  const resellers: readonly ResellerRecord[] = choices?.resellers ?? []
  const loadError = choicesError ? extractErrorMessage(choicesError, locale).message : null

  const [username, setUsername] = useState('')
  const [primaryDomain, setPrimaryDomain] = useState('')
  const [contactEmail, setContactEmail] = useState('')
  const [password, setPassword] = useState('')
  const [forcePasswordChange, setForcePasswordChange] = useState(false)
  const [ownerId, setOwnerId] = useState<string>('')

  const [planId, setPlanId] = useState<string>('')
  const [ipMode, setIpMode] = useState<'shared' | 'dedicated:auto'>('shared')
  const [ipv6, setIpv6] = useState('')

  const [shell, setShell] = useState<'jailed' | 'none'>('jailed')
  const [enableSpf, setEnableSpf] = useState(true)
  const [enableDkim, setEnableDkim] = useState(true)
  const [enableDmarc, setEnableDmarc] = useState(true)

  const { preflightKey, publish, review: preflight, refresh } = useWizardReview<PreflightResult>(
    username, primaryDomain, planId, ownerId, isRoot,
  )
  const [stepError, setStepError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [created, setCreated] = useState<{ readonly username: string; readonly gaps: readonly string[] } | null>(null)
  // A create whose outcome is unknown is never sent again from here: the accounts list tells.
  const [outcomeUnknown, setOutcomeUnknown] = useState(false)

  // Preselect the first visible plan once the choices arrive; the user's own pick is never replaced.
  useEffect(() => {
    const first = choices?.plans.find(p => canUnlimited || !isUnlimitedPlan(p))
    if (first && !planId) {
      setPlanId(first.id)
      setShell(first.shell)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [choices])

  const { data: allocation, error: allocationFailure, reload: reloadAllocation } = useLiveResource(
    async (signal) => {
      if (!planId) return null
      const params = new URLSearchParams({ planId })
      if (isRoot && ownerId) params.set('ownerId', ownerId)
      const result = await apiGet<IpAllocationResponse>(`/api/ips?view=allocation&${params.toString()}`, { signal })
      return { result, planId, ownerId, isRoot }
    },
    { deps: [planId, ownerId, isRoot] },
  )
  const ipAllocation = allocation?.planId === planId && allocation.ownerId === ownerId && allocation.isRoot === isRoot
    ? allocation.result : null
  const ipAllocationError = allocationFailure ? extractErrorMessage(allocationFailure, locale) : null

  useEffect(() => {
    if (ipAllocation && !ipAllocation.dedicated.entitled && ipMode !== 'shared') setIpMode('shared')
  }, [ipAllocation, ipMode])

  const planChoices = useMemo(() => planOptions(plans, canUnlimited, locale), [plans, canUnlimited, locale])
  const selectedPlan = useMemo(() => plans.find(p => p.id === planId) ?? null, [plans, planId])

  const ready = Boolean(preflight?.username.status === 'available' && preflight.primaryDomain.status === 'available'
    && preflight.capacity.status !== 'exceeds' && selectedPlan && !outcomeUnknown)
  const runPreflight = useCallback(async (signal: AbortSignal) => {
    const params = new URLSearchParams()
    if (username.trim()) params.set('username', username.trim().toLowerCase())
    if (primaryDomain.trim()) params.set('primaryDomain', primaryDomain.trim().toLowerCase())
    if (planId) params.set('planId', planId)
    if (isRoot && ownerId) params.set('ownerId', ownerId)
    const result = await apiGet<PreflightResult>(`/api/accounts/preflight?${params.toString()}`, { signal })
    if (result.username.value !== username.trim().toLowerCase() || result.primaryDomain.value !== primaryDomain.trim().toLowerCase()) {
      return { ok: false, message: t('wizard.preflightWarning') }
    }
    publish(signal, result)
    const issues: string[] = []
    if (result.username.status === 'invalid' || result.username.status === 'taken') {
      issues.push(result.username.reason ?? translate(locale, 'xwhmAccounts.createAccount.usernameUnavailable'))
    }
    if (result.primaryDomain.status === 'invalid' || result.primaryDomain.status === 'taken') {
      issues.push(result.primaryDomain.reason ?? translate(locale, 'xwhmAccounts.createAccount.domainUnavailable'))
    }
    if (result.capacity.status === 'exceeds') {
      issues.push(result.capacity.reason ?? translate(locale, 'xwhmAccounts.createAccount.ownerCapacityExceeded'))
    }
    if (result.username.status === 'empty' || result.primaryDomain.status === 'empty') {
      return { ok: false, message: translate(locale, 'xwhmAccounts.createAccount.enterUsernameDomain') }
    }
    return issues.length > 0
      ? { ok: false, message: issues[0]! }
      : { ok: true, message: t('wizard.preflightPassed') }
  }, [username, primaryDomain, planId, isRoot, ownerId, locale, t, publish])

  const dryRunPlan = useMemo<ReactNode[]>(() => {
    const line = (key: string, values: Readonly<Record<string, string>>) => (
      <IsolatedText text={translate(locale, key, values)} tokens={Object.values(values)} />
    )
    const user = preflight?.preview.linuxUser ?? (username.trim().toLowerCase() || '—')
    const domain = preflight?.preview.dnsZone ?? (primaryDomain.trim().toLowerCase() || '—')
    const home = preflight?.preview.home ?? `/home/${user}`
    const record = (on: boolean) => translate(locale, on ? 'xwhmAccounts.createAccount.recordOn' : 'xwhmAccounts.createAccount.recordOff')
    return [
      line('xwhmAccounts.createAccount.createLinuxAccountUserHome', { user, home }),
      line('xwhmAccounts.createAccount.bindPrimaryDomainDomainApache', { domain }),
      ...(selectedPlan
        ? [line('xwhmAccounts.createAccount.applyPlanNameDiskmbDisk', { name: selectedPlan.name, diskMb: formatMibLimit(selectedPlan.resources.diskMb, locale), bandwidthMbMonth: formatMibLimit(selectedPlan.resources.bandwidthMbMonth, locale) })]
        : []),
      line('xwhmAccounts.createAccount.reviewIpv4', {
        address: ipMode === 'shared'
          ? ipAllocation?.defaultSharedIpv4?.address ?? translate(locale, 'xwhmAccounts.createAccount.ipShared')
          : translate(locale, 'xwhmAccounts.createAccount.ipDedicatedAuto'),
      }),
      translate(locale, 'xwhmAccounts.createAccount.reviewMailRecords', { spf: record(enableSpf), dkim: record(enableDkim), dmarc: record(enableDmarc) }),
    ]
  }, [preflight, username, primaryDomain, selectedPlan, ipMode, ipAllocation, enableSpf, enableDkim, enableDmarc, locale])

  const summaryItems = useMemo<WizardSummaryEntry[]>(() => [
    { label: translate(locale, 'xwhmAccounts.createAccount.username'), value: username ? <Bdi>{username.toLowerCase()}</Bdi> : '—' },
    { label: translate(locale, 'xwhmAccounts.common.primaryDomain'), value: primaryDomain ? <Bdi>{primaryDomain.toLowerCase()}</Bdi> : '—' },
    {
      label: translate(locale, 'xwhmAccounts.common.owner'),
      value: isRoot
        ? <Bdi>{ownerId ? (resellers.find(r => r.id === ownerId)?.username ?? ownerId) : 'root'}</Bdi>
        : <Bdi>{principal?.username ?? '—'}</Bdi>,
    },
    { label: translate(locale, 'xwhmAccounts.common.hostingPlan'), value: selectedPlan?.name ?? '—' },
    { label: translate(locale, 'xwhmAccounts.common.shellAccess'), value: shell === 'jailed' ? translate(locale, 'xwhmAccounts.createAccount.jailed') : t('common.disabled') },
    {
      label: translate(locale, 'xwhmAccounts.createAccount.capacityCheck'),
      value: preflight ? (
        <StatusBadge
          tone={preflight.capacity.status === 'exceeds' ? 'bad' : 'neutral'}
          label={preflight.capacity.status === 'exceeds' ? translate(locale, 'xwhmAccounts.createAccount.exceeds')
            : preflight.capacity.status === 'fits' ? translate(locale, 'xwhmAccounts.createAccount.fits')
              : preflight.capacity.reason ?? t('common.unavailable')}
        />
      ) : '—',
    },
  ], [locale, username, primaryDomain, isRoot, ownerId, resellers, principal, selectedPlan, shell, preflight, t])

  const handleSubmit = async () => {
    if (submitting || !ready) return
    setStepError(null)
    setSubmitting(true)
    try {
      const idempotencyKey = `ui-${crypto.randomUUID()}`
      const payload: Record<string, unknown> = {
        username: username.trim().toLowerCase(),
        primaryDomain: primaryDomain.trim().toLowerCase(),
        planId,
        password,
        forcePasswordChange,
        shell,
        ipAssignment: ipMode,
        spf: enableSpf ? 1 : 0,
        dkim: enableDkim ? 1 : 0,
        dmarc: enableDmarc ? 1 : 0,
      }
      if (contactEmail.trim()) payload.contactEmail = contactEmail.trim()
      if (isRoot && ownerId) payload.ownerId = ownerId
      if (ipv6.trim()) payload.ipv6 = ipv6.trim()

      const reply = await apiPost<AccountCreateReply>('/api/accounts', payload, {
        headers: { 'Idempotency-Key': idempotencyKey },
      })

      const expectedUser = username.trim().toLowerCase()
      if (!createdAccount(reply, expectedUser, primaryDomain.trim().toLowerCase())) {
        throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
      }
      const gaps = creationGaps(reply, locale)
      setCreated({ username: expectedUser, gaps: [...gaps, ...hostWarningLines(reply?.hostWarnings ?? [], locale)] })
      pushToast({
        title: translate(locale, 'xwhmAccounts.createAccount.accountCreated'),
        description: [expectedUser, ...gaps].join('. '),
        tone: gaps.length > 0 ? 'warn' : 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      const uncertain = info.unknownOutcome || (err instanceof ApiError && err.stateChanged)
      setOutcomeUnknown(uncertain)
      setStepError(info.message)
      pushToast({
        title: uncertain ? t('states.unknownOutcomeTitle') : translate(locale, 'xwhmAccounts.createAccount.accountCreationFailed'),
        description: info.message,
        tone: uncertain ? 'warn' : 'bad',
      })
    } finally {
      setSubmitting(false)
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'identity',
      title: translate(locale, 'xwhmAccounts.createAccount.domainOwner'),
      description: translate(locale, 'xwhmAccounts.createAccount.assignUsernamePrimaryDomainCredentials'),
      validate: () => {
        if (!/^[a-z][a-z0-9]{0,15}$/.test(username.trim().toLowerCase())) {
          setStepError(translate(locale, 'xwhmAccounts.createAccount.usernameMust116Lowercase'))
          return false
        }
        if (!primaryDomain.trim() || !primaryDomain.includes('.')) {
          setStepError(translate(locale, 'xwhmAccounts.createAccount.enterValidFullyqualifiedPrimaryDomain'))
          return false
        }
        if (password.length < 8) {
          setStepError(t('auth.passwordMinLength'))
          return false
        }
        setStepError(null)
        return true
      },
      content: (
        <div className="ds-form">
          {stepError && <ErrorState message={stepError} />}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field
              label={translate(locale, 'xwhmAccounts.createAccount.username')}
              required
              hint={preflight?.username.reason ?? translate(locale, 'xwhmAccounts.createAccount.116LowercaseLettersDigits')}
              error={preflight?.username.status === 'invalid' || preflight?.username.status === 'taken' ? preflight.username.reason : null}
            >
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={16}
                  autoComplete="off"
                  value={username}
                  onChange={e => setUsername(e.target.value)}
                  placeholder="alpha"
                />
              )}
            </Field>
            <Field
              label={translate(locale, 'xwhmAccounts.common.primaryDomain')}
              required
              hint={preflight?.primaryDomain.reason ?? translate(locale, 'xwhmAccounts.createAccount.dnsZoneMailDomainCreated')}
              error={preflight?.primaryDomain.status === 'invalid' || preflight?.primaryDomain.status === 'taken' ? preflight.primaryDomain.reason : null}
            >
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  autoComplete="off"
                  value={primaryDomain}
                  onChange={e => setPrimaryDomain(e.target.value)}
                  placeholder="example.com"
                />
              )}
            </Field>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.common.contactEmail')}>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  technicalLtr
                  value={contactEmail}
                  onChange={e => setContactEmail(e.target.value)}
                  placeholder="owner@example.com"
                />
              )}
            </Field>
            {isRoot && (
              <Field label={translate(locale, 'xwhmAccounts.common.owner')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={ownerId}
                    onValueChange={setOwnerId}
                    options={[
                      { value: '', label: 'root' },
                      ...resellers.map(r => ({ value: r.id, label: r.username })),
                    ]}
                  />
                )}
              </Field>
            )}
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={t('auth.passwordLabel')} required hint={t('auth.passwordMinLength')}>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  type="password"
                  autoComplete="new-password"
                  aria-describedby={describedBy}
                  value={password}
                  onChange={e => setPassword(e.target.value)}
                  onGenerate={setPassword}
                />
              )}
            </Field>
            <Switch
              checked={forcePasswordChange}
              onCheckedChange={setForcePasswordChange}
              label={translate(locale, 'xwhmAccounts.createAccount.requirePasswordChangeFirstSignin')}
            />
          </div>
        </div>
      ),
    },
    {
      id: 'plan',
      title: translate(locale, 'xwhmAccounts.createAccount.planResources'),
      description: translate(locale, 'xwhmAccounts.createAccount.chooseHostingPackageIpAddress'),
      validate: () => {
        if (!planId) {
          setStepError(translate(locale, 'xwhmAccounts.createAccount.selectHostingPlan'))
          return false
        }
        setStepError(null)
        return true
      },
      content: (
        <div className="ds-form">
          {stepError && <ErrorState message={stepError} />}
          <Field label={translate(locale, 'xwhmAccounts.common.hostingPlan')} required hint={planOptionsHint(planChoices, locale)}>
            {({ id, describedBy }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                value={planId}
                onValueChange={(nextId) => {
                  setPlanId(nextId)
                  const p = plans.find(item => item.id === nextId)
                  if (p) setShell(p.shell)
                }}
                options={planChoices}
                placeholder={translate(locale, 'xwhmAccounts.createAccount.selectPlan')}
              />
            )}
          </Field>

          {selectedPlan && (
            <div className="rounded-control border border-line bg-subtle p-4 grid grid-cols-2 sm:grid-cols-4 gap-4 text-[13px] leading-[20px]">
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.common.disk')}</div>
                <div className="font-semibold text-text tabular-nums"><Bdi>{formatMibLimit(selectedPlan.resources.diskMb, locale)}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.createAccount.bandwidth')}</div>
                <div className="font-semibold text-text tabular-nums"><Bdi>{formatMibLimit(selectedPlan.resources.bandwidthMbMonth, locale)}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.createAccount.memory')}</div>
                <div className="font-semibold text-text tabular-nums"><Bdi>{formatMibLimit(selectedPlan.resources.memoryMb, locale)}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.common.mailboxes')}</div>
                <div className="font-semibold text-text tabular-nums">{formatLimitValue(selectedPlan.caps.mailboxes, locale)}</div>
              </div>
            </div>
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field
              label={translate(locale, 'xwhmAccounts.createAccount.ipv4Assignment')}
              hint={ipAllocation?.defaultSharedIpv4 ? translate(locale, 'xwhmAccounts.createAccount.sharedAddress', { address: ipAllocation.defaultSharedIpv4.address }) : undefined}
            >
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={ipMode}
                  onValueChange={v => setIpMode(v as 'shared' | 'dedicated:auto')}
                  options={[
                    { value: 'shared', label: translate(locale, 'xwhmAccounts.createAccount.defaultSharedIpv4') },
                    {
                      value: 'dedicated:auto',
                      label: translate(locale, 'xwhmAccounts.createAccount.dedicatedIpv4Auto'),
                      disabled: !ipAllocation?.dedicated.entitled || ipAllocation.dedicated.count === 0,
                    },
                  ]}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.createAccount.ipv6AddressOptional')}>
              {({ id }) => (
                <Input
                  id={id}
                  technicalLtr
                  value={ipv6}
                  onChange={e => setIpv6(e.target.value)}
                  placeholder="2001:db8::10"
                />
              )}
            </Field>
          </div>
          {ipAllocationError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={ipAllocationError.message}
              unknownOutcome={ipAllocationError.unknownOutcome}
              onRetry={() => void reloadAllocation()}
            />
          )}
        </div>
      ),
    },
    {
      id: 'dns-mail',
      title: translate(locale, 'xwhmAccounts.createAccount.dnsMailSecurity'),
      description: translate(locale, 'xwhmAccounts.createAccount.configureShellConfinementInitialMail'),
      content: (
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmAccounts.common.shellAccessLabel')}>
            {({ id }) => (
              <Select
                id={id}
                value={shell}
                onValueChange={v => setShell(v as 'jailed' | 'none')}
                options={[
                  { value: 'jailed', label: translate(locale, 'xwhmAccounts.common.jailedShell') },
                  { value: 'none', label: translate(locale, 'xwhmAccounts.common.disabled') },
                ]}
              />
            )}
          </Field>
          <div className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
            <Switch
              checked={enableSpf}
              onCheckedChange={(checked) => {
                setEnableSpf(checked)
                if (!checked) setEnableDmarc(false)
              }}
              label={translate(locale, 'xwhmAccounts.createAccount.enableSpfRecord')}
              description={translate(locale, 'xwhmAccounts.createAccount.publishesTxtSpfPolicyAccount')}
            />
            <Switch
              checked={enableDkim}
              onCheckedChange={(checked) => {
                setEnableDkim(checked)
                if (!checked) setEnableDmarc(false)
              }}
              label={translate(locale, 'xwhmAccounts.createAccount.enableDkimSigning')}
              description={translate(locale, 'xwhmAccounts.createAccount.provisionsDkimKeypairPublicSelector')}
            />
            <Switch
              checked={enableDmarc}
              onCheckedChange={setEnableDmarc}
              disabled={!enableSpf || !enableDkim}
              label={translate(locale, 'xwhmAccounts.createAccount.enableDmarcRecord')}
              description={translate(locale, 'xwhmAccounts.createAccount.requiresBothSpfDkimEnabled')}
            />
          </div>
        </div>
      ),
    },
    {
      id: 'review',
      title: translate(locale, 'xwhmAccounts.createAccount.dryrunProvision'),
      description: translate(locale, 'xwhmAccounts.createAccount.reviewPlannedHostOperationsBefore'),
      content: (
        <div className="space-y-4">
          {stepError && <ErrorState message={stepError} />}
          {outcomeUnknown ? (
            <Button onClick={() => navigate('/whm/accounts')}>{translate(locale, 'xwhmAccounts.createAccount.viewAccounts')}</Button>
          ) : !ready && (
            <Button onClick={refresh}>{translate(locale, 'xwhmAccounts.createAccount.refreshReview')}</Button>
          )}
          {preflight?.capacity.status === 'exceeds' && (
            <ErrorState message={preflight.capacity.reason ?? translate(locale, 'xwhmAccounts.createAccount.resellerCapacityExceeded')} />
          )}
          {preflight?.preview && (
            <div className="rounded-control border border-line bg-subtle p-4 grid grid-cols-1 sm:grid-cols-3 gap-3 text-[13px] leading-[20px]">
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.createAccount.homePath')}</div>
                <Bdi className="font-mono text-text">{preflight.preview.home ?? '—'}</Bdi>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.createAccount.dnsZone')}</div>
                <Bdi className="font-mono text-text">{preflight.preview.dnsZone ?? '—'}</Bdi>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmAccounts.createAccount.mailDomain')}</div>
                <Bdi className="font-mono text-text">{preflight.preview.mailDomain ?? '—'}</Bdi>
              </div>
            </div>
          )}
        </div>
      ),
    },
  ], [
    locale,
    t,
    stepError,
    outcomeUnknown, ready, refresh, navigate,
    username,
    primaryDomain,
    contactEmail,
    password,
    forcePasswordChange,
    ownerId,
    isRoot,
    resellers,
    preflight,
    planId,
    plans,
    selectedPlan,
    ipMode,
    ipv6,
    ipAllocation,
    ipAllocationError,
    reloadAllocation,
    shell,
    enableSpf,
    enableDkim,
    enableDmarc,
  ])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
      />

      {loadError && <ErrorState message={loadError} onRetry={reloadChoices} />}

      {created ? (
        <Card>
          <div className="flex items-start gap-3">
            {created.gaps.length > 0
              ? <AlertTriangle className="size-6 text-warn shrink-0 mt-0.5" aria-hidden="true" />
              : <CheckCircle2 className="size-6 text-ok shrink-0 mt-0.5" aria-hidden="true" />}
            <div className="space-y-3">
              <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                {translate(locale, 'xwhmAccounts.createAccount.accountProvisioned')}
              </h2>
              <p className="text-[14px] leading-[22px] text-text-2">
                <Bdi>{created.username}</Bdi> — <Bdi>{primaryDomain.toLowerCase()}</Bdi>
              </p>
              {created.gaps.map(gap => <p key={gap} className="text-[14px] leading-[22px] text-warn">{gap}</p>)}
              <div className="flex flex-wrap items-center gap-2">
                <Button variant="primary" onClick={() => navigate('/whm/accounts')}>
                  {translate(locale, 'xwhmAccounts.createAccount.viewAccounts')}
                </Button>
                <Button
                  variant="secondary"
                  onClick={() => {
                    setCreated(null)
                    setOutcomeUnknown(false)
                    setUsername('')
                    setPrimaryDomain('')
                    setContactEmail('')
                    setPassword('')
                  }}
                >
                  {translate(locale, 'xwhmAccounts.createAccount.createAnotherAccount')}
                </Button>
              </div>
            </div>
          </div>
        </Card>
      ) : (
        <Wizard
          steps={steps}
          summaryItems={summaryItems}
          preflightKey={preflightKey}
          submitDisabled={!ready}
          onPreflight={runPreflight}
          dryRunPlan={dryRunPlan}
          submitLabel={translate(locale, 'xwhmAccounts.common.createAccount')}
          onSubmit={handleSubmit}
          submitting={submitting}
        />
      )}
    </div>
  )
}
