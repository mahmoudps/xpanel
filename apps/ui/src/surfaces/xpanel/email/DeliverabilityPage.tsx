import { AlertCircle, AlertTriangle, CheckCircle2, CircleHelp, Eye, RefreshCw, Wrench } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Link, useSearchParams } from 'react-router'
import { Button } from '../../../components/Button.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { MailProtection } from './MailProtection.tsx'
import { MailReports } from './MailReports.tsx'
import { EmailPageShell, getErrorDetail, LtrCode } from './shared.tsx'
import type { DnsZoneItem, WorkspacePageProps } from './types.ts'
import './messages.ts'

const endpoint = '/api/account/mailx/deliverability'
const views = ['dns', 'protection', 'reports'] as const
const checks = ['spf', 'dkim', 'dmarc', 'ptr', 'mx'] as const
type Check = typeof checks[number]
type State = 'fail' | 'warn' | 'unknown' | 'pass'
const priority = { fail: 0, warn: 1, unknown: 2, unchecked: 3, pass: 4 }
const tone: Record<State | 'unchecked', StatusTone> = {
  fail: 'bad', warn: 'warn', unknown: 'neutral', unchecked: 'neutral', pass: 'ok',
}
const symbols = {
  fail: [AlertCircle, 'text-bad'], warn: [AlertTriangle, 'text-warn'],
  unknown: [CircleHelp, 'text-muted'], pass: [CheckCircle2, 'text-ok'],
} as const

interface Verdict {
  readonly state: State
  readonly cause: string
  readonly detail: string
}

interface Domain {
  readonly domain: string
  readonly mailboxes: number
  readonly zone: string | null
}

interface Result extends Partial<Record<Check, Verdict>> {
  readonly domain: string
}

interface Report {
  readonly checkedAt: string
  readonly timedOut: boolean
  readonly results: readonly Result[]
}

interface RepairReply {
  nativeApplied?: boolean
  provisioned?: { domain: string; spf: string; dkim: string; dmarc: string }[]
}

interface Observation {
  readonly checkedAt: string | null
  readonly revision: string
  readonly findings: readonly (Verdict & { check: Check })[]
}

interface Row extends Domain {
  readonly revision: string
  readonly observation?: Observation
  readonly state: State | 'unchecked'
  readonly canRepair: boolean
}

// The agent's fix URLs are server administration routes. Account owners get local guidance instead.
const guidance: Record<string, string> = {
  spf_missing: 'xpanelEmail.deliverability.guidance.spfMissing',
  spf_multiple: 'xpanelEmail.deliverability.guidance.spfMultiple',
  spf_fails: 'xpanelEmail.deliverability.guidance.spfFails',
  spf_not_authorized: 'xpanelEmail.deliverability.guidance.spfNotAuthorized',
  spf_not_decidable: 'xpanelEmail.deliverability.guidance.spfNotDecidable',
  dkim_missing: 'xpanelEmail.deliverability.guidance.dkimMissing',
  dkim_mismatch: 'xpanelEmail.deliverability.guidance.dkimMismatch',
  dkim_key_unknown: 'xpanelEmail.deliverability.guidance.dkimKeyUnknown',
  dmarc_missing: 'xpanelEmail.deliverability.guidance.dmarcMissing',
  dmarc_multiple: 'xpanelEmail.deliverability.guidance.dmarcMultiple',
  dmarc_invalid: 'xpanelEmail.deliverability.guidance.dmarcInvalid',
  dmarc_monitoring: 'xpanelEmail.deliverability.guidance.dmarcMonitoring',
  ptr_missing: 'xpanelEmail.deliverability.guidance.ptrMissing',
  ptr_not_confirmed: 'xpanelEmail.deliverability.guidance.ptrNotConfirmed',
  ptr_hostname_mismatch: 'xpanelEmail.deliverability.guidance.ptrHostnameMismatch',
  mx_missing: 'xpanelEmail.deliverability.guidance.mxMissing',
  mx_elsewhere: 'xpanelEmail.deliverability.guidance.mxElsewhere',
  no_server_address: 'xpanelEmail.deliverability.guidance.noServerAddress',
  lookup_timeout: 'xpanelEmail.deliverability.guidance.lookupTimeout',
  lookup_failed: 'xpanelEmail.deliverability.guidance.lookupFailed',
}

