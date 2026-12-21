import { useMemo, useState } from 'react'
import { RefreshCw, Save, ShieldCheck, X } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Combobox,
  DataTable,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { TracerouteCard } from './AccessPolicies.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface IsolationCheck {
  readonly id: string
  readonly state: 'ok' | 'drift' | 'unavailable'
  readonly expected: string | null
  readonly observed: string | null
}

interface IsolationReport {
  readonly username: string
  readonly uid: number
  readonly status: string
  readonly observedAt: string
  readonly state: 'ok' | 'drift' | 'unavailable'
  readonly counts: { readonly ok: number; readonly drift: number; readonly unavailable: number }
  readonly checks: readonly IsolationCheck[]
}

interface IsolationResponse {
  readonly accounts: readonly { readonly username: string; readonly status: string }[]
  readonly report: IsolationReport | null
}

interface ShellJailPolicy {
  readonly privateTmp: boolean
  readonly hiddenHomes: boolean
  readonly systemView: boolean
  readonly exceptions: readonly { readonly username: string; readonly reason: string }[]
}

interface ShellJailResponse {
  readonly policy: ShellJailPolicy
  readonly revision: string
  readonly observation: { readonly application: 'applied' | 'off' | 'drift' }
}

interface CompilerAccessResponse {
  readonly revision: string
  readonly policy: { readonly restricted: boolean; readonly accountIds: readonly string[] }
  readonly accounts: readonly { readonly id: string; readonly username: string; readonly jailedShell: boolean }[]
  readonly observation: {
    readonly application: 'applied' | 'drift' | 'unmanaged'
    readonly commands: readonly { readonly name: string; readonly present: boolean; readonly restricted: boolean | null }[]
    readonly hook: { readonly available: boolean; readonly installed: boolean }
  }
}

interface ForkBombResponse {
  readonly revision: string
  readonly policy: { readonly enabled: boolean }
  readonly observation: {
    readonly application: 'applied' | 'off' | 'drift' | 'pam_missing'
    readonly expectedUsers: number
    readonly limitedUsers: number
    readonly slices: { readonly capped: number; readonly total: number } | null
  }
}

/** One switch with what the host enforces for it now. */
function BoundarySwitch({
  status,
  ...control
}: {
  readonly checked: boolean
  readonly onCheckedChange: (value: boolean) => void
  readonly label: string
  readonly description?: string
  readonly status?: { readonly tone: StatusTone; readonly label: string } | null
}) {
  return (
    <div className="flex flex-col items-start gap-2">
      <Switch {...control} className="w-full" />
      {status && <StatusBadge {...status} />}
    </div>
  )
}

interface PhpFunctionsResponse {
  readonly revision: string
  readonly disabled: readonly string[]
  readonly available: readonly string[]
  readonly alwaysDisabled: readonly string[]
  readonly observation: { readonly application: 'applied' | 'drift' | 'no_sites'; readonly files: number; readonly matching: number }
}

