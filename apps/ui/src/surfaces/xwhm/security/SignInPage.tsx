import { useCallback, useMemo, useState } from 'react'
import { Plus, RefreshCw, Save, ShieldCheck, Trash2, Unlock } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Dialog,
  ErrorState,
  Drawer,
  Field,
  Input,
  LiveFormNotice,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface FailureLimit {
  readonly attempts: number
  readonly windowMin: number
  readonly durationMin: number
}

interface SignInPolicy {
  readonly lockout: {
    readonly username: FailureLimit
    readonly ip: FailureLimit
    readonly ipAllow: readonly string[]
    readonly ipDeny: readonly string[]
  }
  readonly passwordStrength: {
    readonly default: number
    readonly perService: {
      readonly panel: number | null
      readonly mail: number | null
      readonly ftp: number | null
      readonly database: number | null
      readonly webdisk: number | null
      readonly directory: number | null
    }
  }
  readonly session: {
    readonly idleMin: number
    readonly absoluteHours: number
  }
}

interface SignInPolicyView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly policy: SignInPolicy | null
  readonly revision: string
  readonly client: { readonly address: string | null }
}

interface LockoutEntry {
  readonly id: string
  readonly username: string | null
  readonly ip: string | null
  readonly failures: number
  readonly lockedUntil: string
  readonly createdAt: string
}

interface LockoutsResponse {
  readonly at: string
  readonly truncated: boolean
  readonly lockouts: readonly LockoutEntry[]
}

interface OidcProviderView {
  readonly id: string
  readonly label: string
  readonly issuer: string
  readonly clientId: string
  readonly entryPoints: { readonly xpanel: boolean; readonly xwhm: boolean }
}

interface ExternalIdentityView {
  readonly id: string
  readonly principal: string | null
  readonly providerId: string
  readonly label: string
  readonly lastUsedAt: string | null
}

interface ExternalAuthResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly providers: readonly OidcProviderView[]
  readonly redirectUris: { readonly xpanel: string | null; readonly xwhm: string | null }
  readonly identities: readonly ExternalIdentityView[]
}

interface SecurityQuestionsServerView {
  readonly revision: string
  readonly policy: { readonly verifiedIpSignIn: boolean } | null
}

