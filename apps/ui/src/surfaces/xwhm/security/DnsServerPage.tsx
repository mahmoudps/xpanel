import { useMemo, useState } from 'react'
import { CheckCircle2, RefreshCw, Save, SearchCheck } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Dialog,
  Field,
  Input,
  LiveFormNotice,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

interface DnsZoneRow {
  readonly zone: string
  readonly desired: boolean | null
  readonly stateSerial: number | null
  readonly file: 'parsed' | 'missing' | 'malformed' | 'too-large' | 'not-regular' | 'unreadable' | 'not-read'
  readonly fileSerial: number | null
  readonly sizeBytes: number | null
}

interface DnsServiceDetail {
  readonly kind: 'dns'
  readonly observedAt: string
  readonly service: { readonly id: string; readonly label: string; readonly unit: string | null; readonly state: string } | null
  readonly control: { readonly state: 'reachable' | 'unreachable' | 'unavailable'; readonly version: string | null }
  readonly zoneDir: string
  readonly directory: 'read' | 'missing' | 'unavailable'
  readonly savedState: 'read' | 'unavailable'
  readonly otherEntries: number
  readonly truncated: boolean
  readonly zones: readonly DnsZoneRow[]
}

interface DnsZoneCheck {
  readonly zone: string
  readonly observedAt: string
  readonly state: 'passed' | 'failed' | 'unavailable'
  readonly records: number | null
  readonly errors: number | null
  readonly warnings: number | null
  readonly messages: readonly string[]
}

interface NameserverReportZone {
  readonly zone: string
  readonly nameservers: readonly string[]
  readonly mismatches?: readonly string[]
  readonly status?: string
}

interface NameserverReportResponse {
  readonly zones?: readonly NameserverReportZone[]
  readonly serverNameservers?: readonly string[]
}

interface ServerSettingsResp {
  readonly settings: Record<string, unknown> & {
    readonly nameservers?: string[]
    readonly defaultTtl?: number
  } | null
}

