import { useMemo, useState } from 'react'
import { ArrowRight, RefreshCw } from 'lucide-react'
import { Link } from 'react-router'
import {
  Bdi,
  DataTable,
  Select,
  StatusBadge,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import type { SecurityCheckItem, WorkspacePageProps } from './types.ts'
import './messages.ts'

interface SshResp {
  readonly settings: {
    readonly passwordAuth: boolean
    readonly rootLogin: string
  }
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
  readonly blockPing: boolean
  readonly rules: readonly unknown[]
}

interface WafResp {
  readonly policy: { readonly modsecurity: boolean; readonly requestsPerSecond: number | null } | null
  readonly observation?: { readonly active?: { readonly modsecurity?: boolean | null } }
}

interface FloodResp {
  readonly policy: { readonly enabled: boolean } | null
}

interface AccessSummaryResp {
  readonly state: 'read' | 'invalid'
  readonly entrancePath: string | null
  readonly listeners: { readonly xpanel: number; readonly xwhm: number; readonly xmail: number }
}

interface SshAutobanResp {
  readonly policy: { readonly enabled: boolean; readonly failures: number } | null
  readonly banned: readonly unknown[]
}

export function SecurityAdvisorPage(props: WorkspacePageProps) {
  const { t, formatNum } = useSecurityText()

  const [statusFilter, setStatusFilter] = useState<string>('all')

  const { data, loading, error, reload: loadData } = useLiveResource(
    async (signal) => {
      const [sshRes, ovRes, fwRes, wafRes, flRes, accRes, abRes] = await Promise.allSettled([
        apiGet<SshResp>('/api/server/ssh', { signal }),
        apiGet<OverviewResp>('/api/server/overview', { signal }),
        apiGet<FirewallResp>('/api/firewall', { signal }),
        apiGet<WafResp>('/api/server/sec/waf', { signal }),
        apiGet<FloodResp>('/api/server/sec/flood', { signal }),
        apiGet<AccessSummaryResp>('/api/server/security/access-summary', { signal }),
        apiGet<SshAutobanResp>('/api/server/sec/ssh-autoban', { signal }),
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

  const checks = useMemo<SecurityCheckItem[]>(() => {
    const list: SecurityCheckItem[] = []

    // The sshd settings the panel applies (/api/server/ssh).
    const passwordAuth = ssh?.settings.passwordAuth
    const rootLogin = ssh?.settings.rootLogin

    list.push({
      id: 'ssh-password',
      title: t('xwhmSecurity.securityAdvisor.sshPasswordAuthentication'),
      category: 'ssh',
      status: passwordAuth === false ? 'ok' : passwordAuth === true ? 'warn' : 'info',
      summary:
        passwordAuth === false
          ? t('xwhmSecurity.securityAdvisor.passwordAuthenticationDisabledKeybasedSsh')
          : passwordAuth === true
            ? t('xwhmSecurity.securityAdvisor.passwordAuthenticationEnabledSshdPrefer')
            : t('xwhmSecurity.securityAdvisor.hostSshObservationPendingUnavailable'),
      observed: passwordAuth === undefined ? null : passwordAuth ? 'yes' : 'no',
      route: '/whm/security/ssh',
    })

    list.push({
      id: 'ssh-root',
      title: t('xwhmSecurity.securityAdvisor.sshRootLoginPolicy'),
      category: 'ssh',
      status: rootLogin === undefined ? 'info' : rootLogin === 'yes' ? 'bad' : 'ok',
      summary:
        rootLogin !== undefined && rootLogin !== 'yes'
          ? t('xwhmSecurity.securityAdvisor.directRootPasswordSigninRestricted')
          : rootLogin === 'yes'
            ? t('xwhmSecurity.securityAdvisor.directRootPasswordSigninPermitted')
            : t('xwhmSecurity.securityAdvisor.rootLoginPolicyObservationUnavailable'),
      observed: rootLogin ?? null,
      route: '/whm/security/ssh',
    })

    list.push({
      id: 'firewall-state',
      title: t('xwhmSecurity.securityAdvisor.hostFirewallNftables'),
      category: 'firewall',
      status: firewall?.enabled ? 'ok' : firewall ? 'bad' : 'info',
      summary: firewall?.enabled
        ? t('xwhmSecurity.securityAdvisor.firewallRulesetActiveCountRules', {
            count: formatNum(firewall.rules.length),
          })
        : firewall
          ? t('xwhmSecurity.securityAdvisor.hostFirewallCurrentlyDisabled')
          : t('xwhmSecurity.securityAdvisor.firewallStateUnavailable'),
      observed: firewall ? (firewall.enabled ? 'enabled' : 'disabled') : null,
      route: '/whm/security/firewall',
    })

    list.push({
      id: 'ssh-autoban',
      title: t('xwhmSecurity.securityAdvisor.sshIntrusionAutoban'),
      category: 'ssh',
      status: autoban?.policy?.enabled ? 'ok' : autoban ? 'warn' : 'info',
      summary: autoban?.policy?.enabled
        ? t('xwhmSecurity.securityAdvisor.autobanEnabledFailuresFailuresThreshold', {
            failures: formatNum(autoban.policy.failures),
          })
        : autoban
          ? t('xwhmSecurity.securityAdvisor.sshBruteforceAutobanDisabled')
          : t('xwhmSecurity.securityAdvisor.sshAutobanStatusUnavailable'),
      observed: autoban ? `${formatNum(autoban.banned.length)} banned` : null,
      route: '/whm/security/intrusion',
    })

    list.push({
      id: 'flood-protection',
      title: t('xwhmSecurity.securityAdvisor.kernelFloodRateProtection'),
      category: 'flood',
      status: flood?.policy?.enabled ? 'ok' : flood ? 'warn' : 'info',
      summary: flood?.policy?.enabled
        ? t('xwhmSecurity.securityAdvisor.connectionRateLimitsActiveNftables')
        : flood
          ? t('xwhmSecurity.securityAdvisor.floodProtectionDisabledEnableConnection')
          : t('xwhmSecurity.securityAdvisor.floodProtectionStatusUnavailable'),
      observed: flood?.policy ? (flood.policy.enabled ? 'enabled' : 'disabled') : null,
      route: '/whm/security/flood',
    })

    list.push({
      id: 'waf-modsecurity',
      title: t('xwhmSecurity.securityAdvisor.webApplicationFirewallModsecurity'),
      category: 'waf',
      status: waf?.policy?.modsecurity
        ? waf.observation?.active?.modsecurity === false
          ? 'warn'
          : 'ok'
        : waf
          ? 'warn'
          : 'info',
      summary: waf?.policy?.modsecurity
        ? waf.observation?.active?.modsecurity === false
          ? t('xwhmSecurity.securityAdvisor.modsecurityPolicyEnabledAwaitingHost')
          : t('xwhmSecurity.securityAdvisor.modsecurityWafFilteringEnabled')
        : waf
          ? t('xwhmSecurity.securityAdvisor.modsecurityCurrentlyDisabledWafPolicy')
          : t('xwhmSecurity.securityAdvisor.wafStateUnavailable'),
      observed: waf?.policy ? (waf.policy.modsecurity ? 'on' : 'off') : null,
      route: '/whm/security/waf',
    })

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

    return list
  }, [ssh, overview, firewall, waf, flood, accessSummary, autoban, t, formatNum])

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
            <span className="font-mono text-[13px] text-text-2">
              <Bdi>{row.observed}</Bdi>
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
      {
        id: 'actions',
        header: t('xwhmSecurity.securityAdvisor.remediation'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) =>
          row.route ? (
            <div className="flex justify-end">
              <Link
                to={row.route}
                className="ds-btn ds-btn--secondary ds-btn--sm inline-flex items-center gap-1.5 no-underline"
              >
                <span>{t('xwhmSecurity.securityAdvisor.open')}</span>
                <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
              </Link>
            </div>
          ) : null,
      },
    ],
    [t],
  )

  const overallTone: StatusTone = counts.bad > 0 ? 'bad' : counts.warn > 0 ? 'warn' : 'ok'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        <StatusBadge
          tone={overallTone}
          label={t('xwhmSecurity.securityAdvisor.okProtectedAttentionAttention', {
            ok: formatNum(counts.ok),
            attention: formatNum(counts.warn + counts.bad),
          })}
        />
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