export function SignInPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { me, refreshSession } = useAuth()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'policy' | 'lockouts' | 'oidc'>('policy')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [siR, lockR, oidcR, sqR] = await Promise.allSettled([
      apiGet<SignInPolicyView>('/api/server/sec/sign-in', { signal }),
      apiGet<LockoutsResponse>('/api/server/sec/sign-in/lockouts', { signal }),
      apiGet<ExternalAuthResponse>('/api/server/sec/external-auth', { signal }),
      apiGet<SecurityQuestionsServerView>('/api/server/sec/security-questions', { signal }),
    ])
    if (siR.status === 'rejected') throw siR.reason
    return {
      signInView: siR.value,
      lockouts: lockR.status === 'fulfilled' ? lockR.value : null,
      lockoutsError: lockR.status === 'rejected' ? (lockR.reason as unknown) : null,
      oidcResp: oidcR.status === 'fulfilled' ? oidcR.value : null,
      oidcError: oidcR.status === 'rejected' ? (oidcR.reason as unknown) : null,
      questionsResp: sqR.status === 'fulfilled' ? sqR.value : null,
    }
  })
  const signInView = data?.signInView ?? null
  const lockouts = data?.lockouts ?? null
  const oidcResp = data?.oidcResp ?? null
  const questionsResp = data?.questionsResp ?? null

  // Policy form
  const savedPolicy = useMemo(() => {
    if (!signInView) return null
    const p = signInView.policy
    return {
      userAttempts: p ? String(p.lockout.username.attempts) : '5',
      userWindow: p ? String(p.lockout.username.windowMin) : '15',
      userDuration: p ? String(p.lockout.username.durationMin) : '15',
      ipAttempts: p ? String(p.lockout.ip.attempts) : '25',
      ipWindow: p ? String(p.lockout.ip.windowMin) : '15',
      ipDuration: p ? String(p.lockout.ip.durationMin) : '15',
      ipAllowText: p ? joinLineList(p.lockout.ipAllow) : '',
      ipDenyText: p ? joinLineList(p.lockout.ipDeny) : '',
      defaultStrength: p ? String(p.passwordStrength.default) : '0',
      idleMin: p ? String(p.session.idleMin) : '30',
      absoluteHours: p ? String(p.session.absoluteHours) : '24',
      revision: signInView.revision,
    }
  }, [signInView])
  const policyForm = useLiveForm(savedPolicy, {
    userAttempts: '5',
    userWindow: '15',
    userDuration: '15',
    ipAttempts: '5',
    ipWindow: '15',
    ipDuration: '15',
    ipAllowText: '',
    ipDenyText: '',
    defaultStrength: '0',
    idleMin: '30',
    absoluteHours: '24',
    revision: '',
  })
  const {
    userAttempts,
    userWindow,
    userDuration,
    ipAttempts,
    ipWindow,
    ipDuration,
    ipAllowText,
    ipDenyText,
    defaultStrength,
    idleMin,
    absoluteHours,
  } = policyForm.values
  const setUserAttempts = (value: string) => policyForm.set('userAttempts', value)
  const setUserWindow = (value: string) => policyForm.set('userWindow', value)
  const setUserDuration = (value: string) => policyForm.set('userDuration', value)
  const setIpAttempts = (value: string) => policyForm.set('ipAttempts', value)
  const setIpWindow = (value: string) => policyForm.set('ipWindow', value)
  const setIpDuration = (value: string) => policyForm.set('ipDuration', value)
  const setIpAllowText = (value: string) => policyForm.set('ipAllowText', value)
  const setIpDenyText = (value: string) => policyForm.set('ipDenyText', value)
  const setDefaultStrength = (value: string) => policyForm.set('defaultStrength', value)
  const setIdleMin = (value: string) => policyForm.set('idleMin', value)
  const setAbsoluteHours = (value: string) => policyForm.set('absoluteHours', value)

  // Saved separately from the sign-in policy, so each save marks only what the server accepted.
  const savedQuestions = useMemo(
    () =>
      questionsResp
        ? { verifiedIpSignIn: questionsResp.policy?.verifiedIpSignIn ?? false, revision: questionsResp.revision }
        : null,
    [questionsResp],
  )
  const questionsForm = useLiveForm(savedQuestions, { verifiedIpSignIn: false, revision: '' })
  const { verifiedIpSignIn } = questionsForm.values
  const setVerifiedIpSignIn = (value: boolean) => questionsForm.set('verifiedIpSignIn', value)
  const policyNotice = {
    changedUnderneath: policyForm.changedUnderneath || questionsForm.changedUnderneath,
    discard: () => {
      policyForm.discard()
      questionsForm.discard()
    },
  }

  // Add OIDC provider drawer
  // The revision the add-provider drawer was opened on, so a concurrent change is refused (409)
  const [addOidcOpen, setAddOidcOpenState] = useState(false)
  const [addOidcRevision, setAddOidcRevision] = useState('')
  const setAddOidcOpen = (open: boolean) => {
    if (open) setAddOidcRevision(oidcResp?.revision ?? '')
    setAddOidcOpenState(open)
  }
  const [provId, setProvId] = useState('')
  const [provLabel, setProvLabel] = useState('')
  const [provIssuer, setProvIssuer] = useState('')
  const [provClientId, setProvClientId] = useState('')
  const [provClientSecret, setProvClientSecret] = useState('')
  const [provXwhm, setProvXwhm] = useState(true)
  const [provXpanel, setProvXpanel] = useState(true)

  const handleSavePolicy = async () => {
    if (!signInView?.policy) return
    setSaving(true)
    let policySaved = false
    try {
      const nextPolicy: SignInPolicy = {
        lockout: {
          username: {
            attempts: Number(userAttempts),
            windowMin: Number(userWindow),
            durationMin: Number(userDuration),
          },
          ip: {
            attempts: Number(ipAttempts),
            windowMin: Number(ipWindow),
            durationMin: Number(ipDuration),
          },
          ipAllow: parseLineList(ipAllowText),
          ipDeny: parseLineList(ipDenyText),
        },
        passwordStrength: {
          default: Number(defaultStrength),
          perService: signInView.policy.passwordStrength.perService,
        },
        session: {
          idleMin: Number(idleMin),
          absoluteHours: Number(absoluteHours),
        },
      }
      await apiPut<SignInPolicyView>('/api/server/sec/sign-in', {
        expectedRevision: policyForm.values.revision,
        policy: nextPolicy,
      })
      policyForm.markSaved()
      policySaved = true

      if (questionsResp && questionsResp.policy?.verifiedIpSignIn !== verifiedIpSignIn) {
        await apiPut<SecurityQuestionsServerView>('/api/server/sec/security-questions', {
          expectedRevision: questionsForm.values.revision,
          verifiedIpSignIn,
        })
        questionsForm.markSaved()
      }

      pushToast({
        tone: 'ok',
        title: text('Sign-in & session policy saved', 'تم حفظ سياسة الدخول والجلسات'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save refused', 'تم رفض الحفظ'),
        description: describeApiError(err, locale).message,
      })
      // The sign-in policy was accepted: load its new revision so a retry is not refused.
      if (policySaved) await loadData()
    } finally {
      setSaving(false)
    }
  }

  const handleUnlock = useCallback(
    async (entry: LockoutEntry) => {
      setSaving(true)
      try {
        await apiPost(
          '/api/server/sec/sign-in/unlock',
          entry.username ? { username: entry.username } : { ip: entry.ip },
        )
        pushToast({
          tone: 'ok',
          title: text('Lockout cleared', 'تم فك القفل'),
          description: entry.username ?? entry.ip ?? undefined,
        })
        await loadData()
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Unlock failed', 'فشل فك القفل'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, text, pushToast, loadData],
  )

  const [resetOpen, setResetOpen] = useState(false)
  const [resetUser, setResetUser] = useState('')
  const handleResetQuestions = async () => {
    setSaving(true)
    try {
      const { username, removed } = await apiPost<{ readonly username: string; readonly removed: number }>(
        '/api/server/sec/security-questions/reset',
        { username: resetUser },
      )
      setResetOpen(false)
      setResetUser('')
      pushToast({
        tone: 'ok',
        title: removed
          ? text('Security questions cleared', 'تم مسح أسئلة الأمان')
          : text('This user had no security questions', 'لم يكن لهذا المستخدم أسئلة أمان'),
        description: username,
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Reset failed', 'فشلت إعادة الضبط'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleAddOidcProvider = async () => {
    if (!oidcResp) return
    setSaving(true)
    try {
      const nextProviders = [
        ...oidcResp.providers.map((p) => ({
          id: p.id,
          label: p.label,
          issuer: p.issuer,
          clientId: p.clientId,
          entryPoints: p.entryPoints,
        })),
        {
          id: provId.trim(),
          label: provLabel.trim(),
          issuer: provIssuer.trim(),
          clientId: provClientId.trim(),
          clientSecret: provClientSecret,
          entryPoints: { xpanel: provXpanel, xwhm: provXwhm },
        },
      ]
      await apiPut<ExternalAuthResponse>('/api/server/sec/external-auth', {
        expectedRevision: addOidcRevision,
        providers: nextProviders,
      })
      await loadData()
      setAddOidcOpen(false)
      setProvId('')
      setProvLabel('')
      setProvIssuer('')
      setProvClientId('')
      setProvClientSecret('')
      pushToast({
        tone: 'ok',
        title: text('OIDC identity provider saved', 'تم حفظ مزود الهوية OIDC'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Provider verification failed', 'فشل التحقق من المزود'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRemoveProvider = useCallback(
    async (id: string) => {
      if (!oidcResp) return
      setSaving(true)
      try {
        await apiPut<ExternalAuthResponse>('/api/server/sec/external-auth', {
          expectedRevision: oidcResp.revision,
          providers: oidcResp.providers
            .filter((p) => p.id !== id)
            .map((p) => ({
              id: p.id,
              label: p.label,
              issuer: p.issuer,
              clientId: p.clientId,
              entryPoints: p.entryPoints,
            })),
        })
        await loadData()
        pushToast({ tone: 'ok', title: text('OIDC provider removed', 'تمت إزالة مزود OIDC') })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Remove failed', 'فشلت الإزالة'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [oidcResp, locale, text, pushToast, loadData],
  )

  const handleUnlinkIdentity = useCallback(
    async (id: string) => {
      setSaving(true)
      try {
        await apiDelete<ExternalAuthResponse>(`/api/server/sec/external-auth/links/${encodeURIComponent(id)}`)
        await loadData()
        pushToast({ tone: 'ok', title: text('External identity unlinked', 'تم فك ارتباط الهوية الخارجية') })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Unlink failed', 'فشل فك الارتباط'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, text, pushToast, loadData],
  )

  const lockoutColumns = useMemo<DataTableColumn<LockoutEntry>[]>(
    () => [
      {
        id: 'target',
        header: text('Locked user / IP', 'المستخدم / عنوان IP المقفل'),
        sortValue: (row) => row.username ?? row.ip ?? '',
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.username ?? row.ip ?? '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'failures',
        header: text('Failures', 'المحاولات الفاشلة'),
        numeric: true,
        sortValue: (row) => row.failures,
        mobileRole: 'secondary',
        cell: (row) => formatNum(row.failures),
      },
      {
        id: 'lockedUntil',
        header: text('Locked until', 'مقفل حتى'),
        sortValue: (row) => row.lockedUntil,
        mobileRole: 'metric',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.lockedUntil)}</Bdi>
          </span>
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              disabled={saving}
              leadingIcon={<Unlock className="size-3.5" aria-hidden="true" />}
              onClick={() => void handleUnlock(row)}
            >
              {text('Unlock', 'فك القفل')}
            </Button>
          </div>
        ),
      },
    ],
    [text, formatNum, formatTs, saving, handleUnlock],
  )

  const oidcColumns = useMemo<DataTableColumn<OidcProviderView>[]>(
    () => [
      {
        id: 'label',
        header: text('Provider', 'المزود'),
        sortValue: (row) => row.label,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.label}</span>
            <span className="font-mono text-[12px] text-muted">
              <Bdi>{row.issuer}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'entryPoints',
        header: text('Enabled panels', 'اللوحات المفعّلة'),
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="flex flex-wrap gap-1.5">
            {row.entryPoints.xwhm && <StatusBadge tone="info" label="xWHM" />}
            {row.entryPoints.xpanel && <StatusBadge tone="info" label="xPanel" />}
          </div>
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={text('Remove provider', 'إزالة المزود')}
              onClick={() => void handleRemoveProvider(row.id)}
            >
              <Trash2 className="size-4 text-bad" aria-hidden="true" />
            </Button>
          </div>
        ),
      },
    ],
    [text, saving, handleRemoveProvider],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        me ? (
          <StatusBadge
            tone={me.totpEnabled ? 'ok' : 'info'}
            label={
              me.totpEnabled
                ? text('2FA enrolled', 'المصادقة الثنائية مفعّلة')
                : text('MFA mode: {mode}', 'وضع المصادقة: {mode}', { mode: stateLabel(locale, me.mfaMode) })
            }
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !signInView,
        onClick: () => void handleSavePolicy(),
      }}
      secondaryActions={[
        {
          id: 'add-oidc',
          label: text('Add OIDC provider', 'إضافة مزود OIDC'),
          icon: <Plus className="size-4" aria-hidden="true" />,
          onSelect: () => setAddOidcOpen(true),
        },
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => {
            void loadData()
            void refreshSession()
          },
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'policy' | 'lockouts' | 'oidc')}
        items={[
          {
            value: 'policy',
            label: text('Password, lockout & session policy', 'سياسة كلمات المرور والقفل والجلسات'),
            content: (
              <div className="space-y-6">
                <FactGrid
                  columns={4}
                  items={[
                    {
                      id: 'mfa-mode',
                      label: text('Authenticator mode', 'وضع المصادقة الثنائية'),
                      value: stateLabel(locale, me?.mfaMode ?? 'optional'),
                      badge: {
                        tone: me?.totpEnabled ? 'ok' : 'info',
                        label: me?.totpEnabled ? text('Enrolled', 'مفعّل') : text('Optional opt-in', 'اختياري'),
                      },
                    },
                    {
                      id: 'pw-strength',
                      label: text('Minimum password score', 'الحد الأدنى لقوة كلمة المرور'),
                      value: `${formatNum(Number(defaultStrength))} / 100`,
                    },
                    {
                      id: 'session-limits',
                      label: text('Session idle / absolute', 'مهلة الخمول / الجلسة القصوى'),
                      value: `${formatNum(Number(idleMin))}m / ${formatNum(Number(absoluteHours))}h`,
                    },
                    {
                      id: 'client-ip',
                      label: text('Current session IP', 'عنوان IP للجلسة الحالية'),
                      value: signInView?.client.address ?? '—',
                      technical: true,
                    },
                  ]}
                />

                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  <Card>
                    <CardHeader
                      title={text('Brute-force lockout thresholds', 'حدود قفل محاولات الدخول الفاشلة')}
                      subtitle={text(
                        'Protect panel accounts and IP listeners against credential stuffing.',
                        'حماية حسابات اللوحة وعناوين الدخول من هجمات التخمين المتكررة.',
                      )}
                    />
                    <CardBody>
                      <div className="ds-form">
                        <LiveFormNotice form={policyNotice} />
                        <div className="grid grid-cols-3 gap-3">
                          <Field label={text('User attempts', 'محاولات المستخدم')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={userAttempts}
                                onChange={(e) => setUserAttempts(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Window (min)', 'النافذة (دقيقة)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={userWindow}
                                onChange={(e) => setUserWindow(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Lock (min)', 'القفل (دقيقة)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={userDuration}
                                onChange={(e) => setUserDuration(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>

                        <div className="grid grid-cols-3 gap-3">
                          <Field label={text('IP attempts', 'محاولات IP')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={ipAttempts}
                                onChange={(e) => setIpAttempts(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Window (min)', 'النافذة (دقيقة)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={ipWindow}
                                onChange={(e) => setIpWindow(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Lock (min)', 'القفل (دقيقة)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={ipDuration}
                                onChange={(e) => setIpDuration(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>

                        <ListTextareaField
                          label={text('Never lock (IP allowlist)', 'لا يُقفل أبدًا (قائمة سماح IP)')}
                          value={ipAllowText}
                          onChange={setIpAllowText}
                          rows={3}
                        />
                        <ListTextareaField
                          label={text('Always refuse sign-in (IP denylist)', 'رفض الدخول دائمًا (قائمة حظر IP)')}
                          value={ipDenyText}
                          onChange={setIpDenyText}
                          rows={3}
                        />
                      </div>
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader
                      title={text('Password strength & session policy', 'قوة كلمة المرور وسياسة الجلسات')}
                      subtitle={text(
                        'Enforce minimum password scores, session timeouts, and security question IP checks.',
                        'فرض الحد الأدنى لقوة كلمات المرور ومهلات الجلسات والتحقق من عناوين IP.',
                      )}
                    />
                    <CardBody>
                      <div className="ds-form">
                        <Field
                          label={text('Default minimum password strength (0-100)', 'الحد الأدنى الافتراضي لقوة كلمة المرور (0-100)')}
                          hint={text('Rounded up to multiples of 5.', 'يُقرّب لأعلى مضاعفات العدد 5.')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              min={0}
                              max={100}
                              step={5}
                              value={defaultStrength}
                              onChange={(e) => setDefaultStrength(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={text('Session idle timeout (min, max 30)', 'مهلة الخمول (دقيقة، حد أقصى 30)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                min={1}
                                max={30}
                                value={idleMin}
                                onChange={(e) => setIdleMin(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Absolute session lifetime (hours, max 24)', 'المدة القصوى للجلسة (ساعة، حد أقصى 24)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                min={1}
                                max={24}
                                value={absoluteHours}
                                onChange={(e) => setAbsoluteHours(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>
                        <Switch
                          checked={verifiedIpSignIn}
                          disabled={!questionsResp}
                          description={questionsResp ? undefined : text('This setting could not be read.', 'تعذّرت قراءة هذا الإعداد.')}
                          onCheckedChange={setVerifiedIpSignIn}
                          label={text('Require security questions on unverified IP addresses', 'طلب أسئلة الأمان عند الدخول من عنوان IP غير موثق')}
                        />
                        <div>
                          <Button variant="secondary" size="sm" disabled={saving} onClick={() => setResetOpen(true)}>
                            {text("Clear a user's security questions", 'مسح أسئلة الأمان لمستخدم')}
                          </Button>
                        </div>
                      </div>
                    </CardBody>
                    <CardFooter>
                      <Button variant="primary" loading={saving} onClick={() => void handleSavePolicy()}>
                        {text('Review & apply', 'مراجعة وتطبيق')}
                      </Button>
                    </CardFooter>
                  </Card>
                </div>
              </div>
            ),
          },
          {
            value: 'lockouts',
            label: text('Active lockouts ({count})', 'الأقفال النشطة ({count})', {
              count: formatNum(lockouts?.lockouts.length ?? 0),
            }),
            content: data?.lockoutsError ? (
              <ErrorState message={describeApiError(data.lockoutsError, locale).message} onRetry={() => void loadData()} />
            ) : (
              <DataTable
                rows={lockouts?.lockouts ?? []}
                columns={lockoutColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.username ?? row.ip ?? row.id}
                searchPlaceholder={text('Search locked accounts or IPs...', 'ابحث بالحسابات أو عناوين IP المقفلة...')}
                searchMatcher={(row, q) =>
                  (row.username?.toLowerCase().includes(q) ?? false) ||
                  (row.ip?.toLowerCase().includes(q) ?? false)
                }
                emptyTitle={text('No active sign-in lockouts', 'لا توجد أقفال دخول نشطة')}
                emptyDescription={text(
                  'Locked usernames or IP addresses appear here until unlocked or expired.',
                  'تظهر أسماء المستخدمين أو عناوين IP المقفلة هنا حتى فك القفل أو انتهاء المدة.',
                )}
              />
            ),
          },
          {
            value: 'oidc',
            label: text('OIDC external auth ({count})', 'المصادقة الخارجية OIDC ({count})', {
              count: formatNum(oidcResp?.providers.length ?? 0),
            }),
            content: data?.oidcError ? (
              <ErrorState message={describeApiError(data.oidcError, locale).message} onRetry={() => void loadData()} />
            ) : (
              <div className="space-y-6">
                <DataTable
                  rows={oidcResp?.providers ?? []}
                  columns={oidcColumns}
                  getRowId={(row) => row.id}
                  getRowLabel={(row) => row.label}
                  searchPlaceholder={text('Search OIDC providers...', 'ابحث في مزودي OIDC...')}
                  searchMatcher={(row, q) =>
                    row.label.toLowerCase().includes(q) || row.issuer.toLowerCase().includes(q)
                  }
                  toolbarExtra={
                    <Button
                      variant="primary"
                      size="sm"
                      leadingIcon={<Plus className="size-3.5" aria-hidden="true" />}
                      onClick={() => setAddOidcOpen(true)}
                    >
                      {text('Add OIDC provider', 'إضافة مزود OIDC')}
                    </Button>
                  }
                  emptyTitle={text('No OIDC identity providers configured', 'لا يوجد مزودو هوية OIDC مكونون')}
                  emptyDescription={text(
                    'Add an OpenID Connect provider so linked principals can sign in via external SSO.',
                    'أضف مزود OpenID Connect لتمكين الحسابات المرتبطة من تسجيل الدخول عبر الهوية الخارجية.',
                  )}
                />

                {oidcResp && oidcResp.identities.length > 0 && (
                  <Card>
                    <CardHeader
                      title={text('Linked external identities ({count})', 'الهويات الخارجية المرتبطة ({count})', {
                        count: formatNum(oidcResp.identities.length),
                      })}
                    />
                    <CardBody>
                      <div className="space-y-2">
                        {oidcResp.identities.map((ident) => (
                          <div
                            key={ident.id}
                            className="flex flex-wrap items-center justify-between gap-3 rounded-control border border-line bg-subtle px-4 py-2"
                          >
                            <div className="flex items-center gap-3">
                              <ShieldCheck className="size-4 text-accent" aria-hidden="true" />
                              <div>
                                <div className="text-[14px] font-semibold text-text">
                                  <Bdi>{ident.principal ?? '—'}</Bdi> → <Bdi>{ident.label}</Bdi>
                                </div>
                                <div className="text-[12px] text-muted font-mono">
                                  <Bdi>{ident.providerId}</Bdi>
                                </div>
                              </div>
                            </div>
                            <Button
                              variant="ghost"
                              size="sm"
                              disabled={saving}
                              onClick={() => void handleUnlinkIdentity(ident.id)}
                            >
                              {text('Unlink', 'فك الارتباط')}
                            </Button>
                          </div>
                        ))}
                      </div>
                    </CardBody>
                  </Card>
                )}
              </div>
            ),
          },
        ]}
      />

      <Dialog
        open={resetOpen}
        onOpenChange={setResetOpen}
        busy={saving}
        title={text("Clear a user's security questions", 'مسح أسئلة الأمان لمستخدم')}
        description={text(
          'The user signs in with the password alone and can then save new questions. Saved answers are never shown.',
          'يسجّل المستخدم الدخول بكلمة المرور وحدها ثم يمكنه حفظ أسئلة جديدة. لا تُعرض الإجابات المحفوظة أبدًا.',
        )}
        footer={
          <>
            <Button variant="secondary" disabled={saving} onClick={() => setResetOpen(false)}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="danger" loading={saving} disabled={!resetUser.trim()} onClick={() => void handleResetQuestions()}>
              {text('Clear questions', 'مسح الأسئلة')}
            </Button>
          </>
        }
      >
        <Field label={text('Username', 'اسم المستخدم')} required>
          {({ id }) => (
            <Input id={id} value={resetUser} autoComplete="off" technicalLtr required data-dialog-initial
              onChange={(e) => setResetUser(e.target.value)} />
          )}
        </Field>
      </Dialog>

      <Drawer
        open={addOidcOpen}
        onOpenChange={setAddOidcOpen}
        title={text('Add OpenID Connect provider', 'إضافة مزود OpenID Connect')}
        description={text(
          'Discovery metadata is verified live before the provider is saved.',
          'يتم التحقق من بيانات الاكتشاف حيًا قبل حفظ المزود.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOidcOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAddOidcProvider()}>
              {text('Verify & save', 'تحقق وحفظ')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {(['xpanel', 'xwhm'] as const).map(panel => (
            <Field
              key={panel}
              label={text(`Redirect address for ${panel === 'xwhm' ? 'xWHM' : 'xPanel'}`, `عنوان العودة إلى ${panel === 'xwhm' ? 'xWHM' : 'xPanel'}`)}
              hint={text('Register this address at the provider.', 'سجّل هذا العنوان لدى المزود.')}
            >
              {({ id, describedBy }) => (
                <Input id={id} aria-describedby={describedBy} value={oidcResp?.redirectUris[panel] ?? ''} technicalLtr readOnly />
              )}
            </Field>
          ))}
          <Field
            label={text('Provider ID (slug)', 'معرّف المزود')}
            hint={text('Lowercase letters, digits and hyphens.', 'أحرف إنجليزية صغيرة وأرقام وشرطات.')}
          >
            {({ id }) => (
              <Input
                id={id}
                value={provId}
                onChange={(e) => setProvId(e.target.value)}
                placeholder="okta-prod"
                technicalLtr
              />
            )}
          </Field>
          <Field label={text('Display label', 'الاسم الظاهر')}>
            {({ id }) => (
              <Input
                id={id}
                value={provLabel}
                onChange={(e) => setProvLabel(e.target.value)}
                placeholder={text('Corporate SSO', 'الدخول الموحد للشركة (SSO)')}
              />
            )}
          </Field>
          <Field label={text('Issuer HTTPS URL', 'رابط المُصدر HTTPS')}>
            {({ id }) => (
              <Input
                id={id}
                value={provIssuer}
                onChange={(e) => setProvIssuer(e.target.value)}
                placeholder="https://idp.example.com"
                technicalLtr
              />
            )}
          </Field>
          <Field label={text('Client ID', 'معرّف العميل Client ID')}>
            {({ id }) => (
              <Input
                id={id}
                value={provClientId}
                onChange={(e) => setProvClientId(e.target.value)}
                technicalLtr
              />
            )}
          </Field>
          <Field label={text('Client Secret', 'سر العميل Client Secret')}>
            {({ id }) => (
              <Input
                id={id}
                type="password"
                value={provClientSecret}
                onChange={(e) => setProvClientSecret(e.target.value)}
              />
            )}
          </Field>
          <Switch checked={provXwhm} onCheckedChange={setProvXwhm} label={text('Offer on xWHM (:2087)', 'إتاحته في xWHM (:2087)')} />
          <Switch checked={provXpanel} onCheckedChange={setProvXpanel} label={text('Offer on xPanel (:2083)', 'إتاحته في xPanel (:2083)')} />
        </div>
      </Drawer>
    </SecurityPageShell>
  )
}
