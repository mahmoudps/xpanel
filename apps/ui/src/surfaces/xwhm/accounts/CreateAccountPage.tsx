import { CheckCircle2, KeyRound } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useNavigate } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  ErrorState,
  Field,
  Input,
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
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  generateStrongPassword,
  type PlanRecord,
  type ResellerRecord,
  type WorkspacePageProps,
} from './shared.tsx'

interface PreflightResult {
  readonly checkedAt: string
  readonly username: { readonly status: 'empty' | 'available' | 'invalid' | 'taken'; readonly value: string; readonly reason: string | null }
  readonly primaryDomain: { readonly status: 'empty' | 'available' | 'invalid' | 'taken'; readonly value: string; readonly reason: string | null }
  readonly capacity: {
    readonly status: 'fits' | 'exceeds' | 'unavailable'
    readonly ownerUsername: string | null
    readonly accountsAfter: number | null
    readonly assignedDiskMbAfter: number | 'unlimited' | null
    readonly limitsSummary: string
    readonly reason: string | null
  }
  readonly preview: {
    readonly linuxUser: string | null
    readonly home: string | null
    readonly apacheVhost: string | null
    readonly nginxServer: string | null
    readonly phpPool: string | null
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
  readonly operation?: { readonly id?: string; readonly status: string; readonly progress?: number }
  readonly result?: { readonly account?: { readonly id: string; readonly username: string; readonly primaryDomain: string } }
  readonly problem?: { readonly detail?: string }
  readonly status?: string
}

export function provisioningState(reply: AccountCreateReply, username: string, domain: string, expectedId?: string) {
  const operation = reply?.operation
  if (expectedId && operation?.id !== expectedId) return 'unknown'
  if (reply?.problem || ['failed', 'interrupted', 'cancelled'].includes(operation?.status ?? reply?.status ?? '')) return 'failed'
  if (operation && (operation.status === 'running' || operation.status === 'queued')) {
    return operation.id ? operation.status : 'unknown'
  }
  if ((operation && operation.status !== 'succeeded') || reply?.status === 'accepted') return 'unknown'
  const account = reply?.result?.account ?? reply?.account
  if (account) {
    return account.id && account.username === username && account.primaryDomain === domain ? 'succeeded' : 'unknown'
  }
  return expectedId && operation?.status === 'succeeded' ? 'succeeded' : 'unknown'
}

export default function CreateAccountPage({ surface, section, page }: WorkspacePageProps) {
  const navigate = useNavigate()
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const { data: choices, error: choicesError } = useLiveResource(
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
  const polling = useRef<AbortController | null>(null)
  useEffect(() => () => polling.current?.abort(), [])
  const [stepError, setStepError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [createdUsername, setCreatedUsername] = useState<string | null>(null)
  const [jobProgress, setJobProgress] = useState<{
    readonly status: 'running' | 'succeeded' | 'failed' | 'warning'
    readonly message: string
    readonly percent?: number
  } | null>(null)

  // Preselect the first visible plan once the choices arrive; the user's own pick is never replaced.
  useEffect(() => {
    const first = choices?.plans[0]
    if (first && !planId) {
      setPlanId(first.id)
      setShell(first.shell)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [choices])

  const { data: allocation } = useLiveResource(
    async (signal) => {
      if (!planId) return null
      const params = new URLSearchParams({ view: 'allocation', planId })
      if (isRoot && ownerId) params.set('ownerId', ownerId)
      const result = await apiGet<IpAllocationResponse>(`/api/ips?${params.toString()}`, { signal }).catch(() => null)
      return { result, planId, ownerId, isRoot }
    },
    { deps: [planId, ownerId, isRoot] },
  )
  const ipAllocation = allocation?.planId === planId && allocation.ownerId === ownerId && allocation.isRoot === isRoot
    ? allocation.result : null

  useEffect(() => {
    if (ipAllocation && !ipAllocation.dedicated.entitled && ipMode !== 'shared') setIpMode('shared')
  }, [ipAllocation, ipMode])

  const selectedPlan = useMemo(() => plans.find(p => p.id === planId) ?? null, [plans, planId])

  const ready = Boolean(preflight?.username.status === 'available' && preflight.primaryDomain.status === 'available'
    && preflight.capacity.status !== 'exceeds' && selectedPlan && jobProgress?.status !== 'warning')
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
      issues.push(result.username.reason ?? bi(locale, 'Username unavailable', 'اسم المستخدم غير متاح'))
    }
    if (result.primaryDomain.status === 'invalid' || result.primaryDomain.status === 'taken') {
      issues.push(result.primaryDomain.reason ?? bi(locale, 'Domain unavailable', 'النطاق غير متاح'))
    }
    if (result.capacity.status === 'exceeds') {
      issues.push(result.capacity.reason ?? bi(locale, 'Owner capacity exceeded', 'تم تجاوز سعة المالك'))
    }
    if (result.username.status === 'empty' || result.primaryDomain.status === 'empty') {
      return { ok: false, message: bi(locale, 'Enter a username and domain.', 'أدخل اسم المستخدم والنطاق.') }
    }
    return issues.length > 0
      ? { ok: false, message: issues[0]! }
      : { ok: true, message: t('wizard.preflightPassed') }
  }, [username, primaryDomain, planId, isRoot, ownerId, locale, t, publish])

  const dryRunPlan = useMemo<string[]>(() => {
    const lines: string[] = []
    const user = preflight?.preview.linuxUser ?? (username.trim().toLowerCase() || '—')
    const domain = preflight?.preview.dnsZone ?? (primaryDomain.trim().toLowerCase() || '—')
    lines.push(bi(locale, `Create Linux account "${user}" with home /home/${user}`, `إنشاء حساب النظام "${user}" والمسار ‎/home/${user}`))
    lines.push(bi(locale, `Bind primary domain ${domain} (Apache/Nginx + PHP-FPM pool)`, `ربط النطاق الرئيسي ${domain} (خادم الويب وبيئة PHP-FPM)`))
    if (selectedPlan) {
      lines.push(bi(
        locale,
        `Apply plan "${selectedPlan.name}" (${formatMibLimit(selectedPlan.resources.diskMb, locale)} disk, ${formatMibLimit(selectedPlan.resources.bandwidthMbMonth, locale)} bandwidth)`,
        `تطبيق الخطة "${selectedPlan.name}" (${formatMibLimit(selectedPlan.resources.diskMb, locale)} قرص، ${formatMibLimit(selectedPlan.resources.bandwidthMbMonth, locale)} نطاق ترددي)`,
      ))
    }
    lines.push(bi(
      locale,
      `IPv4: ${ipMode === 'shared' ? ipAllocation?.defaultSharedIpv4?.address ?? 'Shared' : 'Dedicated (auto)'}`,
      `عنوان IPv4: ${ipMode === 'shared' ? ipAllocation?.defaultSharedIpv4?.address ?? 'مشترك' : 'مخصص تلقائيًا'}`,
    ))
    lines.push(bi(
      locale,
      `DNS mail records: SPF ${enableSpf ? 'On' : 'Off'}, DKIM ${enableDkim ? 'On' : 'Off'}, DMARC ${enableDmarc ? 'On' : 'Off'}`,
      `سجلات البريد في DNS: SPF ${enableSpf ? 'مفعّل' : 'معطّل'}، DKIM ${enableDkim ? 'مفعّل' : 'معطّل'}، DMARC ${enableDmarc ? 'مفعّل' : 'معطّل'}`,
    ))
    return lines
  }, [preflight, username, primaryDomain, selectedPlan, ipMode, ipAllocation, enableSpf, enableDkim, enableDmarc, locale])

  const summaryItems = useMemo<WizardSummaryEntry[]>(() => [
    { label: bi(locale, 'Username', 'اسم المستخدم'), value: username ? <Bdi>{username.toLowerCase()}</Bdi> : '—' },
    { label: bi(locale, 'Primary domain', 'النطاق الرئيسي'), value: primaryDomain ? <Bdi>{primaryDomain.toLowerCase()}</Bdi> : '—' },
    {
      label: bi(locale, 'Owner', 'المالك'),
      value: isRoot
        ? <Bdi>{ownerId ? (resellers.find(r => r.id === ownerId)?.username ?? ownerId) : 'root'}</Bdi>
        : <Bdi>{principal?.username ?? '—'}</Bdi>,
    },
    { label: bi(locale, 'Hosting plan', 'خطة الاستضافة'), value: selectedPlan?.name ?? '—' },
    { label: bi(locale, 'Shell access', 'صلاحية الصدفة'), value: shell === 'jailed' ? bi(locale, 'Jailed', 'معزولة') : t('common.disabled') },
    {
      label: bi(locale, 'Capacity check', 'فحص السعة'),
      value: preflight ? (
        <StatusBadge
          tone={preflight.capacity.status === 'exceeds' ? 'bad' : 'neutral'}
          label={preflight.capacity.status === 'exceeds' ? bi(locale, 'Exceeds', 'متجاوز')
            : preflight.capacity.accountsAfter === null ? bi(locale, 'Not measured', 'لم تُقَس')
              : preflight.capacity.status === 'fits' ? bi(locale, 'Fits', 'متاح') : t('common.unavailable')}
        />
      ) : '—',
    },
  ], [locale, username, primaryDomain, isRoot, ownerId, resellers, principal, selectedPlan, shell, preflight, t])

  const handleSubmit = async () => {
    if (submitting || !ready) return
    polling.current = new AbortController()
    const { signal } = polling.current
    setStepError(null)
    setSubmitting(true)
    setJobProgress({
      status: 'running',
      message: bi(locale, 'Preparing account provisioning...', 'جارٍ تحضير إنشاء الحساب...'),
    })

    let awaitingOutcome = false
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
      const expectedDomain = primaryDomain.trim().toLowerCase()
      let current = reply
      let status = provisioningState(current, expectedUser, expectedDomain)
      const id = reply?.operation?.id
      for (let attempt = 0; id && (status === 'queued' || status === 'running') && attempt < 45; attempt++) {
        signal.throwIfAborted()
        awaitingOutcome = true
        setJobProgress({
          status: 'running',
          message: status === 'queued'
            ? bi(locale, 'Account creation queued.', 'طلب إنشاء الحساب في قائمة الانتظار.')
            : bi(locale, 'Provisioning on host…', 'جارٍ التجهيز على الخادم…'),
          percent: current.operation?.progress,
        })
        await new Promise(resolve => setTimeout(resolve, 1000))
        signal.throwIfAborted()
        current = await apiGet<AccountCreateReply>(`/api/accounts/operations/${encodeURIComponent(id)}`, { signal })
        status = provisioningState(current, expectedUser, expectedDomain, id)
      }
      signal.throwIfAborted()
      if (status === 'failed') {
        awaitingOutcome = false
        throw new Error(current.problem?.detail ?? bi(locale, 'Account provisioning did not complete.', 'لم يكتمل إنشاء الحساب.'))
      }
      if (status !== 'succeeded') {
        const message = status === 'unknown' ? t('states.unknownOutcomeBody')
          : bi(locale, 'Check the pending operation in Jobs before retrying.', 'تحقق من العملية المعلّقة في المهام قبل إعادة المحاولة.')
        throw new ApiError(200, message, { verificationRequired: true })
      }
      setCreatedUsername(expectedUser)
      pushToast({ title: bi(locale, 'Account created', 'تم إنشاء الحساب'), description: expectedUser, tone: 'ok' })
    } catch (err) {
      if (signal.aborted) return
      const info = extractErrorMessage(err, locale)
      const uncertain = awaitingOutcome || info.unknownOutcome || (err instanceof ApiError && err.stateChanged)
      setJobProgress({ status: uncertain ? 'warning' : 'failed', message: info.message })
      pushToast({
        title: uncertain ? t('states.unknownOutcomeTitle') : bi(locale, 'Account creation failed', 'تعذر إنشاء الحساب'),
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
      title: bi(locale, 'Domain & owner', 'النطاق والمالك'),
      description: bi(locale, 'Assign username, primary domain, credentials, and account owner.', 'حدد اسم المستخدم والنطاق الرئيسي وبيانات الدخول ومالك الحساب.'),
      validate: () => {
        if (!/^[a-z][a-z0-9]{0,15}$/.test(username.trim().toLowerCase())) {
          setStepError(bi(locale, 'Username must be 1 to 16 lowercase ASCII letters/digits starting with a letter.', 'يجب أن يتكون اسم المستخدم من 1 إلى 16 حرفًا أو رقمًا إنجليزيًا صغيرًا ويبدأ بحرف.'))
          return false
        }
        if (!primaryDomain.trim() || !primaryDomain.includes('.')) {
          setStepError(bi(locale, 'Enter a valid fully-qualified primary domain.', 'أدخل نطاقًا رئيسيًا صالحًا.'))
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
              label={bi(locale, 'Username', 'اسم المستخدم')}
              required
              hint={preflight?.username.reason ?? bi(locale, '1-16 lowercase letters and digits.', '1 إلى 16 حرفًا صغيرًا وأرقامًا.')}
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
              label={bi(locale, 'Primary domain', 'النطاق الرئيسي')}
              required
              hint={preflight?.primaryDomain.reason ?? bi(locale, 'DNS zone and mail domain will be created.', 'سيتم إنشاء منطقة DNS ونطاق بريد لهذا النطاق.')}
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
            <Field label={bi(locale, 'Contact email', 'البريد الإلكتروني للتواصل')}>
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
              <Field label={bi(locale, 'Owner', 'المالك')}>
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
          <Field label={t('auth.passwordLabel')} required hint={t('auth.passwordMinLength')}>
            {({ id, describedBy }) => (
              <div className="flex flex-wrap items-center gap-2">
                <div className="flex-1 min-w-[200px]">
                  <Input
                    id={id}
                    type="password"
                    allowPasswordToggle
                    autoComplete="new-password"
                    aria-describedby={describedBy}
                    value={password}
                    onChange={e => setPassword(e.target.value)}
                  />
                </div>
                <Button
                  variant="secondary"
                  leadingIcon={<KeyRound className="size-4" />}
                  onClick={() => setPassword(generateStrongPassword())}
                >
                  {bi(locale, 'Generate', 'توليد')}
                </Button>
              </div>
            )}
          </Field>
          <Switch
            checked={forcePasswordChange}
            onCheckedChange={setForcePasswordChange}
            label={bi(locale, 'Require password change on first sign-in', 'إلزام تغيير كلمة المرور عند أول تسجيل دخول')}
          />
        </div>
      ),
    },
    {
      id: 'plan',
      title: bi(locale, 'Plan & resources', 'الخطة والموارد'),
      description: bi(locale, 'Choose the hosting package and IP address assignment.', 'اختر حزمة الاستضافة وتعيين عنوان IP.'),
      validate: () => {
        if (!planId) {
          setStepError(bi(locale, 'Select a hosting plan.', 'اختر خطة استضافة.'))
          return false
        }
        setStepError(null)
        return true
      },
      content: (
        <div className="ds-form">
          {stepError && <ErrorState message={stepError} />}
          <Field label={bi(locale, 'Hosting plan', 'خطة الاستضافة')} required>
            {({ id }) => (
              <Select
                id={id}
                value={planId}
                onValueChange={(nextId) => {
                  setPlanId(nextId)
                  const p = plans.find(item => item.id === nextId)
                  if (p) setShell(p.shell)
                }}
                options={plans.map(p => ({ value: p.id, label: p.name }))}
                placeholder={bi(locale, 'Select plan', 'اختر الخطة')}
              />
            )}
          </Field>

          {selectedPlan && (
            <div className="rounded-control border border-line bg-subtle p-4 grid grid-cols-2 sm:grid-cols-4 gap-4 text-[13px] leading-[20px]">
              <div>
                <div className="text-muted">{bi(locale, 'Disk', 'القرص')}</div>
                <div className="font-semibold text-text tabular-nums">{formatMibLimit(selectedPlan.resources.diskMb, locale)}</div>
              </div>
              <div>
                <div className="text-muted">{bi(locale, 'Bandwidth', 'النطاق الترددي')}</div>
                <div className="font-semibold text-text tabular-nums">{formatMibLimit(selectedPlan.resources.bandwidthMbMonth, locale)}</div>
              </div>
              <div>
                <div className="text-muted">{bi(locale, 'Memory', 'الذاكرة')}</div>
                <div className="font-semibold text-text tabular-nums">{formatMibLimit(selectedPlan.resources.memoryMb, locale)}</div>
              </div>
              <div>
                <div className="text-muted">{bi(locale, 'Mailboxes', 'صناديق البريد')}</div>
                <div className="font-semibold text-text tabular-nums">{formatLimitValue(selectedPlan.caps.mailboxes, locale)}</div>
              </div>
            </div>
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field
              label={bi(locale, 'IPv4 assignment', 'تعيين IPv4')}
              hint={ipAllocation?.defaultSharedIpv4 ? bi(locale, `Shared: ${ipAllocation.defaultSharedIpv4.address}`, `المشترك: ${ipAllocation.defaultSharedIpv4.address}`) : undefined}
            >
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={ipMode}
                  onValueChange={v => setIpMode(v as 'shared' | 'dedicated:auto')}
                  options={[
                    { value: 'shared', label: bi(locale, 'Default shared IPv4', 'عنوان IPv4 المشترك الافتراضي') },
                    {
                      value: 'dedicated:auto',
                      label: bi(locale, 'Dedicated IPv4 (auto)', 'عنوان IPv4 مخصص (تلقائي)'),
                      disabled: !ipAllocation?.dedicated.entitled || ipAllocation.dedicated.count === 0,
                    },
                  ]}
                />
              )}
            </Field>
            <Field label={bi(locale, 'IPv6 address (optional)', 'عنوان IPv6 (اختياري)')}>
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
        </div>
      ),
    },
    {
      id: 'dns-mail',
      title: bi(locale, 'DNS, mail & security', 'DNS والبريد والأمان'),
      description: bi(locale, 'Configure shell confinement and initial mail authentication DNS records.', 'اضبط عزل الصدفة وسجلات توثيق البريد الأولية في DNS.'),
      content: (
        <div className="ds-form">
          <Field label={bi(locale, 'Shell access', 'صلاحية الصدفة (Shell)')}>
            {({ id }) => (
              <Select
                id={id}
                value={shell}
                onValueChange={v => setShell(v as 'jailed' | 'none')}
                options={[
                  { value: 'jailed', label: bi(locale, 'Jailed shell', 'صدفة معزولة (Jailed)') },
                  { value: 'none', label: bi(locale, 'Disabled', 'معطّلة') },
                ]}
              />
            )}
          </Field>
          <Switch
            checked={enableSpf}
            onCheckedChange={(checked) => {
              setEnableSpf(checked)
              if (!checked) setEnableDmarc(false)
            }}
            label={bi(locale, 'Enable SPF record', 'تفعيل سجل SPF')}
            description={bi(locale, 'Publishes TXT SPF policy in the account DNS zone.', 'ينشر سجل SPF النصي في منطقة DNS للحساب.')}
          />
          <Switch
            checked={enableDkim}
            onCheckedChange={(checked) => {
              setEnableDkim(checked)
              if (!checked) setEnableDmarc(false)
            }}
            label={bi(locale, 'Enable DKIM signing', 'تفعيل توقيع DKIM')}
            description={bi(locale, 'Provisions a DKIM keypair and public selector record.', 'يجهّز زوج مفاتيح DKIM وسجل المحدد العام.')}
          />
          <Switch
            checked={enableDmarc}
            onCheckedChange={setEnableDmarc}
            disabled={!enableSpf || !enableDkim}
            label={bi(locale, 'Enable DMARC record', 'تفعيل سجل DMARC')}
            description={bi(locale, 'Requires both SPF and DKIM enabled.', 'يتطلب تفعيل كل من SPF وDKIM.')}
          />
        </div>
      ),
    },
    {
      id: 'review',
      title: bi(locale, 'Dry-run & provision', 'المعاينة والتجهيز'),
      description: bi(locale, 'Review the planned host operations before provisioning.', 'راجع العمليات المخططة على الخادم قبل التنفيذ.'),
      content: (
        <div className="space-y-4">
          {stepError && <ErrorState message={stepError} />}
          {jobProgress?.status === 'warning' ? (
            <Button onClick={() => navigate('/whm/accounts')}>{bi(locale, 'View accounts', 'عرض الحسابات')}</Button>
          ) : !ready && (
            <Button onClick={refresh}>{bi(locale, 'Refresh review', 'تحديث المراجعة')}</Button>
          )}
          {preflight?.capacity.status === 'exceeds' && (
            <ErrorState message={preflight.capacity.reason ?? bi(locale, 'Reseller capacity exceeded.', 'تم تجاوز سعة الموزع.')} />
          )}
          {preflight?.preview && (
            <div className="rounded-control border border-line bg-subtle p-4 grid grid-cols-1 sm:grid-cols-2 gap-3 text-[13px] leading-[20px]">
              <div>
                <span className="text-muted">{bi(locale, 'Home path', 'مسار المنزل')}: </span>
                <Bdi className="font-mono text-text">{preflight.preview.home ?? '—'}</Bdi>
              </div>
              <div>
                <span className="text-muted">{bi(locale, 'PHP-FPM pool', 'تجمع PHP-FPM')}: </span>
                <Bdi className="font-mono text-text">{preflight.preview.phpPool ?? '—'}</Bdi>
              </div>
              <div>
                <span className="text-muted">{bi(locale, 'DNS zone', 'منطقة DNS')}: </span>
                <Bdi className="font-mono text-text">{preflight.preview.dnsZone ?? '—'}</Bdi>
              </div>
              <div>
                <span className="text-muted">{bi(locale, 'Mail domain', 'نطاق البريد')}: </span>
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
    jobProgress, ready, refresh, navigate,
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

      {loadError && <ErrorState message={loadError} />}

      {createdUsername ? (
        <Card>
          <div className="flex items-start gap-3">
            <CheckCircle2 className="size-6 text-ok shrink-0 mt-0.5" aria-hidden="true" />
            <div className="space-y-3">
              <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                {bi(locale, 'Account provisioned', 'تم إنشاء الحساب بنجاح')}
              </h2>
              <p className="text-[14px] leading-[22px] text-text-2">
                <Bdi>{createdUsername}</Bdi> — <Bdi>{primaryDomain.toLowerCase()}</Bdi>
              </p>
              <div className="flex flex-wrap items-center gap-2">
                <Button variant="primary" onClick={() => navigate('/whm/accounts')}>
                  {bi(locale, 'View accounts', 'عرض الحسابات')}
                </Button>
                <Button
                  variant="secondary"
                  onClick={() => {
                    setCreatedUsername(null)
                    setJobProgress(null)
                    setUsername('')
                    setPrimaryDomain('')
                    setContactEmail('')
                    setPassword('')
                  }}
                >
                  {bi(locale, 'Create another account', 'إنشاء حساب آخر')}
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
          jobProgress={jobProgress}
          submitLabel={bi(locale, 'Create account', 'إنشاء حساب')}
          onSubmit={handleSubmit}
          submitting={submitting}
        />
      )}
    </div>
  )
}
