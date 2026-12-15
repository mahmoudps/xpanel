import { useCallback, useEffect, useMemo, useState } from 'react'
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
import { useSecurityText } from './i18n.ts'
import { SecurityPageShell } from './shared.tsx'
import type { SecurityCheckItem, WorkspacePageProps } from './types.ts'

interface SecurityWorkspaceResp {
  readonly checkedAt: string
  readonly configuration: {
    readonly state: string
    readonly panelPort?: number
    readonly sshPort?: number
    readonly engine?: string
  }
  readonly checks: readonly {
    readonly id: string
    readonly state: 'observed-ok' | 'attention' | 'unavailable'
    readonly value: string | null
  }[]
}

interface OverviewResp {
  readonly hostSample: {
    readonly observedLimits?: {
      readonly status: 'verified' | 'gaps' | 'unavailable'
      readonly checkedAccounts: number
      readonly gaps: readonly string[]
    }
    readonly nginxTest?: { readonly ok: boolean }
    readonly apacheTest?: { readonly ok: boolean }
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
  const { text, formatNum } = useSecurityText()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>(null)
  const [statusFilter, setStatusFilter] = useState<string>('all')

  const [secWs, setSecWs] = useState<SecurityWorkspaceResp | null>(null)
  const [overview, setOverview] = useState<OverviewResp | null>(null)
  const [firewall, setFirewall] = useState<FirewallResp | null>(null)
  const [waf, setWaf] = useState<WafResp | null>(null)
  const [flood, setFlood] = useState<FloodResp | null>(null)
  const [accessSummary, setAccessSummary] = useState<AccessSummaryResp | null>(null)
  const [autoban, setAutoban] = useState<SshAutobanResp | null>(null)

  const loadData = useCallback(async () => {
    setLoading(true)
    setError(null)
    const [wsRes, ovRes, fwRes, wafRes, flRes, accRes, abRes] = await Promise.allSettled([
      apiGet<SecurityWorkspaceResp>('/api/security/workspace'),
      apiGet<OverviewResp>('/api/server/overview'),
      apiGet<FirewallResp>('/api/firewall'),
      apiGet<WafResp>('/api/server/sec/waf'),
      apiGet<FloodResp>('/api/server/sec/flood'),
      apiGet<AccessSummaryResp>('/api/server/security/access-summary'),
      apiGet<SshAutobanResp>('/api/server/sec/ssh-autoban'),
    ])
    if (wsRes.status === 'fulfilled') setSecWs(wsRes.value)
    else if (ovRes.status === 'rejected') setError(wsRes.reason)
    if (ovRes.status === 'fulfilled') setOverview(ovRes.value)
    if (fwRes.status === 'fulfilled') setFirewall(fwRes.value)
    if (wafRes.status === 'fulfilled') setWaf(wafRes.value)
    if (flRes.status === 'fulfilled') setFlood(flRes.value)
    if (accRes.status === 'fulfilled') setAccessSummary(accRes.value)
    if (abRes.status === 'fulfilled') setAutoban(abRes.value)
    setLoading(false)
  }, [])

  useEffect(() => {
    void loadData()
  }, [loadData])

  const checks = useMemo<SecurityCheckItem[]>(() => {
    const list: SecurityCheckItem[] = []

    // SSH checks from /api/security/workspace
    const sshMap = new Map((secWs?.checks ?? []).map((c) => [c.id, c]))
    const sshSvc = sshMap.get('ssh-service')
    const sshPwd = sshMap.get('ssh-password')
    const sshRoot = sshMap.get('ssh-root-login')

    list.push({
      id: 'ssh-password',
      title: text('SSH password authentication', 'المصادقة بكلمة المرور عبر SSH'),
      category: 'ssh',
      status: sshPwd?.state === 'observed-ok' ? 'ok' : sshPwd?.state === 'attention' ? 'warn' : 'info',
      summary:
        sshPwd?.state === 'observed-ok'
          ? text('Password authentication is disabled; key-based SSH is enforced.', 'تم تعطيل تسجيل الدخول بكلمة مرور؛ المصادقة بالمفتاح مفعّلة.')
          : sshPwd?.state === 'attention'
            ? text('Password authentication is enabled on sshd. Prefer SSH keys.', 'المصادقة بكلمة مرور مفعّلة على sshd. يُفضّل الاقتصار على المفاتيح.')
            : text('Host SSH observation pending or unavailable.', 'ملاحظة SSH من المضيف قيد الانتظار أو غير متاحة.'),
      observed: sshPwd?.value ?? (sshSvc?.value ?? null),
      route: '/whm/security/ssh',
    })

    list.push({
      id: 'ssh-root',
      title: text('SSH root login policy', 'سياسة دخول root عبر SSH'),
      category: 'ssh',
      status: sshRoot?.state === 'observed-ok' ? 'ok' : sshRoot?.state === 'attention' ? 'bad' : 'info',
      summary:
        sshRoot?.state === 'observed-ok'
          ? text('Direct root password sign-in is restricted.', 'تم تقييد دخول root المباشر بكلمة المرور.')
          : sshRoot?.state === 'attention'
            ? text('Direct root password sign-in is permitted; restrict to prohibit-password or no.', 'دخول root بكلمة مرور مسموح به؛ يُنصح بتقييده.')
            : text('Root login policy observation unavailable.', 'ملاحظة سياسة دخول root غير متاحة.'),
      observed: sshRoot?.value ?? null,
      route: '/whm/security/ssh',
    })

    list.push({
      id: 'firewall-state',
      title: text('Host firewall (nftables)', 'جدار الحماية (nftables)'),
      category: 'firewall',
      status: firewall?.enabled ? 'ok' : firewall ? 'bad' : 'info',
      summary: firewall?.enabled
        ? text('Firewall ruleset is active ({count} rules).', 'قواعد جدار الحماية نشطة ({count} قاعدة).', {
            count: formatNum(firewall.rules.length),
          })
        : firewall
          ? text('Host firewall is currently disabled.', 'جدار الحماية معطّل حاليًا على الخادم.')
          : text('Firewall state unavailable.', 'حالة جدار الحماية غير متاحة.'),
      observed: firewall ? (firewall.enabled ? 'enabled' : 'disabled') : null,
      route: '/whm/security/firewall',
    })

    list.push({
      id: 'ssh-autoban',
      title: text('SSH intrusion auto-ban', 'الحظر التلقائي لتسلل SSH'),
      category: 'ssh',
      status: autoban?.policy?.enabled ? 'ok' : autoban ? 'warn' : 'info',
      summary: autoban?.policy?.enabled
        ? text('Auto-ban is enabled ({failures} failures threshold).', 'الحظر التلقائي مفعّل (عتبة {failures} محاولة فاشلة).', {
            failures: formatNum(autoban.policy.failures),
          })
        : autoban
          ? text('SSH brute-force auto-ban is disabled.', 'الحظر التلقائي لمحاولات SSH الفاشلة معطّل.')
          : text('SSH auto-ban status unavailable.', 'حالة الحظر التلقائي غير متاحة.'),
      observed: autoban ? `${formatNum(autoban.banned.length)} banned` : null,
      route: '/whm/security/intrusion',
    })

    list.push({
      id: 'flood-protection',
      title: text('Kernel flood & rate protection', 'الحماية من الإغراق ومعدل الاتصال'),
      category: 'flood',
      status: flood?.policy?.enabled ? 'ok' : flood ? 'warn' : 'info',
      summary: flood?.policy?.enabled
        ? text('Connection and rate limits are active in nftables.', 'حدود الاتصال ومعدل الطلبات نشطة في nftables.')
        : flood
          ? text('Flood protection is disabled; enable connection rate caps.', 'الحماية من الإغراق معطلة؛ فعّل حدود معدل الاتصال.')
          : text('Flood protection status unavailable.', 'حالة الحماية من الإغراق غير متاحة.'),
      observed: flood?.policy ? (flood.policy.enabled ? 'enabled' : 'disabled') : null,
      route: '/whm/security/flood',
    })

    list.push({
      id: 'waf-modsecurity',
      title: text('Web application firewall (ModSecurity)', 'جدار حماية تطبيقات الويب (ModSecurity)'),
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
          ? text('ModSecurity policy enabled, awaiting host connector verification.', 'سياسة ModSecurity مفعّلة وبانتظار التحقق من موصل المضيف.')
          : text('ModSecurity WAF filtering is enabled.', 'تصفية جدار حماية تطبيقات الويب مفعّلة.')
        : waf
          ? text('ModSecurity is currently disabled in WAF policy.', 'ModSecurity معطّل حاليًا في سياسة WAF.')
          : text('WAF state unavailable.', 'حالة WAF غير متاحة.'),
      observed: waf?.policy ? (waf.policy.modsecurity ? 'on' : 'off') : null,
      route: '/whm/security/waf',
    })

    const allowCount =
      (accessSummary?.listeners.xpanel ?? 0) +
      (accessSummary?.listeners.xwhm ?? 0) +
      (accessSummary?.listeners.xmail ?? 0)
    list.push({
      id: 'panel-access',
      title: text('Panel access & secret entrance', 'الوصول إلى اللوحة والمدخل السري'),
      category: 'access',
      status:
        accessSummary?.state === 'invalid'
          ? 'bad'
          : accessSummary && (accessSummary.entrancePath || allowCount > 0)
            ? 'ok'
            : 'info',
      summary:
        accessSummary?.state === 'invalid'
          ? text('Saved panel access configuration requires review.', 'إعدادات الوصول إلى اللوحة المحفوظة تتطلب مراجعة.')
          : accessSummary?.entrancePath || allowCount > 0
            ? text('Entrance gate or IP allowlist configured ({count} allowlist rules).', 'تم تكوين بوابة دخول أو قائمة سماح IP ({count} قاعدة).', {
                count: formatNum(allowCount),
              })
            : text('All panel listeners are currently open without IP allowlist or secret entrance.', 'جميع منافذ اللوحة مفتوحة حاليًا دون قائمة سماح أو مدخل سري.'),
      observed: accessSummary ? `xWHM:${formatNum(accessSummary.listeners.xwhm)}` : null,
      route: '/whm/security/panel-access',
    })

    const obsLimits = overview?.hostSample?.observedLimits
    list.push({
      id: 'account-isolation',
      title: text('Account cgroup & kernel isolation', 'عزل الحسابات عبر cgroup والنواة'),
      category: 'isolation',
      status:
        obsLimits?.status === 'verified'
          ? 'ok'
          : obsLimits?.status === 'gaps'
            ? 'warn'
            : 'info',
      summary:
        obsLimits?.status === 'verified'
          ? text('All checked accounts ({count}) pass cgroup resource boundaries.', 'اجتازت جميع الحسابات المفحوصة ({count}) حدود العزل.', {
              count: formatNum(obsLimits.checkedAccounts),
            })
          : obsLimits?.status === 'gaps'
            ? text('Resource limit gaps detected: {gaps}', 'تم رصد فجوات في حدود الموارد: {gaps}', {
                gaps: obsLimits.gaps.join(', '),
              })
            : text('Inspect per-account cgroup, UID, and shell jail posture.', 'افحص عزل cgroup ومعرّف المستخدم وحبس الصدفة لكل حساب.'),
      observed: obsLimits?.status ?? null,
      route: '/whm/security/isolation',
    })

    return list
  }, [secWs, overview, firewall, waf, flood, accessSummary, autoban, text, formatNum])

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
        header: text('Security control', 'ضابط الأمان'),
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
        header: text('Observed', 'المرصود'),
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
        header: text('Posture', 'الحالة'),
        sortValue: (row) => row.status,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone = row.status
          const label =
            row.status === 'ok'
              ? text('Protected', 'محمي')
              : row.status === 'warn'
                ? text('Review', 'للمراجعة')
                : row.status === 'bad'
                  ? text('Action needed', 'إجراء مطلوب')
                  : text('Informational', 'معلوماتي')
          return <StatusBadge tone={tone} label={label} />
        },
      },
      {
        id: 'actions',
        header: text('Remediation', 'المعالجة'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) =>
          row.route ? (
            <div className="flex justify-end">
              <Link
                to={row.route}
                className="ds-btn ds-btn--secondary ds-btn--sm inline-flex items-center gap-1.5 no-underline"
              >
                <span>{text('Open', 'فتح')}</span>
                <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
              </Link>
            </div>
          ) : null,
      },
    ],
    [text],
  )

  const overallTone: StatusTone = counts.bad > 0 ? 'bad' : counts.warn > 0 ? 'warn' : 'ok'

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        <StatusBadge
          tone={overallTone}
          label={text('{ok} protected · {attention} attention', '{ok} محمي · {attention} يحتاج انتباهًا', {
            ok: formatNum(counts.ok),
            attention: formatNum(counts.warn + counts.bad),
          })}
        />
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Check again', 'إعادة الفحص'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      <DataTable
        rows={filtered}
        columns={columns}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.title}
        searchPlaceholder={text('Search security checks...', 'ابحث في فحوصات الأمان...')}
        searchMatcher={(row, q) =>
          row.title.toLowerCase().includes(q) || row.summary.toLowerCase().includes(q)
        }
        toolbarExtra={
          <Select
            value={statusFilter}
            onValueChange={setStatusFilter}
            ariaLabel={text('Filter by posture', 'تصفية حسب الحالة')}
            options={[
              { value: 'all', label: text('All checks', 'جميع الفحوصات') },
              { value: 'bad', label: text('Action needed', 'إجراء مطلوب') },
              { value: 'warn', label: text('Review', 'للمراجعة') },
              { value: 'ok', label: text('Protected', 'محمي') },
              { value: 'info', label: text('Informational', 'معلوماتي') },
            ]}
          />
        }
      />
    </SecurityPageShell>
  )
}