export function inspectResults(targets: readonly Pick<Row, 'domain' | 'revision'>[], report: Report) {
  const inspected = new Map<string, Observation>()
  const byDomain = new Map<string, Result | undefined>()
  for (const result of Array.isArray(report?.results) ? report.results : []) {
    if (typeof result?.domain !== 'string') continue
    const name = result.domain.toLowerCase()
    byDomain.set(name, byDomain.has(name) ? undefined : result)
  }
  const checkedAt = typeof report?.checkedAt === 'string' && Number.isFinite(Date.parse(report.checkedAt))
    ? report.checkedAt : null
  for (const { domain, revision } of targets) {
    const result = byDomain.get(domain.toLowerCase())
    const findings = checks.map(check => {
      const item = result?.[check]
      if (item && typeof item.cause === 'string' && typeof item.detail === 'string') {
        const { state, cause, detail } = item
        if (state === 'pass' && cause === 'ok' && checkedAt) return { check, state, cause, detail }
        if (['fail', 'warn', 'unknown'].includes(state) && cause !== 'ok') return { check, state, cause, detail }
      }
      return { check, state: 'unknown' as const, cause: '', detail: '' }
    })
    findings.sort((a, b) => priority[a.state] - priority[b.state])
    inspected.set(domain, { checkedAt: result ? checkedAt : null, revision, findings })
  }
  return inspected
}

function bare(name: string) {
  return name.toLowerCase().replace(/\.$/, '')
}

function recordHost(name: string, base: string) {
  const owner = bare(name)
  if (owner === '@') return base
  return owner === base || owner.endsWith('.' + base) || name.endsWith('.') ? owner : owner + '.' + base
}

// A parent zone can also hold unrelated domains and multiple DKIM selectors.
export function authenticationRecords(domain: string, zone?: DnsZoneItem) {
  if (!zone) return []
  const base = bare(zone.name)
  const name = bare(domain)
  return zone.records.flatMap(record => {
    if (record.type !== 'TXT') return []
    const host = recordHost(record.name, base)
    const value = record.content
    const label = host === name && /^v=spf1\b/i.test(value) ? 'SPF'
      : host === '_dmarc.' + name && /^v=dmarc1\b/i.test(value) ? 'DMARC'
        : host.endsWith('._domainkey.' + name) && /(?:^|;)\s*p\s*=/i.test(value) ? 'DKIM' : null
    return label ? [{ id: record.id, label, host, value }] : []
  })
}

export function supportsRepair(observation: Observation | undefined, zone: DnsZoneItem | undefined) {
  if (!observation?.checkedAt) return false
  const dkim = observation.findings.find(item => item.check === 'dkim')
  if (!dkim || dkim.state === 'unknown') return false
  const base = zone ? bare(zone.name) : ''
  const saved = (name: string) => zone?.records.filter(record =>
    record.type === 'TXT' && recordHost(record.name, base) === name) ?? []
  return observation.findings.some(item => item.state === 'fail' && (
    (item.check === 'dkim' && ['dkim_missing', 'dkim_mismatch'].includes(item.cause))
    || (item.check === 'spf' && item.cause === 'spf_missing' && !saved(base).some(r => /^v=spf1/i.test(r.content)))
    || (item.check === 'dmarc' && item.cause === 'dmarc_missing' && !saved('_dmarc.' + base).length)
  ))
}

export function repairConfirmed(domains: readonly string[], reply: RepairReply) {
  const entries = reply?.provisioned
  return domains.length > 0 && reply?.nativeApplied === true && Array.isArray(entries)
    && entries.length === domains.length && domains.every(domain => entries.some(row =>
      row?.domain === domain && [row.spf, row.dkim, row.dmarc].every(value => typeof value === 'string' && value.trim())))
}

