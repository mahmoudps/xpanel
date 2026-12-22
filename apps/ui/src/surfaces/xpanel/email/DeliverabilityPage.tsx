import { AlertCircle, AlertTriangle, CheckCircle2, CircleHelp, Eye, RefreshCw, Wrench } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Link, useSearchParams } from 'react-router'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { CopyButton, EmailPageShell, getErrorDetail, LtrCode, useEmailTx } from './shared.tsx'
import type { DnsZoneItem, WorkspacePageProps } from './types.ts'

const endpoint = '/api/account/mailx/deliverability'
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
const guidance: Record<string, [string, string]> = {
  spf_missing: ['Publish one SPF record covering every service that sends for the domain.', 'انشر سجل SPF واحدًا يشمل جميع الجهات التي ترسل البريد باسم النطاق.'],
  spf_multiple: ['Combine the authorized senders in a single SPF record.', 'اجمع الجهات المصرّح لها بالإرسال في سجل SPF واحد.'],
  spf_fails: ['Check SPF syntax and make sure it allows each sending address below.', 'راجع صيغة سجل SPF وتأكد من أنه يسمح بكل عنوان إرسال أدناه.'],
  spf_not_authorized: ['SPF does not explicitly authorize every sending address. Review the sender list.', 'لا يصرّح سجل SPF صراحةً بكل عناوين الإرسال. راجع قائمة المرسلين.'],
  spf_not_decidable: ['The check could not evaluate SPF. Ask your DNS provider to review the policy.', 'تعذّر تقييم سجل SPF. اطلب من مزوّد DNS مراجعة السياسة.'],
  dkim_missing: ['Publish the public signing key at the name below.', 'انشر مفتاح التوقيع العام عند الاسم أدناه.'],
  dkim_mismatch: ['The published key differs from the signing key. Verify the selector and public key with your host.', 'المفتاح المنشور يختلف عن مفتاح التوقيع. تحقّق مع المستضيف من اسم السجل والمفتاح العام.'],
  dkim_key_unknown: ['Ask your host to check the signing key before editing DNS.', 'اطلب من المستضيف التحقّق من مفتاح التوقيع قبل تعديل DNS.'],
  dmarc_missing: ['Review mail from every sender, then publish a DMARC policy.', 'راجع البريد المرسل من كل جهة ثم انشر سياسة DMARC.'],
  dmarc_multiple: ['Keep a single DMARC policy after reviewing the duplicate records.', 'راجع السجلات المكرّرة وأبقِ سياسة DMARC واحدة.'],
  dmarc_invalid: ['Check the DMARC policy value in the p tag.', 'راجع قيمة السياسة في الحقل p في سجل DMARC.'],
  dmarc_monitoring: ['DMARC is in monitoring mode. Review reports before enforcing a stricter policy.', 'سياسة DMARC للمراقبة فقط. راجع التقارير قبل تشديد السياسة.'],
  ptr_missing: ['Ask the IP provider to add reverse DNS for each missing sending address.', 'اطلب من مزوّد عناوين IP إضافة سجل عكسي لكل عنوان إرسال ينقصه السجل.'],
  ptr_not_confirmed: ['Ask your provider to verify that each reverse DNS name resolves back to the sending IP.', 'اطلب من المزوّد التحقق من أن كل اسم في السجل العكسي يشير إلى عنوان الإرسال نفسه.'],
  ptr_hostname_mismatch: ['Ask your host to compare the reverse DNS names with the outbound HELO name.', 'اطلب من المستضيف مطابقة أسماء السجل العكسي مع اسم خادم الإرسال في HELO.'],
  mx_missing: ['No MX was found. If you receive mail here, publish the records from your mail provider.', 'لم يُعثر على سجل MX. إذا كنت تستقبل البريد على هذا النطاق، فانشر سجلات مزوّد البريد.'],
  mx_elsewhere: ['MX points elsewhere. Verify the destination if another provider handles incoming mail.', 'يشير سجل MX إلى وجهة أخرى. تحقّق من أنها وجهة مزوّد البريد الوارد المقصود.'],
  no_server_address: ['Ask your host to verify the public sending addresses.', 'اطلب من المستضيف التحقّق من عناوين الإرسال العامة.'],
  lookup_timeout: ['The DNS lookup timed out. Check again later.', 'انتهت مهلة استعلام DNS. أعد الفحص لاحقًا.'],
  lookup_failed: ['The DNS lookup failed. Check again or contact your DNS provider.', 'تعذّر استعلام DNS. أعد الفحص أو تواصل مع مزوّد DNS.'],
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
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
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
      throw new Error(tx('The domain list is unavailable.', 'قائمة النطاقات غير متاحة.'))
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
        const detail = getErrorDetail(err, tx('DNS checks stopped. Retry unchecked domains.', 'توقّف فحص DNS. أعد فحص النطاقات التي لم تُفحص.'))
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
        ? tx('Choose up to 500 domains.', 'اختر 500 نطاق على الأكثر.')
        : tx('No selected domain has a DNS change available. Review its details.', 'لا توجد تغييرات متاحة للنطاقات المحددة. راجع تفاصيل الفحص.') })
      return
    }
    setPending(eligible)
  }

  const apply = async () => {
    if (busy || stale || !pending.length || pending.some(target =>
      !rows.some(row => row.domain === target.domain && row.revision === target.revision && row.canRepair))) {
      throw new Error(tx('The domain list or DNS data changed. Check again.', 'تغيّرت قائمة النطاقات أو بيانات DNS. أعد الفحص.'))
    }
    setRepairing(true)
    setNotice(null)
    setTimedOut(false)
    const domains = pending.map(row => row.domain)
    try {
      const response = await apiPost<RepairReply>('/api/dns/email-auth/batch', { domains })
      if (!repairConfirmed(domains, response)) {
        throw new ApiError(200, tx('The server did not confirm every DNS change.', 'لم يؤكد الخادم جميع تغييرات DNS.'), { unknownOutcome: true })
      }
      setNotice({ kind: 'saved', message: tx('DNS records saved. Check public DNS again after propagation.', 'حُفظت السجلات. أعد فحص DNS بعد انتشار التغييرات.') })
    } finally {
      clearResults(pending)
      await reload()
      setRepairing(false)
    }
  }

  const label = {
    fail: tx('Failed', 'فشل'),
    warn: tx('Review', 'للمراجعة'),
    unknown: tx('Incomplete', 'غير مكتمل'),
    unchecked: tx('Unchecked', 'لم يُفحص'),
    pass: tx('Passed', 'اجتاز الفحص'),
  }
  const filters = [
    { value: 'all', label: tx('All domains', 'كل النطاقات'), match: (_row: Row) => true },
    { value: 'review', label: tx('Needs review', 'تحتاج إلى مراجعة'), match: (row: Row) => row.state === 'fail' || row.state === 'warn' },
    { value: 'incomplete', label: label.unknown, match: (row: Row) => row.state === 'unknown' },
    { value: 'unchecked', label: label.unchecked, match: (row: Row) => row.state === 'unchecked' },
    { value: 'passed', label: label.pass, match: (row: Row) => row.state === 'pass' },
  ]
  const filter = filters.find(item => item.value === params.get('result')) ?? filters[0]!
  const multiple = rows.length > 1
  const checking = (row: Row) => progress?.batch.some(target => target.domain === row.domain && target.revision === row.revision) ?? false
  const changeFilter = (value: string) => {
    const next = new URLSearchParams(params)
    if (value === 'all') next.delete('result')
    else next.set('result', value)
    setParams(next, { replace: true })
  }
  const recommendation = (finding: Verdict) => {
    if (Object.hasOwn(guidance, finding.cause)) return tx(...guidance[finding.cause]!)
    return tx('No conclusive result. Check again.', 'لم تتوفر نتيجة حاسمة. أعد الفحص.')
  }
  const reviewLabel = tx('Review DNS changes', 'مراجعة تغييرات DNS')
  const checkLabel = tx('Check domain', 'فحص النطاق')
  const checkingLabel = tx('Checking…', 'جارٍ الفحص…')
  const detailsLabel = tx('Details', 'التفاصيل')
  const bulkActions: DataTableBulkAction<Row>[] = busy ? [] : [
    { id: 'check', label: tx('Check selected', 'فحص المحدد'), onAction: selected => void checkDomains(selected) },
    ...(rows.some(row => row.canRepair) ? [{ id: 'review', label: reviewLabel, onAction: review }] : []),
  ]
  const columns: DataTableColumn<Row>[] = [
    {
      id: 'domain', header: tx('Domain', 'النطاق'), mobileRole: 'primary', sortValue: multiple ? row => row.domain : undefined,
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
      id: 'result', header: tx('Result', 'النتيجة'), mobileRole: 'metric', sortValue: multiple ? row => priority[row.state] : undefined,
      cell: row => checking(row)
        ? <StatusBadge tone="info" label={checkingLabel} />
        : <StatusBadge tone={tone[row.state]} label={label[row.state]} />,
    },
    {
      id: 'next', header: tx('DNS checks', 'فحوص DNS'), className: 'max-sm:col-span-full',
      cell: row => {
        const first = row.observation?.findings[0]
        if (!first) return checking(row) ? t('common.pending') : tx('Check this domain for recommendations.', 'افحص النطاق لعرض التوصيات.')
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
    {
      id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap gap-2 justify-end">
          {multiple && (
            <Button size="sm" disabled={busy} loading={checking(row)} aria-label={checkLabel + ' ' + row.domain}
              onClick={() => void checkDomains([row])}>{checkLabel}</Button>
          )}
          {!multiple && row.canRepair && (
            <Button size="sm" onClick={() => review([row])} disabled={busy}>{reviewLabel}</Button>
          )}
          <Button size="sm" leadingIcon={<Eye className="size-4" aria-hidden="true" />} aria-label={detailsLabel + ' ' + row.domain}
            onClick={() => setInspecting(row.domain)}>{detailsLabel}</Button>
        </div>
      ),
    },
  ]

  const checked = rows.filter(row => row.observation?.checkedAt).length
  const gated = error instanceof ApiError && error.hostGated
  const message = notice && (
    <p role={notice.kind === 'error' ? 'alert' : 'status'}
      className={notice.kind === 'error' ? 'text-warn wrap-anywhere' : 'text-ok wrap-anywhere'}>{notice.message}</p>
  )
  const retryMessage = tx('The domain list could not be refreshed. Reload it before checking or changing DNS.', 'تعذّر تحديث قائمة النطاقات. أعد تحميلها قبل فحص DNS أو تعديله.')
  return (
    <EmailPageShell
      {...props}
      statusPill={gated ? <LiveReadState state="host-gated" detail={error.message} />
        : error || stale ? <LiveReadState state="unavailable" />
        : loading || (!multiple && !progress && !timedOut) ? false : (
        <span className="text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums" role="status" aria-atomic="true">
          {progress ? checkingLabel : multiple ? tx('Checked', 'تم الفحص') : null}
          {multiple && <> <LtrCode>{progress ? progress.done + ' / ' + progress.total : checked + ' / ' + rows.length}</LtrCode></>}
          {timedOut && <span className="text-warn">{multiple && ' · '}{tx('Some lookups timed out', 'انتهت مهلة بعض الاستعلامات')}</span>}
        </span>
      )}
      primaryAction={rows.length ? {
        label: multiple ? tx('Check all domains', 'فحص كل النطاقات') : checkLabel,
        icon: <RefreshCw className={progress ? 'size-4 motion-safe:animate-spin' : 'size-4'} aria-hidden="true" />,
        disabled: busy,
        onClick: () => void checkDomains(rows),
      } : undefined}
      secondaryActions={multiple && rows.some(row => row.canRepair) ? [{
        id: 'review', label: tx('Review all available DNS changes', 'مراجعة كل تغييرات DNS المتاحة'),
        icon: <Wrench className="size-4" aria-hidden="true" />,
        disabled: busy, onSelect: () => review(rows),
      }] : []}
    >
      {loading ? <TableSkeleton rows={4} columns={4} /> : gated ? null : error || stale ? (
        <ErrorState message={error?.message || retryMessage} onRetry={reload} />
      ) : (
        <>
          {!active && message}
          <DataTable
            rows={rows.filter(filter.match)}
            columns={columns}
            getRowId={row => row.domain}
            selectable={multiple}
            searchable={multiple}
            scrollRegionLabel={tx('DNS checks', 'فحوص DNS')}
            bulkActions={bulkActions}
            searchPlaceholder={tx('Search domains', 'ابحث عن نطاق')}
            toolbarExtra={(multiple || filter.value !== 'all') &&
              <>
                <Select
                  ariaLabel={tx('Filter by result', 'تصفية حسب النتيجة')}
                  value={filter.value}
                  onValueChange={changeFilter}
                  options={filters.map(item => ({
                    value: item.value, label: item.label + ' (' + rows.filter(item.match).length + ')',
                  }))}
                />
                {filter.value !== 'all' && <Button size="sm" onClick={() => changeFilter('all')}>{t('common.clear')}</Button>}
              </>
            }
            emptyTitle={rows.length ? t('states.noResultsTitle') : tx('No hosted domains', 'لا توجد نطاقات مستضافة')}
            emptyDescription={rows.length ? tx('Try another result filter.', 'جرّب تصفية أخرى.') : tx('Add a domain to check its DNS records.', 'أضف نطاقًا لفحص سجلات DNS.')}
          />
          <p className="text-[13px] leading-(--ds-lh-13) text-muted">
            {tx('DNS only. TLS, sender reputation and inbox placement are not measured.',
              'يشمل الفحص DNS فقط. لا يقيس تشفير TLS أو سمعة المرسل أو وصول الرسائل إلى صندوق الوارد.')}
          </p>
        </>
      )}

      <Drawer
        open={!!active}
        onOpenChange={open => { if (!open) setInspecting(null) }}
        title={tx('DNS checks and next steps', 'فحوص DNS والخطوات التالية')}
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
              <h3 className="font-semibold">{tx('Public DNS', 'سجلات DNS العامة')}</h3>
              {active.observation?.checkedAt && (
                <p className="text-[13px] text-muted">{tx('Checked', 'وقت الفحص')} <LtrCode>{formatDateTime(active.observation.checkedAt, locale)}</LtrCode></p>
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
              ) : <p role="status">{checking(active) ? checkingLabel : tx('Check this domain to see public DNS results.', 'افحص هذا النطاق لعرض سجلات DNS العامة.')}</p>}
            </section>

            <section className="space-y-3">
              <h3 className="font-semibold">{tx('Saved TXT records', 'سجلات TXT المحفوظة')}</h3>
              {data?.dnsFailure ? (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={data.dnsFailure.message}
                  unknownOutcome={data.dnsFailure.unknownOutcome}
                  onRetry={reload}
                />
              ) : !data?.zones ? (
                <p>{tx('DNS management is unavailable. Contact your DNS provider.', 'إدارة DNS غير متاحة. تواصل مع مزوّد DNS.')}</p>
              ) : (
                <>
                  {zone && (
                    <Link to={'/domains/zone-editor?zone=' + encodeURIComponent(zone.name)}
                      className="inline-flex items-center gap-2 min-h-11 text-accent underline underline-offset-4">
                      {tx('Open zone editor', 'فتح محرّر السجلات')} <LtrCode>{zone.name}</LtrCode>
                    </Link>
                  )}
                  {!records.length && <p>{tx('No saved authentication records were found for this domain.', 'لم يُعثر على سجلات مصادقة محفوظة لهذا النطاق.')}</p>}
                  {records.map(record => (
                    <div className="border-t border-line pt-4 space-y-2" key={record.id}>
                      <div className="flex flex-wrap gap-2 items-center">
                        <LtrCode className="font-semibold">{record.label}</LtrCode>
                        <CopyButton value={record.value} label={tx('Copy value', 'نسخ القيمة')} />
                      </div>
                      <p><LtrCode>{record.host}</LtrCode></p>
                      <pre dir="ltr" className="rounded-control bg-subtle p-3 whitespace-pre-wrap text-[12px] break-all font-mono">{record.value}</pre>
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
        description={tx(
          'Only the listed domains will change. This replaces the DKIM record for the server’s selector and adds missing SPF and DMARC records. The new DMARC policy requests quarantine and could affect legitimate mail. Check all sending services before applying. A missing zone will be created locally. External DNS providers need separate updates. The replaced records do not come back automatically.',
          'سيقتصر التعديل على النطاقات المدرجة. سيُستبدل سجل DKIM الخاص بمفتاح الخادم، وتُضاف سجلات SPF وDMARC المفقودة. تطلب سياسة DMARC الجديدة عزل الرسائل المخالفة، وقد يؤثر ذلك في رسائل سليمة. تحقّق من جميع جهات الإرسال قبل التطبيق. ستُنشأ منطقة DNS محلية إذا لم توجد. حدّث السجلات لدى مزوّد DNS الخارجي بشكل منفصل. لا تعود السجلات المستبدلة تلقائيًا.',
        )}
        targetLabel={pending.map(row => row.domain).join(', ')}
        confirmLabel={tx('Apply DNS changes', 'تطبيق تغييرات DNS')}
        onConfirm={apply}
      />
    </EmailPageShell>
  )
}