/** Accounts whose login keeps the host view, each with an optional note. */
function JailExceptions({
  accounts,
  exceptions,
  onChange,
}: {
  readonly accounts: readonly string[]
  readonly exceptions: ShellJailPolicy['exceptions']
  readonly onChange: (value: ShellJailPolicy['exceptions']) => void
}) {
  const { text } = useSecurityText()
  const [username, setUsername] = useState('')
  const [reason, setReason] = useState('')
  return (
    <div className="flex flex-col gap-4">
      <div className="grid grid-cols-1 items-end gap-4 sm:grid-cols-[1fr_1fr_auto]">
        <Field label={text('Exception account', 'حساب مستثنى')}>
          {({ id }) => (
            <Combobox
              id={id}
              value={username}
              onChange={setUsername}
              placeholder={text('Select account', 'اختر حسابًا')}
              options={accounts
                .filter((name) => !exceptions.some((item) => item.username === name))
                .map((name) => ({ value: name, label: name }))}
            />
          )}
        </Field>
        <Field label={text('Note (optional)', 'ملاحظة (اختيارية)')}>
          {({ id }) => <Input id={id} value={reason} maxLength={200} onChange={(e) => setReason(e.target.value)} />}
        </Field>
        <Button
          variant="secondary"
          disabled={!username}
          onClick={() => {
            onChange([...exceptions, { username, reason: reason.trim() }])
            setUsername('')
            setReason('')
          }}
        >
          {text('Add exception', 'إضافة استثناء')}
        </Button>
      </div>
      {exceptions.length > 0 && (
        <ul className="flex flex-col gap-2">
          {exceptions.map((item) => (
            <li key={item.username} className="flex items-center gap-2 text-[13px] text-text-2">
              <Bdi className="font-mono text-text">{item.username}</Bdi>
              <span className="min-w-0 flex-1 wrap-anywhere">{item.reason}</span>
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                aria-label={text('Remove {account}', 'إزالة {account}', { account: item.username })}
                onClick={() => onChange(exceptions.filter((other) => other.username !== item.username))}
              >
                <X className="size-4" aria-hidden="true" />
              </Button>
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}

export function AccountIsolationPage(props: WorkspacePageProps) {
  const { locale, text, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'inspect' | 'boundaries' | 'php' | 'traceroute'>('inspect')
  const [saving, setSaving] = useState(false)
  const [chosenAccount, setSelectedAccount] = useState<string>('')
  // What the account's own login shell answered, until another account is chosen.
  const [loginProof, setLoginProof] = useState<{ readonly account: string; readonly checks: readonly IsolationCheck[] } | null>(null)

  const policies = useLiveResource(async (signal) => {
    const [jailR, compR, fbR, phpR] = await Promise.allSettled([
      apiGet<ShellJailResponse>('/api/server/security-tools/isolation/policy', { signal }),
      apiGet<CompilerAccessResponse>('/api/server/sec/compiler-access', { signal }),
      apiGet<ForkBombResponse>('/api/server/sec/fork-bomb', { signal }),
      apiGet<PhpFunctionsResponse>('/api/server/sec/php-functions', { signal }),
    ])
    if (jailR.status === 'rejected' && compR.status === 'rejected') throw jailR.reason
    return {
      jail: jailR.status === 'fulfilled' ? jailR.value : null,
      compiler: compR.status === 'fulfilled' ? compR.value : null,
      forkBomb: fbR.status === 'fulfilled' ? fbR.value : null,
      php: phpR.status === 'fulfilled' ? phpR.value : null,
    }
  })

  // With no account chosen yet, the report shows the first account the host lists.
  const accountReport = useLiveResource(
    async (signal) => {
      try {
        const qs = chosenAccount ? `?account=${encodeURIComponent(chosenAccount)}` : ''
        const res = await apiGet<IsolationResponse>(`/api/server/security-tools/isolation${qs}`, { signal })
        if (!chosenAccount && res.accounts.length > 0) {
          const first = res.accounts[0]!.username
          const reportRes = await apiGet<IsolationResponse>(
            `/api/server/security-tools/isolation?account=${encodeURIComponent(first)}`,
            { signal },
          )
          return { isolation: reportRes, account: first }
        }
        return { isolation: res, account: chosenAccount }
      } catch (err) {
        if (signal.aborted) throw err
        return { isolation: null, account: chosenAccount }
      }
    },
    { deps: [chosenAccount] },
  )

  const jailResp = policies.data?.jail ?? null
  const compilerResp = policies.data?.compiler ?? null
  const forkBombResp = policies.data?.forkBomb ?? null
  const phpFuncsResp = policies.data?.php ?? null
  const isolation = accountReport.data?.isolation ?? null
  const selectedAccount = chosenAccount || (accountReport.data?.account ?? '')
  const loading = policies.loading || (accountReport.loading && accountReport.data === null)
  const error = policies.error

  const loadData = async () => {
    await Promise.all([policies.reload(), accountReport.reload()])
  }

  // Editable policy toggles
  const savedBoundaries = useMemo(
    () =>
      policies.data
        ? {
            privateTmp: jailResp?.policy.privateTmp ?? false,
            hiddenHomes: jailResp?.policy.hiddenHomes ?? false,
            systemView: jailResp?.policy.systemView ?? false,
            exceptions: jailResp?.policy.exceptions ?? [],
            compilerRestricted: compilerResp?.policy.restricted ?? false,
            compilerAccounts: [...(compilerResp?.policy.accountIds ?? [])],
            forkBombEnabled: forkBombResp?.policy.enabled ?? false,
            jailRevision: jailResp?.revision ?? '',
            compilerRevision: compilerResp?.revision ?? '',
            forkBombRevision: forkBombResp?.revision ?? '',
          }
        : null,
    [policies.data, jailResp, compilerResp, forkBombResp],
  )
  const boundariesForm = useLiveForm(savedBoundaries, {
    privateTmp: false,
    hiddenHomes: false,
    systemView: false,
    exceptions: [] as ShellJailPolicy['exceptions'],
    compilerRestricted: false,
    compilerAccounts: [] as string[],
    forkBombEnabled: false,
    jailRevision: '',
    compilerRevision: '',
    forkBombRevision: '',
  })
  const { privateTmp, hiddenHomes, systemView, exceptions, compilerRestricted, compilerAccounts, forkBombEnabled } = boundariesForm.values
  const setCompilerRestricted = (value: boolean) => boundariesForm.set('compilerRestricted', value)
  const setCompilerAccounts = (value: string[]) => boundariesForm.set('compilerAccounts', value)
  const setForkBombEnabled = (value: boolean) => boundariesForm.set('forkBombEnabled', value)

  const savedPhpFuncs = useMemo(
    () =>
      phpFuncsResp
        ? { disabled: [...phpFuncsResp.disabled], revision: phpFuncsResp.revision }
        : null,
    [phpFuncsResp],
  )
  const phpForm = useLiveForm(savedPhpFuncs, { disabled: [] as string[], revision: '' })
  const disabledPhpFuncs = phpForm.values.disabled
  const setDisabledPhpFuncs = (update: (prev: string[]) => string[]) =>
    phpForm.setValues((current) => ({ ...current, disabled: update(current.disabled) }))

  const handleSaveBoundaries = async () => {
    setSaving(true)
    try {
      const jail: ShellJailPolicy = { privateTmp, hiddenHomes, systemView, exceptions }
      const saved = jailResp?.policy
      if (
        saved &&
        (privateTmp !== saved.privateTmp || hiddenHomes !== saved.hiddenHomes || systemView !== saved.systemView ||
          JSON.stringify(exceptions) !== JSON.stringify(saved.exceptions))
      ) {
        await apiPut<ShellJailResponse>('/api/server/security-tools/isolation/policy', {
          expectedRevision: boundariesForm.values.jailRevision,
          policy: jail,
        })
      }
      if (
        compilerResp &&
        (compilerRestricted !== compilerResp.policy.restricted ||
          [...compilerAccounts].sort().join() !== [...compilerResp.policy.accountIds].sort().join())
      ) {
        await apiPut('/api/server/sec/compiler-access', {
          expectedRevision: boundariesForm.values.compilerRevision,
          policy: {
            restricted: compilerRestricted,
            accountIds: compilerAccounts,
          },
        })
      }
      if (forkBombResp && forkBombEnabled !== forkBombResp.policy.enabled) {
        await apiPut('/api/server/sec/fork-bomb', {
          expectedRevision: boundariesForm.values.forkBombRevision,
          policy: { enabled: forkBombEnabled },
        })
      }
      boundariesForm.markSaved()
      pushToast({
        tone: 'ok',
        title: text('Account isolation policies applied', 'تم تطبيق سياسات عزل الحسابات'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save failed', 'فشل الحفظ'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      // A failure can leave an earlier policy saved, so the page reads them again either way.
      await loadData()
      setSaving(false)
    }
  }

  const jailStatus = (seen: ShellJailResponse['observation']): { readonly tone: StatusTone; readonly label: string } =>
    seen.application === 'applied'
      ? { tone: 'ok', label: text('The login view is installed', 'عرض جلسات الدخول مثبّت') }
      : seen.application === 'off'
        ? { tone: 'neutral', label: text('Off', 'متوقف') }
        : { tone: 'warn', label: text('The host differs from this policy', 'حالة الخادم تختلف عن هذه السياسة') }

  const compilerStatus = (seen: CompilerAccessResponse['observation']): { readonly tone: StatusTone; readonly label: string } => {
    if (!seen.commands.some((command) => command.present)) {
      return { tone: 'neutral', label: text('No compiler is installed', 'لا يوجد مترجم مثبّت') }
    }
    if (seen.application === 'drift') {
      return { tone: 'warn', label: text('The host differs from this policy', 'حالة الخادم تختلف عن هذه السياسة') }
    }
    if (seen.commands.some((command) => command.restricted)) {
      return { tone: 'ok', label: text('Restricted on the host', 'مقيّدة على الخادم') }
    }
    return { tone: 'neutral', label: text('Open to every user', 'متاحة لكل المستخدمين') }
  }

  const forkBombStatus = (seen: ForkBombResponse['observation']): { readonly tone: StatusTone; readonly label: string } => {
    switch (seen.application) {
      case 'applied':
        return {
          tone: 'ok',
          label: text('Limits apply to {count} shell accounts', 'الحدود مطبّقة على {count} من حسابات الصدفة', { count: formatNum(seen.limitedUsers) }),
        }
      case 'off':
        return { tone: 'neutral', label: text('Off', 'متوقف') }
      case 'pam_missing':
        return { tone: 'warn', label: text('SSH logins do not read the limits (pam_limits is off)', 'لا تقرأ جلسات SSH هذه الحدود (pam_limits متوقف)') }
      default:
        return {
          tone: 'warn',
          label: text('{matching} of {count} shell accounts are limited', '{matching} من {count} من حسابات الصدفة محدودة', {
            matching: formatNum(seen.limitedUsers),
            count: formatNum(seen.expectedUsers),
          }),
        }
    }
  }

  const phpFunctionsStatus = (seen: PhpFunctionsResponse['observation']): { readonly tone: StatusTone; readonly label: string } =>
    seen.application === 'applied'
      ? { tone: 'ok', label: text('Applied to all PHP site files ({count})', 'مطبّقة على كل ملفات مواقع PHP ({count})', { count: formatNum(seen.files) }) }
      : seen.application === 'drift'
        ? {
            tone: 'warn',
            label: text('{matching} of {count} PHP site files match', '{matching} من {count} من ملفات مواقع PHP مطابقة', {
              matching: formatNum(seen.matching),
              count: formatNum(seen.files),
            }),
          }
        : { tone: 'neutral', label: text('No PHP site uses the list yet', 'لا يستخدم القائمة أي موقع PHP بعد') }

  const handleSavePhpFunctions = async () => {
    if (!phpFuncsResp) return
    setSaving(true)
    try {
      const res = await apiPut<PhpFunctionsResponse>('/api/server/sec/php-functions', {
        expectedRevision: phpForm.values.revision,
        disabled: disabledPhpFuncs,
      })
      phpForm.markSaved()
      const applied = phpFunctionsStatus(res.observation)
      pushToast({
        tone: applied.tone === 'warn' ? 'warn' : 'ok',
        title: text('Disabled PHP functions updated', 'تم تحديث دوال PHP المعطلة'),
        description: applied.label,
      })
      await policies.reload()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save failed', 'فشل الحفظ'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleVerifyJail = async () => {
    if (!selectedAccount) return
    setSaving(true)
    try {
      const res = await apiPost<{ checks: readonly IsolationCheck[] }>('/api/server/security-tools/isolation/verify', {
        account: selectedAccount,
      })
      setLoginProof({ account: selectedAccount, checks: res.checks })
      const drift = res.checks.some((c) => c.state === 'drift')
      const unproven = res.checks.some((c) => c.state === 'unavailable')
      pushToast({
        tone: drift || unproven ? 'warn' : 'ok',
        title: drift
          ? text('The login shell differs from the policy', 'صدفة الدخول تختلف عن السياسة')
          : unproven
            ? text('This account has no login shell to check', 'لا توجد صدفة دخول لهذا الحساب لفحصها')
            : text('Login shell verified', 'تم التحقق من صدفة الدخول'),
        description: selectedAccount,
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Verification failed', 'فشل التحقق'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const checkColumns = useMemo<DataTableColumn<IsolationCheck>[]>(
    () => [
      {
        id: 'id',
        header: text('Kernel / cgroup check', 'فحص النواة / cgroup'),
        sortValue: (row) => row.id,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.id}</Bdi>
          </span>
        ),
      },
      {
        id: 'expected',
        header: text('Expected boundary', 'الحد المتوقع'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.expected ?? '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'observed',
        header: text('Observed on host', 'المرصود على المضيف'),
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.observed ?? '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'state',
        header: text('Status', 'الحالة'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.state === 'ok' ? 'ok' : row.state === 'drift' ? 'bad' : 'warn'
          const label =
            row.state === 'ok'
              ? text('Isolated', 'معزول')
              : row.state === 'drift'
                ? text('Drift', 'اختلاف')
                : text('Unavailable', 'غير متاح')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [text],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving,
        onClick: () => void (tab === 'php' ? handleSavePhpFunctions() : handleSaveBoundaries()),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as typeof tab)}
        items={[
          {
            value: 'inspect',
            label: text('Cgroup & UID verification', 'التحقق من cgroup وUID'),
            content: isolation ? (
              <DataTable
                rows={[...(isolation.report?.checks ?? []), ...(loginProof?.account === selectedAccount ? loginProof.checks : [])]}
                columns={checkColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.id}
                searchPlaceholder={text('Search checks...', 'ابحث في الفحوصات...')}
                searchMatcher={(row, q) => row.id.toLowerCase().includes(q)}
                toolbarExtra={
                  <div className="flex flex-wrap items-center gap-2">
                    <Select
                      value={selectedAccount}
                      onValueChange={setSelectedAccount}
                      ariaLabel={text('Inspect account', 'فحص حساب')}
                      placeholder={text('Select account', 'اختر حسابًا')}
                      options={isolation.accounts.map((a) => ({
                        value: a.username,
                        label: `${a.username} (${stateLabel(locale, a.status)})`,
                      }))}
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<ShieldCheck className="size-3.5" aria-hidden="true" />}
                      disabled={!selectedAccount || saving}
                      onClick={() => void handleVerifyJail()}
                    >
                      {text('Verify login shell', 'فحص صدفة الدخول')}
                    </Button>
                  </div>
                }
                emptyTitle={text('Select an account to verify isolation', 'اختر حسابًا للتحقق من العزل')}
                emptyDescription={text(
                  'Per-account systemd slice limits, home directory modes, and passwd entries appear here.',
                  'تظهر حدود شرائح systemd وصلاحيات المجلد الرئيسي وسجلات النظام لكل حساب هنا.',
                )}
              />
            ) : (
              <HostNoticeCard
                title={text('Host isolation inspection unavailable', 'فحص العزل من المضيف غير متاح')}
                message={text(
                  'Connect the host agent to inspect live per-account cgroup v2 slices and kernel boundaries.',
                  'قم بتوصيل وكيل المضيف لفحص حدود cgroup v2 وحدود النواة لكل حساب.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'boundaries',
            label: text('Shell jail & kernel limits', 'حبس الصدفة وحدود النواة'),
            content: (
              <Card>
                <CardHeader
                  title={text('Multi-tenant isolation boundaries', 'حدود عزل الحسابات المتعددة')}
                  subtitle={text(
                    'Control mount namespace isolation, compiler access, and fork-bomb process caps.',
                    'التحكم في عزل مساحات الأسماء وتقييد المترجمات والحد من استنزاف العمليات.',
                  )}
                />
                <CardBody>
                  <div className="ds-form max-w-2xl">
                    <LiveFormNotice form={boundariesForm} />
                    <p className="text-[13px] text-text-2">
                      {text(
                        'PHP, cron jobs, the browser terminal and web applications always run in a private view. These switches give SSH logins the same view.',
                        'تعمل PHP ومهام cron والطرفية في المتصفح وتطبيقات الويب دائمًا ضمن عرض خاص. تمنح هذه المفاتيح جلسات SSH العرض نفسه.',
                      )}
                    </p>
                    <Switch
                      checked={privateTmp}
                      onCheckedChange={(value) => boundariesForm.set('privateTmp', value)}
                      label={text('Private /tmp for each login', 'مجلد ‎/tmp خاص لكل جلسة دخول')}
                    />
                    <Switch
                      checked={hiddenHomes}
                      onCheckedChange={(value) => boundariesForm.set('hiddenHomes', value)}
                      label={text('Hide other account directories in /home', 'إخفاء مجلدات الحسابات الأخرى في /home')}
                    />
                    <BoundarySwitch
                      checked={systemView}
                      onCheckedChange={(value) => boundariesForm.set('systemView', value)}
                      label={text('Hide other users, their processes and host logs', 'إخفاء المستخدمين الآخرين وعملياتهم وسجلات الخادم')}
                      status={jailResp && jailStatus(jailResp.observation)}
                    />
                    {(privateTmp || hiddenHomes || systemView) && (
                      <JailExceptions
                        accounts={(isolation?.accounts ?? []).map((account) => account.username)}
                        exceptions={exceptions}
                        onChange={(value) => boundariesForm.set('exceptions', value)}
                      />
                    )}
                    <BoundarySwitch
                      checked={compilerRestricted}
                      onCheckedChange={setCompilerRestricted}
                      label={text('Restrict C/C++ compilers (gcc, cc, as, ld) to root', 'تقييد المترجمات (gcc, cc, as, ld) لـ root')}
                      description={
                        compilerResp && !compilerResp.observation.hook.available
                          ? text(
                              'This server has no package hook, so a compiler update opens the compilers until the next apply.',
                              'لا يوجد خطاف حزم على هذا الخادم، لذلك يعيد تحديث المترجم فتحه حتى التطبيق التالي.',
                            )
                          : text('Package updates keep the restriction.', 'تحافظ تحديثات الحزم على هذا التقييد.')
                      }
                      status={compilerResp && compilerStatus(compilerResp.observation)}
                    />
                    {compilerRestricted && compilerResp && (
                      <Field
                        label={text('Accounts that may compile', 'الحسابات المسموح لها بالترجمة')}
                        hint={text('An account with a jailed shell stays restricted.', 'يبقى الحساب ذو الصدفة المحصورة مقيّدًا.')}
                      >
                        {({ id }) => (
                          <div className="flex flex-col gap-2">
                            <Combobox
                              id={id}
                              value=""
                              onChange={(account) => setCompilerAccounts([...compilerAccounts, account])}
                              placeholder={text('Add an account', 'إضافة حساب')}
                              options={compilerResp.accounts
                                .filter((account) => !account.jailedShell && !compilerAccounts.includes(account.id))
                                .map((account) => ({ value: account.id, label: account.username }))}
                            />
                            {compilerAccounts.length > 0 && (
                              <div className="flex flex-wrap gap-2">
                                {compilerAccounts.map((granted) => {
                                  const username = compilerResp.accounts.find((account) => account.id === granted)?.username ?? granted
                                  return (
                                    <Button
                                      key={granted}
                                      variant="secondary"
                                      size="sm"
                                      trailingIcon={<X className="size-3.5" aria-hidden="true" />}
                                      aria-label={text('Remove {account}', 'إزالة {account}', { account: username })}
                                      onClick={() => setCompilerAccounts(compilerAccounts.filter((account) => account !== granted))}
                                    >
                                      <Bdi>{username}</Bdi>
                                    </Button>
                                  )
                                })}
                              </div>
                            )}
                          </div>
                        )}
                      </Field>
                    )}
                    <BoundarySwitch
                      checked={forkBombEnabled}
                      onCheckedChange={setForkBombEnabled}
                      label={text('Enable shell fork-bomb protection (RLIMIT_NPROC)', 'تفعيل الحماية من انفجار العمليات في الصدفة')}
                      status={forkBombResp && forkBombStatus(forkBombResp.observation)}
                      description={[
                        text('A shell may run 35 processes and open 100 files.', 'يمكن للصدفة تشغيل 35 عملية وفتح 100 ملف.'),
                        forkBombResp?.observation.slices
                          ? text('The plan caps all processes of {capped} of {total} shell accounts.', 'تحدّ الباقة كل عمليات {capped} من {total} من حسابات الصدفة.', {
                              capped: formatNum(forkBombResp.observation.slices.capped),
                              total: formatNum(forkBombResp.observation.slices.total),
                            })
                          : text('The plan process caps could not be read.', 'تعذّرت قراءة حدود العمليات في الباقات.'),
                      ].join(' ')}
                    />
                  </div>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSaveBoundaries()}>
                    {text('Review & apply', 'مراجعة وتطبيق')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'php',
            label: text('Global disabled PHP functions ({count})', 'دوال PHP المعطلة ({count})', {
              count: formatNum(disabledPhpFuncs.length),
            }),
            content: (
              <Card>
                <CardHeader
                  title={text('Global PHP disable_functions baseline', 'القائمة العامة لدوال PHP المعطلة')}
                  subtitle={text(
                    'Functions disabled across all PHP-FPM pools unless explicitly exempted per account.',
                    'الدوال المعطلة في جميع تجمعات PHP-FPM ما لم يُستثنَ حساب محدد.',
                  )}
                  actions={phpFuncsResp && <StatusBadge {...phpFunctionsStatus(phpFuncsResp.observation)} />}
                />
                <CardBody>
                  <LiveFormNotice form={phpForm} className="mb-4" />
                  <div className="flex flex-wrap gap-2">
                    {(phpFuncsResp?.available ?? []).map((fnName) => {
                      const active = disabledPhpFuncs.includes(fnName)
                      return (
                        <Button
                          key={fnName}
                          variant={active ? 'primary' : 'secondary'}
                          size="sm"
                          aria-pressed={active}
                          onClick={() =>
                            setDisabledPhpFuncs((prev) =>
                              prev.includes(fnName) ? prev.filter((item) => item !== fnName) : [...prev, fnName],
                            )
                          }
                        >
                          <Bdi>{fnName}</Bdi>
                        </Button>
                      )
                    })}
                  </div>
                  {phpFuncsResp && (
                    <p className="mt-4 text-[13px] text-text-2">
                      {text('Always disabled for every site:', 'معطّلة دائمًا لكل المواقع:')}{' '}
                      <Bdi className="font-mono wrap-anywhere">{phpFuncsResp.alwaysDisabled.join(', ')}</Bdi>
                    </p>
                  )}
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSavePhpFunctions()}>
                    {text('Save disabled functions', 'حفظ الدوال المعطلة')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'traceroute',
            label: text('Traceroute', 'Traceroute'),
            content: <TracerouteCard />,
          },
        ]}
      />
    </SecurityPageShell>
  )
}
