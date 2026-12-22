import { useMemo, useState } from 'react'
import { ArrowRight, RefreshCw } from 'lucide-react'
import { Link } from 'react-router'
import {
  DataTable,
  runningState,
  Select,
  StatusBadge,
  type DataTableColumn,
  type RowAction,
  type RunningState,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import { floodRunning, hasFloodState, type FloodResponse } from './flood-policy.ts'
import {
  autobanState, readFirewall, type AutobanEnforcement, type FirewallObservation, type SecurityCheckItem,
  type WorkspacePageProps,
} from './types.ts'
import './messages.ts'

const URGENCY: Record<SecurityCheckItem['status'], number> = { bad: 0, warn: 1, info: 2, ok: 2 }

interface SshResp {
  readonly host: {
    readonly signIn: { readonly passwordAuth: boolean; readonly rootLogin: string } | null
  } | null
}

interface OverviewResp {
  readonly hostSample: {
    readonly observedLimits?: {
      readonly status: 'verified' | 'gaps' | 'unavailable'
      readonly checkedAccounts: number
      readonly gaps: readonly string[]
    }
  } | null
  readonly driftCount: number | null
}

interface FirewallResp {
  readonly enabled: boolean
  readonly observation: FirewallObservation | null
  readonly rules: readonly unknown[]
}

interface WafResp {
  readonly policy: { readonly modsecurity: boolean } | null
  readonly observation: {
    readonly modsecurity: { readonly state: string; readonly message?: string } | null
    readonly active: { readonly modsecurity: boolean | null; readonly engine: 'On' | 'DetectionOnly' | null }
  } | null
}

interface AccessSummaryResp {
  readonly state: 'read' | 'invalid'
  readonly entrancePath: string | null
  readonly listeners: { readonly xpanel: number; readonly xwhm: number; readonly xmail: number }
}

interface SshAutobanResp {
  readonly enforcement: AutobanEnforcement
  readonly policy: { readonly enabled: boolean; readonly failures: number } | null
  readonly banned: readonly unknown[]
}

export function SecurityAdvisorPage(props: WorkspacePageProps) {
  const { t, formatNum } = useSecurityText()

  const [statusFilter, setStatusFilter] = useState<string>('all')

  const { data, loading, error, reload: loadData } = useLiveResource(
    async (signal) => {
      const [sshRes, ovRes, fwRes, wafRes, flRes, accRes, abRes, factorRes] = await Promise.allSettled([
        apiGet<SshResp>('/api/server/ssh', { signal }),
        apiGet<OverviewResp>('/api/server/overview', { signal }),
        apiGet<FirewallResp>('/api/firewall', { signal }),
        apiGet<WafResp>('/api/server/sec/waf', { signal }),
        apiGet<FloodResponse>('/api/server/sec/flood', { signal }),
        apiGet<AccessSummaryResp>('/api/server/security/access-summary', { signal }),
        apiGet<SshAutobanResp>('/api/server/sec/ssh-autoban', { signal }),
        apiGet<{ readonly secondFactor: boolean }>('/api/server/root-password', { signal }),
      ])
      if (sshRes.status === 'rejected' && ovRes.status === 'rejected') throw sshRes.reason
      const value = <T,>(res: PromiseSettledResult<T>): T | null => (res.status === 'fulfilled' ? res.value : null)
      return {
        ssh: value(sshRes),
        overview: value(ovRes),
        firewall: value(fwRes),
        waf: value(wafRes),
        flood: value(flRes),
        accessSummary: value(accRes),
        autoban: value(abRes),
        rootFactor: value(factorRes),
      }
    },
  )
  const ssh = data?.ssh ?? null
  const overview = data?.overview ?? null
  const firewall = data?.firewall ?? null
  const waf = data?.waf ?? null
  const flood = data?.flood ?? null
  const accessSummary = data?.accessSummary ?? null
  const autoban = data?.autoban ?? null
  const rootFactor = data?.rootFactor ?? null

  const checks = useMemo<SecurityCheckItem[]>(() => {
    const list: SecurityCheckItem[] = []

    // What a switch protects, as the host runs it; a saved choice alone protects nothing.
    const add = (
      check: Pick<SecurityCheckItem, 'id' | 'title' | 'category' | 'route'>,
      state: RunningState,
      summary: Record<'running' | 'off' | 'unknown', string> & { readonly 'not-running'?: string },
      off: 'warn' | 'bad' = 'warn',
    ) => list.push({
      ...check,
      status: state === 'running' ? 'ok' : state === 'off' ? off : state === 'not-running' ? 'bad' : 'info',
      summary: summary[state] ?? t('states.savedNotRunning'),
      observed: state === 'unknown' ? null : state === 'running' ? t('common.enabled') : t('common.disabled'),
    })

    // sshd's effective settings, whichever file sets them.
    const signIn = ssh?.host?.signIn
    const rootLogin = signIn?.rootLogin
    list.push({
      id: 'ssh-password',
      title: t('xwhmSecurity.securityAdvisor.sshPasswordAuthentication'),
      category: 'ssh',
      status: !signIn ? 'info' : signIn.passwordAuth ? 'warn' : 'ok',
      summary: !signIn
        ? t('xwhmSecurity.securityAdvisor.hostSshObservationPendingUnavailable')
        : signIn.passwordAuth
          ? t('xwhmSecurity.securityAdvisor.passwordAuthenticationEnabledSshdPrefer')
          : t('xwhmSecurity.securityAdvisor.passwordAuthenticationDisabledKeybasedSsh'),
      observed: !signIn ? null : signIn.passwordAuth ? t('common.enabled') : t('common.disabled'),
      route: '/whm/security/ssh',
    })

    list.push({
      id: 'ssh-root',
      title: t('xwhmSecurity.securityAdvisor.sshRootLoginPolicy'),
      category: 'ssh',
      status: rootLogin === undefined ? 'info' : rootLogin === 'yes' ? 'bad' : 'ok',
      summary: rootLogin === undefined
        ? t('xwhmSecurity.securityAdvisor.rootLoginPolicyObservationUnavailable')
        : rootLogin === 'yes'
          ? t('xwhmSecurity.securityAdvisor.directRootPasswordSigninPermitted')
          : t('xwhmSecurity.securityAdvisor.directRootPasswordSigninRestricted'),
      observed: rootLogin === undefined ? null : `PermitRootLogin ${rootLogin}`,
      technical: true,
      route: '/whm/security/ssh',
    })

    add(
      {
        id: 'firewall-state',
        title: t('xwhmSecurity.securityAdvisor.hostFirewallNftables'),
        category: 'firewall',
        route: '/whm/security/firewall',
      },
      firewall ? runningState(firewall.enabled, readFirewall(firewall.observation)?.filtering) : 'unknown',
      {
        running: t('xwhmSecurity.securityAdvisor.firewallRulesetActiveCountRules', {
          count: formatNum(firewall?.rules.length ?? 0),
        }),
        off: t('xwhmSecurity.securityAdvisor.hostFirewallCurrentlyDisabled'),
        'not-running': t('xwhmSecurity.securityAdvisor.firewallSavedNotLoaded'),
        unknown: t('xwhmSecurity.securityAdvisor.firewallStateUnavailable'),
      },
      'bad',
    )

    add(
      {
        id: 'ssh-autoban',
        title: t('xwhmSecurity.securityAdvisor.sshIntrusionAutoban'),
        category: 'ssh',
        route: '/whm/security/intrusion',
      },
      autoban?.policy ? autobanState[autoban.enforcement] : 'unknown',
      {
        running: t('xwhmSecurity.securityAdvisor.autobanEnabledFailuresFailuresThreshold', {
          failures: formatNum(autoban?.policy?.failures ?? 0),
        }),
        off: t('xwhmSecurity.securityAdvisor.sshBruteforceAutobanDisabled'),
        'not-running': t('xwhmSecurity.securityAdvisor.autobanSavedNotLoaded'),
        unknown: t('xwhmSecurity.securityAdvisor.sshAutobanStatusUnavailable'),
      },
    )

    add(
      {
        id: 'flood-protection',
        title: t('xwhmSecurity.securityAdvisor.kernelFloodRateProtection'),
        category: 'flood',
        route: '/whm/security/flood',
      },
      hasFloodState(flood) ? floodRunning(flood) : 'unknown',
      {
        running: t('xwhmSecurity.securityAdvisor.connectionRateLimitsActiveNftables'),
        off: t('xwhmSecurity.securityAdvisor.floodProtectionDisabledEnableConnection'),
        'not-running': t('xwhmSecurity.securityAdvisor.floodSavedNotLoaded'),
        unknown: t('xwhmSecurity.securityAdvisor.floodProtectionStatusUnavailable'),
      },
    )

    const wafSeen = waf?.observation
    add(
      {
        id: 'waf-modsecurity',
        title: t('xwhmSecurity.securityAdvisor.webApplicationFirewallModsecurity'),
        category: 'waf',
        route: '/whm/security/waf',
      },
      waf?.policy ? runningState(waf.policy.modsecurity, wafSeen?.active.modsecurity) : 'unknown',
      {
        running: wafSeen?.active.engine === 'DetectionOnly'
          ? t('xwhmSecurity.securityAdvisor.modsecurityDetectsOnly')
          : t('xwhmSecurity.securityAdvisor.modsecurityWafFilteringEnabled'),
        off: t('xwhmSecurity.securityAdvisor.modsecurityCurrentlyDisabledWafPolicy'),
        'not-running': wafSeen?.modsecurity?.message
          ? t('xwhmSecurity.waf.savedOnNotRunning', { reason: wafSeen.modsecurity.message })
          : undefined,
        unknown: t('xwhmSecurity.securityAdvisor.wafStateUnavailable'),
      },
    )

    // Every sign-in may keep a password alone: a second factor is recommended, never required.
    if (rootFactor) {
      list.push({
        id: 'administrator-second-factor',
        title: t('xwhmSecurity.securityAdvisor.administratorSecondFactor'),
        category: 'access',
        status: rootFactor.secondFactor ? 'ok' : 'warn',
        summary: rootFactor.secondFactor
          ? t('xwhmSecurity.securityAdvisor.administratorHasSecondFactor')
          : t('xwhmSecurity.securityAdvisor.administratorHasNoSecondFactor'),
        observed: rootFactor.secondFactor ? t('common.enabled') : t('common.disabled'),
        route: '/whm/security/sign-in',
      })
    }

    const allowCount =
      (accessSummary?.listeners.xpanel ?? 0) +
      (accessSummary?.listeners.xwhm ?? 0) +
      (accessSummary?.listeners.xmail ?? 0)
    list.push({
      id: 'panel-access',
      title: t('xwhmSecurity.securityAdvisor.panelAccessSecretEntrance'),
      category: 'access',
      status:
        accessSummary?.state === 'invalid'
          ? 'bad'
          : accessSummary && (accessSummary.entrancePath || allowCount > 0)
            ? 'ok'
            : 'info',
      summary:
        accessSummary?.state === 'invalid'
          ? t('xwhmSecurity.securityAdvisor.savedPanelAccessConfigurationRequires')
          : accessSummary?.entrancePath || allowCount > 0
            ? t('xwhmSecurity.securityAdvisor.entranceGateIpAllowlistConfigured', {
                count: formatNum(allowCount),
              })
            : t('xwhmSecurity.securityAdvisor.allPanelListenersCurrentlyOpen'),
      observed: accessSummary ? `xWHM:${formatNum(accessSummary.listeners.xwhm)}` : null,
      technical: true,
      route: '/whm/security/panel-access',
    })

    const obsLimits = overview?.hostSample?.observedLimits
    list.push({
      id: 'account-isolation',
      title: t('xwhmSecurity.securityAdvisor.accountCgroupKernelIsolation'),
      category: 'isolation',
      status:
        obsLimits?.status === 'verified'
          ? 'ok'
          : obsLimits?.status === 'gaps'
            ? 'warn'
            : 'info',
      summary:
        obsLimits?.status === 'verified'
          ? t('xwhmSecurity.securityAdvisor.allCheckedAccountsCountPass', {
              count: formatNum(obsLimits.checkedAccounts),
            })
          : obsLimits?.status === 'gaps'
            ? t('xwhmSecurity.securityAdvisor.resourceLimitGapsDetectedGaps', {
                gaps: obsLimits.gaps.join(', '),
              })
            : t('xwhmSecurity.securityAdvisor.inspectPeraccountCgroupUidShell'),
      observed: obsLimits?.status ?? null,
      route: '/whm/security/isolation',
    })

    // What needs attention stands first, as on the dashboard; the sort keeps the order inside each part.
    return list.sort((a, b) => URGENCY[a.status] - URGENCY[b.status])
  }, [ssh, overview, firewall, waf, flood, accessSummary, autoban, rootFactor, t, formatNum])

  const filtered = useMemo(() => {
    if (statusFilter === 'all') return checks
    return checks.filter((c) => c.status === statusFilter)
  }, [checks, statusFilter])

  const counts = useMemo(
    () => ({
      ok: checks.filter((c) => c.status === 'ok').length,
      warn: checks.filter((c) => c.status === 'warn').length,
      bad: checks.filter((c) => c.status === 'bad').length,
    }),
    [checks],
  )

  const columns = useMemo<DataTableColumn<SecurityCheckItem>[]>(
    () => [
      {
        id: 'title',
        header: t('xwhmSecurity.securityAdvisor.securityControl'),
        sortValue: (row) => row.title,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.title}</span>
            <span className="text-[13px] text-text-2">{row.summary}</span>
          </div>
        ),
      },
      {
        id: 'observed',
        header: t('xwhmSecurity.securityAdvisor.observed'),
        mobileRole: 'secondary',
        cell: (row) =>
          row.observed ? (
            <span className={`text-[13px] text-text-2 ${row.technical ? 'font-mono' : ''}`.trim()}>
              <bdi dir={row.technical ? 'ltr' : undefined}>{row.observed}</bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'status',
        header: t('xwhmSecurity.securityAdvisor.posture'),
        sortValue: (row) => row.status,
        mobileRole: 'metric',
        className: 'sm:w-44',
        cell: (row) => {
          const tone: StatusTone = row.status
          const label =
            row.status === 'ok'
              ? t('xwhmSecurity.common.protected')
              : row.status === 'warn'
                ? t('xwhmSecurity.securityAdvisor.review')
                : row.status === 'bad'
                  ? t('xwhmSecurity.securityAdvisor.actionNeeded')
                  : t('xwhmSecurity.securityAdvisor.informational')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [t],
  )

  const checkActions: readonly RowAction<SecurityCheckItem>[] = [
    {
      id: 'open',
      action: (row) => row.route && (
        <Link
          to={row.route}
          className="ds-btn ds-btn--secondary ds-btn--sm inline-flex items-center gap-1.5 whitespace-nowrap no-underline"
        >
          <span>{t('xwhmSecurity.securityAdvisor.open')}</span>
          <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
        </Link>
      ),
    },
  ]

  const overallTone: StatusTone = counts.bad > 0 ? 'bad' : counts.warn > 0 ? 'warn' : 'ok'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        // Nothing is counted before the checks ran: a zero would read as a verdict.
        loading ? (
          <StatusBadge tone="neutral" label={t('xwhmSecurity.securityAdvisor.checksRunning')} />
        ) : !data ? (
          <StatusBadge tone="neutral" label={t('xwhmSecurity.common.unverified')} />
        ) : (
          <StatusBadge
            tone={overallTone}
            label={t('xwhmSecurity.securityAdvisor.okProtectedAttentionAttention', {
              ok: formatNum(counts.ok),
              attention: formatNum(counts.warn + counts.bad),
            })}
          />
        )
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.common.checkAgain'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      <DataTable
        rows={filtered}
        columns={columns}
        rowActions={checkActions}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.title}
        searchPlaceholder={t('xwhmSecurity.securityAdvisor.searchSecurityChecks')}
        searchMatcher={(row, q) =>
          row.title.toLowerCase().includes(q) || row.summary.toLowerCase().includes(q)
        }
        toolbarExtra={
          <Select
            value={statusFilter}
            onValueChange={setStatusFilter}
            ariaLabel={t('xwhmSecurity.securityAdvisor.filterPosture')}
            options={[
              { value: 'all', label: t('xwhmSecurity.securityAdvisor.allChecks') },
              { value: 'bad', label: t('xwhmSecurity.securityAdvisor.actionNeeded') },
              { value: 'warn', label: t('xwhmSecurity.securityAdvisor.review') },
              { value: 'ok', label: t('xwhmSecurity.common.protected') },
              { value: 'info', label: t('xwhmSecurity.securityAdvisor.informational') },
            ]}
          />
        }
      />
    </SecurityPageShell>
  )
}
