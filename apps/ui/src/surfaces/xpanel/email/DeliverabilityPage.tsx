import { Eye, RefreshCw, ShieldCheck, Wrench } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  CopyButton,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { DnsZoneItem, WorkspacePageProps } from './types.ts'

interface QualityCheck<D = Record<string, unknown>> {
  readonly state: 'ok' | 'problem' | 'unavailable'
  readonly cause: string
  readonly fix: string | null
  readonly detail: D
}

interface MailQualityDomainRow {
  readonly domain: string
  readonly mailboxes: number
  readonly zone: string | null
}

interface MailQualityResult {
  readonly domain: string
  readonly mx: QualityCheck<{
    readonly published?: readonly { readonly priority: number | null; readonly host: string }[]
    readonly hostname?: string | null
    readonly pointsHere?: boolean | null
  }>
  readonly spf: QualityCheck<{ readonly record?: string | null; readonly records?: number }>
  readonly dkim: QualityCheck<{ readonly selector?: string | null; readonly source?: string | null }>
  readonly dmarc: QualityCheck<{ readonly record?: string | null; readonly policy?: string | null }>
  readonly ptr: QualityCheck<{
    readonly expected?: string | null
    readonly addresses?: readonly { readonly address: string; readonly confirmed: readonly string[] }[]
  }>
}

interface DeliverabilityRow {
  readonly domain: string
  readonly mailboxes: number
  readonly zone: string | null
  readonly inspection: MailQualityResult | null
}

interface ProvisionedRecords {
  readonly domain: string
  readonly spf: string
  readonly dkim: string
  readonly dmarc: string
}

