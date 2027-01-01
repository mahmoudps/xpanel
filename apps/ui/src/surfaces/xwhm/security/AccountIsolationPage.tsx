import { useMemo, useState } from 'react'
import { RefreshCw, Save, ShieldCheck, X } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Columns,
  Combobox,
  DataTable,
  Field,
  Input,
  LiveFormNotice,
  ScrollRegion,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { phpFunctionMeaning } from '../../../lib/php-functions.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { CloudMetadataCard, TracerouteCard } from './AccessPolicies.tsx'
import { DomainProof } from './DomainProof.tsx'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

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
  const { t } = useSecurityText()
  const [username, setUsername] = useState('')
  const [reason, setReason] = useState('')
  const [query, setQuery] = useState('')
  const wanted = query.trim().toLowerCase()
  const found = exceptions.filter(item => item.username.toLowerCase().includes(wanted) || item.reason.toLowerCase().includes(wanted))
  return (
    <div className="@container flex flex-col gap-4">
      <div className="grid items-end gap-4 @min-[26rem]:grid-cols-[minmax(10.5rem,1fr)_1fr_auto]">
        <Field label={t('xwhmSecurity.accountIsolation.exceptionAccount')}>
          {({ id }) => (
            <Combobox
              id={id}
              value={username}
              onChange={setUsername}
              placeholder={t('xwhmSecurity.accountIsolation.selectAccount')}
              options={accounts
                .filter((name) => !exceptions.some((item) => item.username === name))
                .map((name) => ({ value: name, label: name }))}
            />
          )}
        </Field>
        <Field label={t('xwhmSecurity.accountIsolation.noteOptional')}>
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
          {t('xwhmSecurity.accountIsolation.addException')}
        </Button>
      </div>
      {exceptions.length === 0 ? <p className="text-[13px] text-muted">{t('xwhmSecurity.accountIsolation.noExceptions')}</p> : (
        <ScrollRegion label={t('xwhmSecurity.accountIsolation.exceptionAccount')} count={found.length} query={query} onQuery={setQuery}>
          <ul className="flex flex-col gap-2">
            {found.map((item) => (
              <li key={item.username} className="flex items-center gap-2 text-[13px] text-text-2">
                <Bdi className="font-mono text-text">{item.username}</Bdi>
                <span className="min-w-0 flex-1 wrap-anywhere">{item.reason}</span>
                <Button
                  variant="ghost"
                  size="sm"
                  iconOnly
                  aria-label={t('xwhmSecurity.accountIsolation.removeAccount', { account: item.username })}
                  onClick={() => onChange(exceptions.filter((other) => other.username !== item.username))}
                >
                  <X className="size-4" aria-hidden="true" />
                </Button>
              </li>
            ))}
          </ul>
        </ScrollRegion>
      )}
    </div>
  )
}