export function DnsServerPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'zones' | 'settings' | 'delegation'>('zones')
  const [saving, setSaving] = useState(false)
  const { data, loading, error, reload: loadData } = useLiveResource(
    async (signal) => {
      const [detailRes, settingsRes, reportRes] = await Promise.allSettled([
        apiGet<DnsServiceDetail>('/api/server/services/dns', { signal }),
        apiGet<ServerSettingsResp>('/api/server/settings', { signal }),
        apiGet<NameserverReportResponse>('/api/server/dns/nameserver-report', { signal }),
      ])
      if (settingsRes.status === 'rejected' && detailRes.status === 'rejected') throw settingsRes.reason
      return {
        detail: detailRes.status === 'fulfilled' ? detailRes.value : null,
        settings: settingsRes.status === 'fulfilled' ? settingsRes.value.settings : null,
        report: reportRes.status === 'fulfilled' ? reportRes.value : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const dnsDetail = data?.detail ?? null
  const report = data?.report ?? null
  const serverSettings = data?.settings ?? null

  const savedSettings = useMemo(
    () =>
      serverSettings
        ? {
            nameserversText: joinLineList(serverSettings.nameservers),
            defaultTtl: String(serverSettings.defaultTtl ?? 3600),
          }
        : null,
    [serverSettings],
  )
  const settingsForm = useLiveForm(savedSettings, { nameserversText: '', defaultTtl: '3600' })
  const { nameserversText, defaultTtl } = settingsForm.values
  const setNameserversText = (value: string) => settingsForm.set('nameserversText', value)
  const setDefaultTtl = (value: string) => settingsForm.set('defaultTtl', value)

  const [checkZoneName, setCheckZoneName] = useState<string | null>(null)
  const [checkLoading, setCheckLoading] = useState(false)
  const [checkResult, setCheckResult] = useState<DnsZoneCheck | null>(null)

  const handleSaveSettings = async () => {
    if (!serverSettings) return
    setSaving(true)
    try {
      const nameservers = parseLineList(nameserversText)
      const ttl = Number(defaultTtl)
      const payload = {
        ...serverSettings,
        nameservers,
        defaultTtl: ttl,
        markSetupComplete: false,
      }
      await apiPut('/api/server/settings', payload)
      settingsForm.markSaved()
      pushToast({
        tone: 'ok',
        title: text('DNS server defaults saved', 'تم حفظ إعدادات خادم DNS'),
      })
      await loadData()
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

  const runZoneCheck = async (zone: string) => {
    setCheckZoneName(zone)
    setCheckResult(null)
    setCheckLoading(true)
    try {
      const res = await apiGet<DnsZoneCheck>(`/api/server/services/dns/zone-check?zone=${encodeURIComponent(zone)}`)
      setCheckResult(res)
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Zone check failed', 'فشل فحص المنطقة'),
        description: describeApiError(err, locale).message,
      })
      setCheckZoneName(null)
    } finally {
      setCheckLoading(false)
    }
  }

  const zoneColumns = useMemo<DataTableColumn<DnsZoneRow>[]>(
    () => [
      {
        id: 'zone',
        header: text('Zone', 'المنطقة'),
        sortValue: (row) => row.zone,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.zone}</Bdi>
          </span>
        ),
      },
      {
        id: 'serial',
        header: text('SOA serial (saved / file)', 'الرقم التسلسلي (محفوظ / ملف)'),
        sortValue: (row) => row.stateSerial ?? 0,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] tabular-nums text-text-2">
            <Bdi>{`${row.stateSerial ?? '—'} / ${row.fileSerial ?? '—'}`}</Bdi>
          </span>
        ),
      },
      {
        id: 'size',
        header: text('Size', 'الحجم'),
        numeric: true,
        sortValue: (row) => row.sizeBytes ?? 0,
        cell: (row) => (row.sizeBytes !== null ? formatBytes(row.sizeBytes, locale) : '—'),
      },
      {
        id: 'file',
        header: text('Zone file state', 'حالة ملف المنطقة'),
        sortValue: (row) => row.file,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.file === 'parsed'
              ? row.stateSerial === row.fileSerial
                ? 'ok'
                : 'warn'
              : row.file === 'missing'
                ? 'warn'
                : 'bad'
          return <StatusBadge tone={tone} label={stateLabel(locale, row.file)} />
        },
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
              leadingIcon={<SearchCheck className="size-3.5" aria-hidden="true" />}
              onClick={() => void runZoneCheck(row.zone)}
            >
              {text('Check zone', 'فحص المنطقة')}
            </Button>
          </div>
        ),
      },
    ],
    [text, locale],
  )

  const reportColumns = useMemo<DataTableColumn<NameserverReportZone>[]>(
    () => [
      {
        id: 'zone',
        header: text('Zone', 'المنطقة'),
        sortValue: (row) => row.zone,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.zone}</Bdi>
          </span>
        ),
      },
      {
        id: 'nameservers',
        header: text('Zone NS records', 'سجلات NS للمنطقة'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.nameservers.join(', ') || '—'}</Bdi>
          </span>
        ),
      },
      {
        id: 'status',
        header: text('Delegation', 'التفويض'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.mismatches && row.mismatches.length > 0 ? 'warn' : 'ok'}
            label={row.status ?? (row.mismatches?.length ? text('Mismatch', 'عدم تطابق') : text('Aligned', 'متوافق'))}
          />
        ),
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
        disabled: saving || !serverSettings,
        onClick: () => void handleSaveSettings(),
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
        onValueChange={(next) => setTab(next as 'zones' | 'settings' | 'delegation')}
        items={[
          {
            value: 'zones',
            label: text('PowerDNS & zone files ({count})', 'PowerDNS وملفات المناطق ({count})', {
              count: formatNum(dnsDetail?.zones.length ?? 0),
            }),
            content: dnsDetail ? (
              <div className="space-y-6">
                <DataTable
                  rows={dnsDetail.zones}
                  columns={zoneColumns}
                  getRowId={(row) => row.zone}
                  getRowLabel={(row) => row.zone}
                  searchPlaceholder={text('Search zones...', 'ابحث في المناطق...')}
                  searchMatcher={(row, q) => row.zone.toLowerCase().includes(q)}
                />
                <FactGrid
                  columns={4}
                  items={[
                    {
                      id: 'pdns-svc',
                      label: text('PowerDNS daemon', 'خدمة PowerDNS'),
                      value: stateLabel(locale, dnsDetail.service?.state ?? 'unavailable'),
                      badge: {
                        tone: dnsDetail.service?.state === 'active' ? 'ok' : 'warn',
                        label: dnsDetail.service?.unit ?? 'pdns.service',
                      },
                    },
                    {
                      id: 'pdns-ctrl',
                      label: text('Control channel', 'قناة التحكم'),
                      value: dnsDetail.control.version ? `PowerDNS ${dnsDetail.control.version}` : stateLabel(locale, dnsDetail.control.state),
                      technical: Boolean(dnsDetail.control.version),
                    },
                    {
                      id: 'zoneDir',
                      label: text('Zone directory', 'مجلد المناطق'),
                      value: dnsDetail.zoneDir,
                      technical: true,
                    },
                    {
                      id: 'observedAt',
                      label: text('Last observed', 'آخر رصد'),
                      value: (
                        <span data-ds-ts="true">
                          <Bdi>{formatTs(dnsDetail.observedAt)}</Bdi>
                        </span>
                      ),
                    },
                  ]}
                />
              </div>
            ) : (
              <HostNoticeCard
                title={text('PowerDNS host observation unavailable', 'ملاحظة PowerDNS من المضيف غير متاحة')}
                message={text(
                  'Connect the host agent to inspect live PowerDNS zone files and run pdnsutil checks.',
                  'قم بتوصيل وكيل المضيف لفحص ملفات مناطق PowerDNS وتشغيل فحوصات pdnsutil.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'settings',
            label: text('Nameservers & default TTL', 'خوادم الأسماء وTTL الافتراضي'),
            content: (
              <Card>
                <CardHeader
                  title={text('Authoritative DNS defaults', 'الإعدادات الافتراضية لخادم DNS')}
                  subtitle={text(
                    'Default nameservers and record TTL applied to newly provisioned DNS zones.',
                    'خوادم الأسماء الافتراضية ومدة TTL المطبقة على مناطق DNS الجديدة.',
                  )}
                />
                <CardBody>
                  <div className="ds-form max-w-xl">
                    <LiveFormNotice form={settingsForm} />
                    <ListTextareaField
                      label={text('Default nameservers (one hostname per line)', 'خوادم الأسماء الافتراضية (اسم مضيف واحد في كل سطر)')}
                      value={nameserversText}
                      onChange={setNameserversText}
                      placeholder={'ns1.example.com\nns2.example.com'}
                      rows={4}
                    />
                    <Field
                      label={text('Default record TTL (seconds)', 'مدة TTL الافتراضية للسجلات (بالثواني)')}
                      hint={text('Range: 60 to 86400 seconds.', 'النطاق: من 60 إلى 86400 ثانية.')}
                    >
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          value={defaultTtl}
                          onChange={(e) => setDefaultTtl(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSaveSettings()}>
                    {text('Review & apply', 'مراجعة وتطبيق')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'delegation',
            label: text('Nameserver report', 'تقرير خوادم الأسماء'),
            content: (
              <DataTable
                rows={report?.zones ?? []}
                columns={reportColumns}
                getRowId={(row) => row.zone}
                getRowLabel={(row) => row.zone}
                searchPlaceholder={text('Search zones...', 'ابحث في المناطق...')}
                searchMatcher={(row, q) => row.zone.toLowerCase().includes(q)}
                emptyTitle={text('No delegation report rows', 'لا توجد بيانات لتقرير التفويض')}
                emptyDescription={text(
                  'Provision DNS zones to inspect nameserver delegation consistency.',
                  'أنشئ مناطق DNS لعرض تناسق تفويض خوادم الأسماء.',
                )}
              />
            ),
          },
        ]}
      />

      <Dialog
        open={Boolean(checkZoneName)}
        onOpenChange={(open) => {
          if (!open) setCheckZoneName(null)
        }}
        title={text('Zone syntax check', 'فحص صياغة المنطقة')}
        description={checkZoneName ?? undefined}
        footer={
          <Button variant="secondary" onClick={() => setCheckZoneName(null)}>
            {text('Close', 'إغلاق')}
          </Button>
        }
      >
        {checkLoading ? (
          <p className="text-[14px] text-muted">{text('Running pdnsutil check-zone...', 'جارٍ تشغيل pdnsutil check-zone...')}</p>
        ) : checkResult ? (
          <div className="space-y-4">
            <div className="flex flex-wrap items-center gap-3">
              <StatusBadge
                tone={checkResult.state === 'passed' ? 'ok' : checkResult.state === 'failed' ? 'bad' : 'warn'}
                label={stateLabel(locale, checkResult.state)}
                icon={checkResult.state === 'passed' ? <CheckCircle2 className="size-3.5" aria-hidden="true" /> : undefined}
              />
              {checkResult.records !== null && (
                <span className="text-[13px] text-text-2 tabular-nums">
                  {text('{records} records, {errors} errors, {warnings} warnings', '{records} سجل، {errors} خطأ، {warnings} تحذير', {
                    records: formatNum(checkResult.records),
                    errors: formatNum(checkResult.errors ?? 0),
                    warnings: formatNum(checkResult.warnings ?? 0),
                  })}
                </span>
              )}
            </div>
            {checkResult.messages.length > 0 && (
              <pre className="max-h-64 overflow-y-auto rounded-control bg-code p-3 font-mono text-[12px] text-code-text">
                {checkResult.messages.join('\n')}
              </pre>
            )}
          </div>
        ) : null}
      </Dialog>
    </SecurityPageShell>
  )
}