export function DeliverabilityPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [params, setParams] = useSearchParams()
  const [observations, setObservations] = useState(new Map<string, Observation>())
  const [inspecting, setInspecting] = useState<string | null>(null)
  const [pending, setPending] = useState<readonly Row[]>([])
  const [progress, setProgress] = useState<{ done: number; total: number; batch: readonly Row[] } | null>(null)
  const [notice, setNotice] = useState<{ kind: 'saved' | 'error'; message: string } | null>(null)
  const [timedOut, setTimedOut] = useState(false)
  const [repairing, setRepairing] = useState(false)
  const request = useRef<AbortController | null>(null)
  useEffect(() => () => request.current?.abort(), [])

  const { data, loading, error, stale, reload } = useLiveResource(async signal => {
    const [accountRes, dns] = await Promise.allSettled([
      apiGet<{ domains: Domain[]; maxCheck: number }>(endpoint, { signal }),
      apiGet<{ zones: DnsZoneItem[] }>('/api/dns/zones', { signal }),
    ])
    if (accountRes.status === 'rejected') throw accountRes.reason
    const account = accountRes.value
    if (!Array.isArray(account?.domains) || !Number.isSafeInteger(account.maxCheck) || account.maxCheck < 1) {
      throw new Error(t('xpanelEmail.deliverability.domainListUnavailable'))
    }
    const zones = dns.status === 'fulfilled' && Array.isArray(dns.value?.zones)
      ? new Map(dns.value.zones.map(zone => [bare(zone.name), zone]))
      : null
    // Without DNS access (refused or host-gated) the saved records are not offered; any other failure is shown.
    const dnsFailure = dns.status === 'rejected'
      && !(dns.reason instanceof ApiError && (dns.reason.status === 403 || dns.reason.hostGated))
      ? getErrorDetail(dns.reason, t('states.errorDefaultBody'))
      : null
    return { ...account, zones, dnsFailure }
  })
  const rows = useMemo<Row[]>(() => {
    if (!data || stale) return []
    return data.domains.map(row => {
      const zone = row.zone ? data.zones?.get(bare(row.zone)) : undefined
      const revision = JSON.stringify([row.zone, zone?.revision ?? zone?.serial])
      const previous = observations.get(row.domain)
      const observation = previous?.revision === revision ? previous : undefined
      return {
        ...row,
        revision,
        observation,
        state: observation?.findings[0]?.state ?? 'unchecked' as const,
        canRepair: !!data.zones && (!row.zone || !!zone && bare(zone.name) === bare(row.domain))
          && supportsRepair(observation, zone),
      }
    }).sort((a, b) => priority[a.state] - priority[b.state])
  }, [data, observations, stale])
  const active = rows.find(row => row.domain === inspecting)
  const zone = active?.zone ? data?.zones?.get(bare(active.zone)) : undefined
  const records = active ? authenticationRecords(active.domain, zone) : []
  const busy = repairing || !!progress

  const clearResults = (targets: readonly Row[]) => {
    setObservations(previous => {
      const next = new Map(previous)
      for (const row of targets) next.delete(row.domain)
      return next
    })
  }

  const checkDomains = async (targets: readonly Row[]) => {
    if (busy || request.current || !data || stale || !targets.length) return
    const controller = new AbortController()
    request.current = controller
    setNotice(null)
    setTimedOut(false)
    clearResults(targets)
    try {
      for (let start = 0; start < targets.length; start += data.maxCheck) {
        const batch = targets.slice(start, start + data.maxCheck)
        setProgress({ done: start, total: targets.length, batch })
        const report = await apiPost<Report>(endpoint, { domains: batch.map(row => row.domain) }, { signal: controller.signal })
        if (controller.signal.aborted) return
        const results = inspectResults(batch, report)
        setObservations(previous => new Map([...previous, ...results]))
        if (report?.timedOut) setTimedOut(true)
      }
    } catch (err) {
      if (!controller.signal.aborted) {
        const detail = getErrorDetail(err, t('xpanelEmail.deliverability.dnsChecksStoppedRetryUnchecked'))
        setNotice({ kind: 'error', message: detail.message })
      }
    } finally {
      request.current = null
      setProgress(null)
    }
  }

  const review = (targets: readonly Row[]) => {
    if (busy) return
    const eligible = targets.filter(row => row.canRepair)
    if (!eligible.length || eligible.length > 500) {
      pushToast({ tone: 'warn', title: eligible.length
        ? t('xpanelEmail.deliverability.chooseUp500Domains')
        : t('xpanelEmail.deliverability.noSelectedDomainHasDns') })
      return
    }
    setPending(eligible)
  }

  const apply = async () => {
    if (busy || stale || !pending.length || pending.some(target =>
      !rows.some(row => row.domain === target.domain && row.revision === target.revision && row.canRepair))) {
      throw new Error(t('xpanelEmail.deliverability.domainListDnsDataChanged'))
    }
    setRepairing(true)
    setNotice(null)
    setTimedOut(false)
    const domains = pending.map(row => row.domain)
    try {
      const response = await apiPost<RepairReply>('/api/dns/email-auth/batch', { domains })
      if (!repairConfirmed(domains, response)) {
        throw new ApiError(200, t('xpanelEmail.deliverability.serverDidNotConfirmEvery'), { unknownOutcome: true })
      }
      setNotice({ kind: 'saved', message: t('xpanelEmail.deliverability.dnsRecordsSavedCheckPublic') })
    } finally {
      clearResults(pending)
      await reload()
      setRepairing(false)
    }
  }

  const label = {
    fail: t('common.failed'),
    warn: t('xpanelEmail.deliverability.review'),
    unknown: t('xpanelEmail.deliverability.incomplete'),
    unchecked: t('xpanelEmail.deliverability.unchecked'),
    pass: t('xpanelEmail.deliverability.passed'),
  }
  const filters = [
    { value: 'all', label: t('xpanelEmail.deliverability.allDomains'), match: (_row: Row) => true },
    { value: 'review', label: t('xpanelEmail.deliverability.needsReview'), match: (row: Row) => row.state === 'fail' || row.state === 'warn' },
    { value: 'incomplete', label: label.unknown, match: (row: Row) => row.state === 'unknown' },
    { value: 'unchecked', label: label.unchecked, match: (row: Row) => row.state === 'unchecked' },
    { value: 'passed', label: label.pass, match: (row: Row) => row.state === 'pass' },
  ]
  const filter = filters.find(item => item.value === params.get('result')) ?? filters[0]!
  const multiple = rows.length > 1
  const checking = (row: Row) => progress?.batch.some(target => target.domain === row.domain && target.revision === row.revision) ?? false
  const choose = (name: string, value: string, usual: string) => {
    const next = new URLSearchParams(params)
    if (value === usual) next.delete(name)
    else next.set(name, value)
    setParams(next, { replace: true })
  }
  const changeFilter = (value: string) => choose('result', value, 'all')
  const view = views.find(name => name === params.get('view')) ?? 'dns'
  const showView = (value: string) => choose('view', value, 'dns')
  const recommendation = (finding: Verdict) => {
    if (Object.hasOwn(guidance, finding.cause)) return t(guidance[finding.cause]!)
    return t('xpanelEmail.deliverability.noConclusiveResultCheckAgain')
  }
  const reviewLabel = t('xpanelEmail.deliverability.reviewDnsChanges')
  const checkLabel = t('xpanelEmail.deliverability.checkDomain')
  const checkingLabel = t('xpanelEmail.deliverability.checking')
  const detailsLabel = t('common.details')
  const bulkActions: DataTableBulkAction<Row>[] = busy ? [] : [
    { id: 'check', label: t('xpanelEmail.deliverability.checkSelected'), onAction: selected => void checkDomains(selected) },
    ...(rows.some(row => row.canRepair) ? [{ id: 'review', label: reviewLabel, onAction: review }] : []),
  ]
  const columns: DataTableColumn<Row>[] = [
    {
      id: 'domain', header: t('xpanelEmail.common.domain'), mobileRole: 'primary', className: 'sm:min-w-40', sortValue: multiple ? row => row.domain : undefined,
      cell: row => (
        <div className="space-y-1 wrap-anywhere">
          <LtrCode className="font-medium">{row.domain}</LtrCode>
          {row.observation?.checkedAt && (
            <time className="block text-[12px] leading-(--ds-lh-12) text-muted tabular-nums" dateTime={row.observation.checkedAt}>
              <LtrCode>{formatDateTime(row.observation.checkedAt, locale)}</LtrCode>
            </time>
          )}
        </div>
      ),
    },
    {
      id: 'result', header: t('xpanelEmail.deliverability.result'), mobileRole: 'metric', sortValue: multiple ? row => priority[row.state] : undefined,
      cell: row => checking(row)
        ? <StatusBadge tone="info" label={checkingLabel} />
        : <StatusBadge tone={tone[row.state]} label={label[row.state]} />,
    },
    {
      id: 'next', header: t('xpanelEmail.deliverability.dnsChecks'), className: 'max-sm:col-span-full',
      cell: row => {
        const first = row.observation?.findings[0]
        if (!first) return checking(row) ? t('common.pending') : t('xpanelEmail.deliverability.checkDomainRecommendations')
        return (
          <div className="space-y-2">
            <div className="flex flex-wrap gap-x-3 gap-y-2">
              {checks.map(check => {
                const state = row.observation!.findings.find(item => item.check === check)!.state
                const [Icon, color] = symbols[state]
                return (
                  <span key={check} title={label[state]} className={`inline-flex items-center gap-1 text-[12px] ${color}`}>
                    <Icon className="size-4" aria-hidden="true" />
                    <LtrCode>{check.toUpperCase()}</LtrCode>
                    <span className="sr-only">{label[state]}</span>
                  </span>
                )
              })}
            </div>
            {first.state !== 'pass' && (
              <p><LtrCode className="font-semibold">{first.check.toUpperCase()}</LtrCode> · {recommendation(first)}</p>
            )}
          </div>
        )
      },
    },
  ]
  // One domain is checked by the page's own button; its row offers the repair instead.
  const rowActions: readonly RowAction<Row>[] = [
    {
      id: 'check',
      action: row => multiple ? (
        <Button size="sm" disabled={busy} loading={checking(row)} aria-label={checkLabel + ' ' + row.domain}
          onClick={() => void checkDomains([row])}>{checkLabel}</Button>
      ) : row.canRepair && (
        <Button size="sm" onClick={() => review([row])} disabled={busy}>{reviewLabel}</Button>
      ),
    },
    {
      id: 'details',
      action: row => (
        <Button size="sm" leadingIcon={<Eye className="size-4" aria-hidden="true" />} aria-label={detailsLabel + ' ' + row.domain}
          onClick={() => setInspecting(row.domain)}>{detailsLabel}</Button>
      ),
    },
  ]

  const checked = rows.filter(row => row.observation?.checkedAt).length
  const gated = error instanceof ApiError && error.hostGated
  const message = notice && (
    <p role={notice.kind === 'error' ? 'alert' : 'status'}
      className={notice.kind === 'error' ? 'text-warn wrap-anywhere' : 'text-ok wrap-anywhere'}>{notice.message}</p>
  )
  const retryMessage = t('xpanelEmail.deliverability.domainListCouldNotRefreshed')
  const dnsChecks = loading ? <TableSkeleton rows={4} columns={4} /> : gated ? null : error || stale ? (
    <ErrorState message={error?.message || retryMessage} onRetry={reload} />
  ) : (
    <div className="space-y-6">
      {!active && message}
      <DataTable
        rows={rows.filter(filter.match)}
        columns={columns}
        rowActions={rowActions}
        getRowId={row => row.domain}
        selectable={multiple}
        searchable={multiple}
        scrollRegionLabel={t('xpanelEmail.deliverability.dnsChecks')}
        bulkActions={bulkActions}
        searchPlaceholder={t('xpanelEmail.deliverability.searchDomains')}
        toolbarExtra={(multiple || filter.value !== 'all') &&
          <>
            <Select
              ariaLabel={t('xpanelEmail.deliverability.filterResult')}
              value={filter.value}
              onValueChange={changeFilter}
              options={filters.map(item => ({
                value: item.value, label: item.label + ' (' + rows.filter(item.match).length + ')',
              }))}
            />
            {filter.value !== 'all' && <Button size="sm" onClick={() => changeFilter('all')}>{t('common.clear')}</Button>}
          </>
        }
        emptyTitle={rows.length ? t('states.noResultsTitle') : t('xpanelEmail.common.noHostedDomains')}
        emptyDescription={rows.length ? t('xpanelEmail.deliverability.tryAnotherResultFilter') : t('xpanelEmail.deliverability.addDomainCheckDnsRecords')}
      />
      <p className="text-[13px] leading-(--ds-lh-13) text-muted">
        {t('xpanelEmail.deliverability.dnsOnlyTlsSenderReputation')}
      </p>
    </div>
  )
  return (
    <EmailPageShell
      {...props}
      statusPill={view !== 'dns' ? false : gated ? <LiveReadState state="host-gated" detail={error.message} />
        : error || stale ? <LiveReadState state="unavailable" />
        : loading || (!multiple && !progress && !timedOut) ? false : (
        <span className="text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums" role="status" aria-atomic="true">
          {progress ? checkingLabel : multiple ? t('xpanelEmail.deliverability.checked') : null}
          {multiple && <> <LtrCode>{progress ? progress.done + ' / ' + progress.total : checked + ' / ' + rows.length}</LtrCode></>}
          {timedOut && <span className="text-warn">{multiple && ' · '}{t('xpanelEmail.deliverability.someLookupsTimedOut')}</span>}
        </span>
      )}
      primaryAction={rows.length && view === 'dns' ? {
        label: multiple ? t('xpanelEmail.deliverability.checkAllDomains') : checkLabel,
        icon: <RefreshCw className={progress ? 'size-4 motion-safe:animate-spin' : 'size-4'} aria-hidden="true" />,
        disabled: busy,
        onClick: () => void checkDomains(rows),
      } : undefined}
      secondaryActions={view === 'dns' && multiple && rows.some(row => row.canRepair) ? [{
        id: 'review', label: t('xpanelEmail.deliverability.reviewAllAvailableDnsChanges'),
        icon: <Wrench className="size-4" aria-hidden="true" />,
        disabled: busy, onSelect: () => review(rows),
      }] : []}
    >
      <Tabs value={view} onValueChange={showView} items={[
        { value: 'dns', label: t('xpanelEmail.deliverability.dnsTab'), content: dnsChecks },
        { value: 'protection', label: t('xpanelEmail.mailProtection.title'), content: <MailProtection /> },
        { value: 'reports', label: t('xpanelEmail.mailProtection.reports'), content: <MailReports onSettings={() => showView('protection')} /> },
      ]} />

      <Drawer
        open={!!active}
        onOpenChange={open => { if (!open) setInspecting(null) }}
        title={t('xpanelEmail.deliverability.dnsChecksNextSteps')}
        description={active && <LtrCode className="wrap-anywhere">{active.domain}</LtrCode>}
        footer={active && (
          <>
            <Button disabled={busy} loading={checking(active)} onClick={() => void checkDomains([active])}>{checkLabel}</Button>
            {active.canRepair && <Button variant="primary" disabled={busy} onClick={() => review([active])}>{reviewLabel}</Button>}
          </>
        )}
      >
        {active && (
          <div className="space-y-6 wrap-anywhere">
            <section className="space-y-2">
              <h3 className="font-semibold">{t('xpanelEmail.deliverability.publicDns')}</h3>
              {active.observation?.checkedAt && (
                <p className="text-[13px] text-muted">{t('xpanelEmail.deliverability.checkedP')} <LtrCode>{formatDateTime(active.observation.checkedAt, locale)}</LtrCode></p>
              )}
              {message}
              {active.observation ? (
                <ol className="divide-y divide-line">
                  {active.observation.findings.map(item => (
                    <li key={item.check} className="space-y-2 py-4">
                      <div className="flex items-center gap-3">
                        <LtrCode className="font-semibold">{item.check.toUpperCase()}</LtrCode>
                        <StatusBadge tone={tone[item.state]} label={label[item.state]} />
                      </div>
                      {item.state !== 'pass' && <p>{recommendation(item)}</p>}
                      {item.detail && <p className="text-[13px] text-muted"><LtrCode>{item.detail}</LtrCode></p>}
                    </li>
                  ))}
                </ol>
              ) : <p role="status">{checking(active) ? checkingLabel : t('xpanelEmail.deliverability.checkDomainSeePublicDns')}</p>}
            </section>

            <section className="space-y-3">
              <h3 className="font-semibold">{t('xpanelEmail.deliverability.savedTxtRecords')}</h3>
              {data?.dnsFailure ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={data.dnsFailure.message}
                  unknownOutcome={data.dnsFailure.unknownOutcome}
                  onRetry={reload}
                />
              ) : !data?.zones ? (
                <p>{t('xpanelEmail.deliverability.dnsManagementUnavailableContactDns')}</p>
              ) : (
                <>
                  {zone && (
                    <Link to={'/domains/zone-editor?zone=' + encodeURIComponent(zone.name)}
                      className="inline-flex items-center gap-2 min-h-11 text-accent underline underline-offset-4">
                      {t('xpanelEmail.deliverability.openZoneEditor')} <LtrCode>{zone.name}</LtrCode>
                    </Link>
                  )}
                  {!records.length && <p>{t('xpanelEmail.deliverability.noSavedAuthenticationRecordsFound')}</p>}
                  {records.map(record => (
                    <div className="border-t border-line pt-4 space-y-2" key={record.id}>
                      <p><LtrCode>{record.host}</LtrCode></p>
                      <CodeBlock title={record.label} language="TXT" wrap code={record.value} />
                    </div>
                  ))}
                </>
              )}
            </section>
          </div>
        )}
      </Drawer>
      <ConfirmDialog
        reversible={false}
        open={pending.length > 0}
        onOpenChange={open => { if (!open) setPending([]) }}
        title={reviewLabel + ' (' + pending.length + ')'}
        description={t('xpanelEmail.deliverability.onlyListedDomainsChangeReplaces')}
        targetLabel={pending.map(row => row.domain).join(', ')}
        confirmLabel={t('xpanelEmail.deliverability.applyDnsChanges')}
        onConfirm={apply}
      />
    </EmailPageShell>
  )
}