export function AccountIsolationPage(props: WorkspacePageProps) {
  const { locale, t, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'inspect' | 'boundaries' | 'php' | 'metadata' | 'traceroute'>('inspect')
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
        title: t('xwhmSecurity.accountIsolation.accountIsolationPoliciesApplied'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveFailed'),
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
      ? { tone: 'ok', label: t('xwhmSecurity.accountIsolation.loginViewInstalled') }
      : seen.application === 'off'
        ? { tone: 'neutral', label: t('xwhmSecurity.common.off') }
        : { tone: 'warn', label: t('xwhmSecurity.common.hostDiffersPolicy') }

  const compilerStatus = (seen: CompilerAccessResponse['observation']): { readonly tone: StatusTone; readonly label: string } => {
    if (!seen.commands.some((command) => command.present)) {
      return { tone: 'neutral', label: t('xwhmSecurity.accountIsolation.noCompilerInstalled') }
    }
    if (seen.application === 'drift') {
      return { tone: 'warn', label: t('xwhmSecurity.common.hostDiffersPolicy') }
    }
    if (seen.commands.some((command) => command.restricted)) {
      return { tone: 'ok', label: t('xwhmSecurity.accountIsolation.restrictedHost') }
    }
    return { tone: 'neutral', label: t('xwhmSecurity.accountIsolation.openEveryUser') }
  }

  const forkBombStatus = (seen: ForkBombResponse['observation']): { readonly tone: StatusTone; readonly label: string } => {
    switch (seen.application) {
      case 'applied':
        return {
          tone: 'ok',
          label: t('xwhmSecurity.accountIsolation.limitsApplyCountShellAccounts', { count: formatNum(seen.limitedUsers) }),
        }
      case 'off':
        return { tone: 'neutral', label: t('xwhmSecurity.common.off') }
      case 'pam_missing':
        return { tone: 'warn', label: t('xwhmSecurity.accountIsolation.sshLoginsDoNotRead') }
      default:
        return {
          tone: 'warn',
          label: t('xwhmSecurity.accountIsolation.matchingCountShellAccountsLimited', {
            matching: formatNum(seen.limitedUsers),
            count: formatNum(seen.expectedUsers),
          }),
        }
    }
  }

  const phpFunctionsStatus = (seen: PhpFunctionsResponse['observation']): { readonly tone: StatusTone; readonly label: string } =>
    seen.application === 'applied'
      ? { tone: 'ok', label: t('xwhmSecurity.accountIsolation.appliedAllPhpSiteFiles', { count: formatNum(seen.files) }) }
      : seen.application === 'drift'
        ? {
            tone: 'warn',
            label: t('xwhmSecurity.accountIsolation.matchingCountPhpSiteFiles', {
              matching: formatNum(seen.matching),
              count: formatNum(seen.files),
            }),
          }
        : { tone: 'neutral', label: t('xwhmSecurity.accountIsolation.noPhpSiteUsesList') }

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
        title: t('xwhmSecurity.accountIsolation.disabledPhpFunctionsUpdated'),
        description: applied.label,
      })
      await policies.reload()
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
          ? t('xwhmSecurity.accountIsolation.loginShellDiffersPolicy')
          : unproven
            ? t('xwhmSecurity.accountIsolation.accountHasNoLoginShell')
            : t('xwhmSecurity.accountIsolation.loginShellVerified'),
        description: selectedAccount,
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.accountIsolation.verificationFailed'),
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
        header: t('xwhmSecurity.accountIsolation.kernelCgroupCheck'),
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
        header: t('xwhmSecurity.accountIsolation.expectedBoundary'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.expected ?? '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'observed',
        header: t('xwhmSecurity.accountIsolation.observedHost'),
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.observed ?? '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'state',
        header: t('common.status'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.state === 'ok' ? 'ok' : row.state === 'drift' ? 'bad' : 'warn'
          const label =
            row.state === 'ok'
              ? t('xwhmSecurity.accountIsolation.isolated')
              : row.state === 'drift'
                ? t('xwhmSecurity.common.drift')
                : t('common.unavailable')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [t],
  )

  // The page's badge counts the limits the host enforces: a saved switch alone protects nothing.
  const enforced = policies.data && [
    ...(['privateTmp', 'hiddenHomes', 'systemView'] as const).map(
      (limit) => jailResp?.observation.application === 'applied' && jailResp.policy[limit],
    ),
    compilerResp?.observation.application === 'applied' && compilerResp.policy.restricted,
    forkBombResp?.observation.application === 'applied' && forkBombResp.policy.enabled,
  ]
  const enforcedCount = enforced?.filter(Boolean).length ?? 0

  return (
    <SecurityPageShell
      {...props}
      statusPill={enforced ? (
        <StatusBadge
          tone={enforcedCount === enforced.length ? 'ok' : 'warn'}
          label={t('xwhmSecurity.accountIsolation.limitsInForce', { count: formatNum(enforcedCount), total: formatNum(enforced.length) })}
        />
      ) : undefined}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={(tab === 'boundaries' || tab === 'php') ? {
        label: t('xwhmSecurity.common.saveChanges'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving,
        onClick: () => void (tab === 'php' ? handleSavePhpFunctions() : handleSaveBoundaries()),
      } : undefined}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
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
            label: t('xwhmSecurity.accountIsolation.cgroupUidVerification'),
            content: isolation ? (
              <DataTable
                rows={[...(isolation.report?.checks ?? []), ...(loginProof?.account === selectedAccount ? loginProof.checks : [])]}
                columns={checkColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.id}
                searchPlaceholder={t('xwhmSecurity.common.searchChecks')}
                searchMatcher={(row, q) => row.id.toLowerCase().includes(q)}
                toolbarExtra={
                  <div className="flex flex-wrap items-center gap-2">
                    <Select
                      value={selectedAccount}
                      onValueChange={setSelectedAccount}
                      ariaLabel={t('xwhmSecurity.accountIsolation.inspectAccount')}
                      placeholder={t('xwhmSecurity.accountIsolation.selectAccount')}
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
                      {t('xwhmSecurity.accountIsolation.verifyLoginShell')}
                    </Button>
                  </div>
                }
                emptyTitle={t('xwhmSecurity.accountIsolation.selectAccountVerifyIsolation')}
                emptyDescription={t('xwhmSecurity.accountIsolation.peraccountSystemdSliceLimitsHome')}
              />
            ) : (
              <HostNoticeCard
                title={t('xwhmSecurity.accountIsolation.hostIsolationInspectionUnavailable')}
                message={t('xwhmSecurity.accountIsolation.connectHostAgentInspectLive')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'boundaries',
            label: t('xwhmSecurity.accountIsolation.shellJailKernelLimits'),
            content: (
              <Card>
                <CardHeader
                  title={t('xwhmSecurity.accountIsolation.multitenantIsolationBoundaries')}
                  subtitle={t('xwhmSecurity.accountIsolation.controlMountNamespaceIsolationCompiler')}
                />
                <CardBody>
                  <LiveFormNotice form={boundariesForm} className="mb-4" />
                  <p className="text-[13px] text-text-2">
                    {t('xwhmSecurity.accountIsolation.phpCronJobsBrowserTerminal')}
                  </p>
                  {/* A rule stands at the start, the accounts it leaves out beside it. */}
                  <div className="mt-4">
                    <Columns>
                      <div className="ds-form">
                        <Switch
                          checked={privateTmp}
                          onCheckedChange={(value) => boundariesForm.set('privateTmp', value)}
                          label={t('xwhmSecurity.accountIsolation.privateTmpEachLogin')}
                        />
                        <Switch
                          checked={hiddenHomes}
                          onCheckedChange={(value) => boundariesForm.set('hiddenHomes', value)}
                          label={t('xwhmSecurity.accountIsolation.hideOtherAccountDirectoriesHome')}
                        />
                        <BoundarySwitch
                          checked={systemView}
                          onCheckedChange={(value) => boundariesForm.set('systemView', value)}
                          label={t('xwhmSecurity.accountIsolation.hideOtherUsersTheirProcesses')}
                          status={jailResp && jailStatus(jailResp.observation)}
                        />
                      </div>
                      {(privateTmp || hiddenHomes || systemView) && (
                        <JailExceptions
                          accounts={(isolation?.accounts ?? []).map((account) => account.username)}
                          exceptions={exceptions}
                          onChange={(value) => boundariesForm.set('exceptions', value)}
                        />
                      )}
                    </Columns>
                  </div>
                  <div className="mt-6 grid items-start gap-6 border-t border-line pt-6 @min-[50rem]/page:grid-cols-2">
                    <BoundarySwitch
                      checked={compilerRestricted}
                      onCheckedChange={setCompilerRestricted}
                      label={t('xwhmSecurity.accountIsolation.restrictCCCompilersGcc')}
                      description={
                        compilerResp && !compilerResp.observation.hook.available
                          ? t('xwhmSecurity.accountIsolation.serverHasNoPackageHook')
                          : t('xwhmSecurity.accountIsolation.packageUpdatesKeepRestriction')
                      }
                      status={compilerResp && compilerStatus(compilerResp.observation)}
                    />
                    {compilerRestricted && compilerResp && (
                      <Field
                        className="@min-[50rem]/page:row-span-2"
                        label={t('xwhmSecurity.accountIsolation.accountsMayCompile')}
                        hint={t('xwhmSecurity.accountIsolation.accountJailedShellStaysRestricted')}
                      >
                        {({ id }) => (
                          <div className="flex flex-col gap-2">
                            <Combobox
                              id={id}
                              value=""
                              onChange={(account) => setCompilerAccounts([...compilerAccounts, account])}
                              placeholder={t('xwhmSecurity.accountIsolation.addAccount')}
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
                                      aria-label={t('xwhmSecurity.accountIsolation.removeAccount', { account: username })}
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
                      label={t('xwhmSecurity.accountIsolation.enableShellForkbombProtectionRlimit')}
                      status={forkBombResp && forkBombStatus(forkBombResp.observation)}
                      description={[
                        t('xwhmSecurity.accountIsolation.shellMayRun35Processes'),
                        forkBombResp?.observation.slices
                          ? t('xwhmSecurity.accountIsolation.planCapsAllProcessesCapped', {
                              capped: formatNum(forkBombResp.observation.slices.capped),
                              total: formatNum(forkBombResp.observation.slices.total),
                            })
                          : t('xwhmSecurity.accountIsolation.planProcessCapsCouldNot'),
                      ].join(' ')}
                    />
                  </div>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSaveBoundaries()}>
                    {t('xwhmSecurity.common.saveChanges')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'php',
            label: t('xwhmSecurity.accountIsolation.globalDisabledPhpFunctionsCount', {
              count: formatNum(disabledPhpFuncs.length),
            }),
            content: (
              <Card>
                <CardHeader
                  title={t('xwhmSecurity.accountIsolation.globalPhpDisableFunctionsBaseline')}
                  subtitle={t('xwhmSecurity.accountIsolation.functionsDisabledAcrossAllPhpfpm')}
                  actions={phpFuncsResp && <StatusBadge {...phpFunctionsStatus(phpFuncsResp.observation)} />}
                />
                <CardBody>
                  <LiveFormNotice form={phpForm} className="mb-4" />
                  <ul className="grid gap-x-8 gap-y-4 md:grid-cols-2">
                    {(phpFuncsResp?.available ?? []).map((fnName) => {
                      const active = disabledPhpFuncs.includes(fnName)
                      return (
                        <li key={fnName} className="flex items-start gap-3">
                          <Button
                            variant={active ? 'primary' : 'secondary'}
                            size="sm"
                            className="w-28 shrink-0"
                            aria-pressed={active}
                            aria-describedby={`php-function-${fnName}`}
                            onClick={() =>
                              setDisabledPhpFuncs((prev) =>
                                prev.includes(fnName) ? prev.filter((item) => item !== fnName) : [...prev, fnName],
                              )
                            }
                          >
                            <Bdi>{fnName}</Bdi>
                          </Button>
                          <p id={`php-function-${fnName}`} className="min-w-0 text-[13px] text-muted">
                            {phpFunctionMeaning(locale, fnName)}
                          </p>
                        </li>
                      )
                    })}
                  </ul>
                  {phpFuncsResp && (
                    <p className="mt-4 text-[13px] text-text-2">
                      {t('xwhmSecurity.accountIsolation.alwaysDisabledEverySite')}{' '}
                      <Bdi className="font-mono wrap-anywhere">{phpFuncsResp.alwaysDisabled.join(', ')}</Bdi>
                    </p>
                  )}
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSavePhpFunctions()}>
                    {t('xwhmSecurity.accountIsolation.saveDisabledFunctions')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'metadata',
            label: t('xwhmSecurity.accountIsolation.cloudMetadata'),
            content: <CloudMetadataCard />,
          },
          {
            value: 'traceroute',
            label: 'Traceroute',
            content: <TracerouteCard />,
          },
          {
            value: 'domains',
            label: t('xwhmSecurity.domainProof.title'),
            content: <DomainProof />,
          },
        ]}
      />
    </SecurityPageShell>
  )
}