export function DeliverabilityPage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [domains, setDomains] = useState<MailQualityDomainRow[]>([])
  const [resultsByDomain, setResultsByDomain] = useState<Record<string, MailQualityResult>>({})
  const [zonesByName, setZonesByName] = useState<Record<string, DnsZoneItem>>({})
  const [provisionedByDomain, setProvisionedByDomain] = useState<Record<string, ProvisionedRecords>>({})
  const [checkedAt, setCheckedAt] = useState<string | null>(null)
  const [repairingDomain, setRepairingDomain] = useState<string | null>(null)
  const [inspectDomain, setInspectDomain] = useState<string | null>(null)

  const runLiveInspection = useCallback(async (targetDomains: readonly string[]) => {
    if (targetDomains.length === 0) return
    setChecking(true)
    try {
      const res = await apiPost<{
        checkedAt?: string
        timedOut?: boolean
        results?: MailQualityResult[]
      }>('/api/account/mailx/deliverability', {
        domains: targetDomains.slice(0, 50),
      })
      const next: Record<string, MailQualityResult> = {}
      for (const item of res.results ?? []) {
        next[item.domain.toLowerCase()] = item
      }
      setResultsByDomain(prev => ({ ...prev, ...next }))
      if (res.checkedAt) setCheckedAt(res.checkedAt)
      if (res.timedOut) {
        pushToast({
          title: tx('Some DNS lookups timed out', 'انتهت مهلة بعض عمليات فحص DNS'),
          tone: 'warn',
        })
      }
    } catch (err) {
      pushToast({
        title: tx('DNS inspection failed', 'فشل فحص DNS'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setChecking(false)
    }
  }, [pushToast, t, tx])

  const loadWorkspace = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [delivRes, zonesRes] = await Promise.all([
        apiGet<{ domains?: MailQualityDomainRow[]; maxCheck?: number }>('/api/account/mailx/deliverability'),
        apiGet<{ zones?: DnsZoneItem[] }>('/api/dns/zones').catch(() => ({ zones: [] })),
      ])
      const list = Array.isArray(delivRes.domains) ? delivRes.domains : []
      setDomains(list)
      const zMap: Record<string, DnsZoneItem> = {}
      for (const z of zonesRes.zones ?? []) {
        zMap[z.name.toLowerCase()] = z
      }
      setZonesByName(zMap)
      setLoading(false)
      if (list.length > 0) {
        await runLiveInspection(list.map(d => d.domain))
      }
    } catch (err) {
      setError(getErrorDetail(err, t('states.errorDefaultBody')))
      setLoading(false)
    }
  }, [runLiveInspection, t])

  useEffect(() => {
    void loadWorkspace()
  }, [loadWorkspace])

  const handleRepairDomains = useCallback(async (targetDomains: readonly string[]) => {
    if (targetDomains.length === 0) return
    setRepairingDomain(targetDomains.length === 1 ? targetDomains[0]! : '__batch__')
    try {
      const res = await apiPost<{ provisioned?: ProvisionedRecords[]; nativeApplied?: boolean }>(
        '/api/dns/email-auth/batch',
        { domains: targetDomains },
      )
      const provMap: Record<string, ProvisionedRecords> = {}
      for (const item of res.provisioned ?? []) {
        provMap[item.domain.toLowerCase()] = item
      }
      setProvisionedByDomain(prev => ({ ...prev, ...provMap }))
      pushToast({
        title: tx('DNS authentication records provisioned', 'تمت تهيئة سجلات مصادقة البريد'),
        description: targetDomains.join(', '),
        tone: 'ok',
      })
      await runLiveInspection(targetDomains)
    } catch (err) {
      pushToast({
        title: tx('Could not repair DNS records', 'تعذر إصلاح سجلات DNS'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setRepairingDomain(null)
    }
  }, [pushToast, runLiveInspection, t, tx])

  const rows = useMemo<DeliverabilityRow[]>(
    () =>
      domains.map(d => ({
        domain: d.domain,
        mailboxes: d.mailboxes,
        zone: d.zone,
        inspection: resultsByDomain[d.domain.toLowerCase()] ?? null,
      })),
    [domains, resultsByDomain],
  )

  const renderCheckCell = (check: QualityCheck | undefined) => {
    if (!check) {
      return <StatusBadge tone="neutral" label={checking ? tx('Checking...', 'جارٍ الفحص...') : tx('Pending', 'قيد الانتظار')} />
    }
    const tone: StatusTone = check.state === 'ok' ? 'ok' : check.state === 'problem' ? 'bad' : 'warn'
    const label =
      check.state === 'ok'
        ? tx('Valid', 'صحيح')
        : check.state === 'problem'
          ? tx('Issue', 'مشكلة')
          : tx('Unavailable', 'غير متاح')
    return <StatusBadge tone={tone} label={label} />
  }

  const bulkActions = useMemo<DataTableBulkAction<DeliverabilityRow>[]>(() => [
    {
      id: 'recheck',
      label: tx('Re-check selected', 'إعادة فحص المحدد'),
      onAction: (selected) => {
        void runLiveInspection(selected.map(s => s.domain))
      },
    },
    {
      id: 'repair',
      label: tx('Repair SPF / DKIM / DMARC', 'إصلاح SPF / DKIM / DMARC'),
      onAction: (selected) => {
        void handleRepairDomains(selected.map(s => s.domain))
      },
    },
  ], [handleRepairDomains, runLiveInspection, tx])

  const columns = useMemo<DataTableColumn<DeliverabilityRow>[]>(() => [
    {
      id: 'domain',
      header: tx('Domain', 'النطاق'),
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => <span className="font-medium text-text"><LtrCode>{row.domain}</LtrCode></span>,
    },
    {
      id: 'spf',
      header: 'SPF',
      cell: row => renderCheckCell(row.inspection?.spf),
    },
    {
      id: 'dkim',
      header: 'DKIM',
      cell: row => renderCheckCell(row.inspection?.dkim),
    },
    {
      id: 'dmarc',
      header: 'DMARC',
      cell: row => renderCheckCell(row.inspection?.dmarc),
    },
    {
      id: 'ptr',
      header: 'PTR',
      cell: row => renderCheckCell(row.inspection?.ptr),
    },
    {
      id: 'mx',
      header: 'MX',
      mobileRole: 'secondary',
      cell: row => renderCheckCell(row.inspection?.mx),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Eye className="size-3.5" />}
            onClick={() => setInspectDomain(row.domain)}
          >
            {tx('Records', 'السجلات')}
          </Button>
          <Button
            variant="primary"
            size="sm"
            leadingIcon={<Wrench className="size-3.5" />}
            loading={repairingDomain === row.domain}
            onClick={() => { void handleRepairDomains([row.domain]) }}
          >
            {tx('Repair', 'إصلاح')}
          </Button>
        </div>
      ),
    },
  ], [t, tx, checking, repairingDomain, handleRepairDomains])

  const inspectedRow = inspectDomain
    ? rows.find(r => r.domain.toLowerCase() === inspectDomain.toLowerCase()) ?? null
    : null
  const inspectedZone = inspectDomain ? zonesByName[inspectDomain.toLowerCase()] : undefined
  const inspectedProvisioned = inspectDomain ? provisionedByDomain[inspectDomain.toLowerCase()] : undefined

  const dnsRecordsToCopy = useMemo(() => {
    if (!inspectDomain) return []
    const items: { label: string; host: string; type: string; value: string }[] = []
    const spfFromLive = inspectedRow?.inspection?.spf.detail.record
    const dmarcFromLive = inspectedRow?.inspection?.dmarc.detail.record
    const selector = inspectedRow?.inspection?.dkim.detail.selector ?? 'default'
    const zoneRecords = inspectedZone?.records ?? []

    const spfZone = zoneRecords.find(r => r.type === 'TXT' && /^v=spf1/i.test(r.content))
    const dkimZone = zoneRecords.find(r => r.type === 'TXT' && r.name.includes('_domainkey'))
    const dmarcZone = zoneRecords.find(r => r.type === 'TXT' && r.name.startsWith('_dmarc'))

    const spfVal = inspectedProvisioned?.spf ?? spfZone?.content ?? spfFromLive ?? null
    const dkimVal = inspectedProvisioned?.dkim ?? dkimZone?.content ?? null
    const dmarcVal = inspectedProvisioned?.dmarc ?? dmarcZone?.content ?? dmarcFromLive ?? null

    if (spfVal) items.push({ label: 'SPF', host: inspectDomain, type: 'TXT', value: spfVal })
    if (dkimVal) items.push({ label: 'DKIM', host: `${selector}._domainkey.${inspectDomain}`, type: 'TXT', value: dkimVal })
    if (dmarcVal) items.push({ label: 'DMARC', host: `_dmarc.${inspectDomain}`, type: 'TXT', value: dmarcVal })
    return items
  }, [inspectDomain, inspectedProvisioned, inspectedRow, inspectedZone])

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: props.page.primaryAction ?? tx('Check again', 'إعادة الفحص'),
        icon: <RefreshCw className="size-4" />,
        disabled: checking || domains.length === 0,
        onClick: () => {
          void runLiveInspection(domains.map(d => d.domain))
        },
      }}
      secondaryActions={[
        {
          id: 'repair-all',
          label: tx('Repair all domains', 'إصلاح جميع النطاقات'),
          icon: <ShieldCheck className="size-4" />,
          disabled: domains.length === 0,
          onSelect: () => {
            void handleRepairDomains(domains.map(d => d.domain))
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={4} columns={7} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => {
            void loadWorkspace()
          }}
        />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={r => r.domain}
          getRowLabel={r => r.domain}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={tx('Search domains...', 'ابحث في النطاقات...')}
          searchMatcher={(r, q) => r.domain.toLowerCase().includes(q)}
          emptyTitle={tx('No hosted domains', 'لا توجد نطاقات مستضافة')}
          emptyDescription={tx('Add a domain to inspect SPF, DKIM, DMARC, MX, and PTR records.', 'أضف نطاقاً لفحص سجلات SPF وDKIM وDMARC وMX وPTR.')}
          toolbarExtra={
            checkedAt ? (
              <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                {tx('Last checked:', 'آخر فحص:')} <LtrCode>{formatDateTime(checkedAt, locale)}</LtrCode>
              </span>
            ) : undefined
          }
        />
      )}

      {/* Inspect & Copy DNS Records Drawer */}
      <Drawer
        open={Boolean(inspectedRow)}
        onOpenChange={(open) => {
          if (!open) setInspectDomain(null)
        }}
        title={tx('Email authentication & DNS', 'مصادقة البريد وسجلات DNS')}
        description={inspectedRow?.domain}
        footer={
          inspectedRow ? (
            <Button
              variant="primary"
              leadingIcon={<Wrench className="size-4" />}
              loading={repairingDomain === inspectedRow.domain}
              onClick={() => { void handleRepairDomains([inspectedRow.domain]) }}
            >
              {tx('1-Click repair DNS records', 'إصلاح سجلات DNS بنقرة واحدة')}
            </Button>
          ) : undefined
        }
      >
        {inspectedRow && (
          <div className="space-y-6">
            {inspectedRow.inspection ? (
              <div className="space-y-3">
                <h3 className="m-0 text-[16px] font-semibold text-text">
                  {tx('Live inspection matrix', 'نتائج الفحص المباشر')}
                </h3>
                {(
                  [
                    ['MX', inspectedRow.inspection.mx],
                    ['SPF', inspectedRow.inspection.spf],
                    ['DKIM', inspectedRow.inspection.dkim],
                    ['DMARC', inspectedRow.inspection.dmarc],
                    ['PTR', inspectedRow.inspection.ptr],
                  ] as const
                ).map(([label, check]) => (
                  <Card key={label} className="space-y-1.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-semibold text-text">{label}</span>
                      {renderCheckCell(check)}
                    </div>
                    <p className="m-0 text-[12px] text-muted font-mono"><LtrCode>{check.cause}</LtrCode></p>
                  </Card>
                ))}
              </div>
            ) : (
              <p className="m-0 text-[13px] text-muted">
                {tx('Run the deliverability check to inspect live DNS records.', 'شغّل الفحص لعرض حالة سجلات DNS الحية.')}
              </p>
            )}

            <div className="space-y-3 pt-4 border-t border-line">
              <h3 className="m-0 text-[16px] font-semibold text-text">
                {tx('Copyable DNS records', 'سجلات DNS للنسخ')}
              </h3>
              {dnsRecordsToCopy.length === 0 ? (
                <p className="m-0 text-[13px] text-muted">
                  {tx(
                    'Click "1-Click repair DNS records" to provision and display SPF, DKIM, and DMARC records.',
                    'انقر على "إصلاح سجلات DNS بنقرة واحدة" لإنشاء وعرض سجلات SPF وDKIM وDMARC.',
                  )}
                </p>
              ) : (
                <div className="space-y-3">
                  {dnsRecordsToCopy.map(rec => (
                    <Card key={rec.label} className="space-y-2">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                          <StatusBadge tone="info" label={rec.type} />
                          <span className="font-semibold text-text">{rec.label}</span>
                        </div>
                        <CopyButton value={rec.value} label={tx('Copy value', 'نسخ القيمة')} />
                      </div>
                      <div className="text-[12px] text-muted">
                        {tx('Host:', 'المضيف:')} <LtrCode>{rec.host}</LtrCode>
                      </div>
                      <pre
                        tabIndex={0}
                        dir="ltr"
                        className="m-0 rounded-control bg-subtle border border-line p-2.5 text-[12px] font-mono break-all whitespace-pre-wrap"
                      >
                        <LtrCode>{rec.value}</LtrCode>
                      </pre>
                    </Card>
                  ))}
                </div>
              )}
            </div>
          </div>
        )}
      </Drawer>
    </EmailPageShell>
  )
}
