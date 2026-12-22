import { useMemo, useState } from 'react'
import { CheckCircle2, RefreshCw, Save, SearchCheck } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CutNotice,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  StatusBadge,
  Tabs,
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  /** The NS records at the top of the zone, and the names its owner's zones are given. */
  readonly nameservers: readonly string[]
  readonly expected: readonly string[]
  readonly state: 'aligned' | 'mismatch' | 'unset'
}

interface NameserverReportResponse {
  readonly zones: readonly NameserverReportZone[]
}

interface ServerSettingsResp {
  readonly settings: Record<string, unknown> & {
    readonly nameservers?: string[]
    readonly defaultTtl?: number
  } | null
}

function NameList({ names }: { readonly names: readonly string[] }) {
  if (!names.length) return <span className="text-muted">—</span>
  return (
    <ul className="font-mono text-[13px] text-text-2">
      {names.map(name => <li key={name}><Bdi>{name}</Bdi></li>)}
    </ul>
  )
}

export function DnsServerPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'zones' | 'settings' | 'delegation'>('zones')
  const [saving, setSaving] = useState(false)
  const settingsCheck = useForm()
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
        reportError: reportRes.status === 'rejected' ? describeApiError(reportRes.reason, locale).message : null,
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
    if (!serverSettings || !settingsCheck.check()) return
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
        title: t('xwhmSecurity.dnsServer.dnsServerDefaultsSaved'),
      })
      await loadData()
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
        title: t('xwhmSecurity.dnsServer.zoneCheckFailed'),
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
        header: t('xwhmSecurity.dnsServer.zone'),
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
        header: t('xwhmSecurity.dnsServer.soaSerialSavedFile'),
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
        header: t('xwhmSecurity.dnsServer.size'),
        numeric: true,
        sortValue: (row) => row.sizeBytes ?? 0,
        cell: (row) => (row.sizeBytes !== null ? formatBytes(row.sizeBytes, locale) : '—'),
      },
      {
        id: 'file',
        header: t('xwhmSecurity.dnsServer.zoneFileState'),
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
    ],
    [t, locale],
  )

  const zoneActions: readonly RowAction<DnsZoneRow>[] = [
    {
      id: 'check',
      action: (row) => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<SearchCheck className="size-3.5" aria-hidden="true" />}
          onClick={() => void runZoneCheck(row.zone)}
        >
          {t('xwhmSecurity.dnsServer.checkZone')}
        </Button>
      ),
    },
  ]

  const reportColumns = useMemo<DataTableColumn<NameserverReportZone>[]>(
    () => [
      {
        id: 'zone',
        header: t('xwhmSecurity.dnsServer.zone'),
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
        header: t('xwhmSecurity.dnsServer.zoneNsRecords'),
        mobileRole: 'secondary',
        cell: (row) => (
          <NameList names={row.nameservers} />
        ),
      },
      {
        id: 'expected',
        header: t('xwhmSecurity.dnsServer.expectedNameservers'),
        cell: (row) => (
          <NameList names={row.expected} />
        ),
      },
      {
        id: 'state',
        header: t('xwhmSecurity.dnsServer.delegation'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.state === 'aligned' ? 'ok' : row.state === 'mismatch' ? 'warn' : 'neutral'}
            label={row.state === 'aligned' ? t('xwhmSecurity.dnsServer.aligned')
              : row.state === 'mismatch' ? t('xwhmSecurity.dnsServer.mismatch') : t('xwhmSecurity.dnsServer.noNameserversSet')}
          />
        ),
      },
    ],
    [t],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={tab === 'settings' ? {
        label: t('xwhmSecurity.common.saveChanges'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !serverSettings,
        onClick: () => void handleSaveSettings(),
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
        onValueChange={(next) => setTab(next as 'zones' | 'settings' | 'delegation')}
        items={[
          {
            value: 'zones',
            label: t('xwhmSecurity.dnsServer.powerdnsZoneFilesCount', {
              count: formatNum(dnsDetail?.zones.length ?? 0),
            }),
            content: dnsDetail ? (
              <div className="space-y-6">
                <DataTable
                  rows={dnsDetail.zones}
                  columns={zoneColumns}
                  rowActions={zoneActions}
                  getRowId={(row) => row.zone}
                  getRowLabel={(row) => row.zone}
                  toolbarExtra={dnsDetail.truncated && <CutNotice shown={dnsDetail.zones.length} />}
                  searchPlaceholder={t('xwhmSecurity.dnsServer.searchZones')}
                  searchMatcher={(row, q) => row.zone.toLowerCase().includes(q)}
                />
                <FactGrid
                  items={[
                    {
                      id: 'pdns-svc',
                      label: t('xwhmSecurity.dnsServer.powerdnsDaemon'),
                      value: stateLabel(locale, dnsDetail.service?.state ?? 'unavailable'),
                      badge: {
                        tone: dnsDetail.service?.state === 'active' ? 'ok' : 'warn',
                        label: dnsDetail.service?.unit ?? 'pdns.service',
                      },
                    },
                    {
                      id: 'pdns-ctrl',
                      label: t('xwhmSecurity.dnsServer.controlChannel'),
                      value: dnsDetail.control.version ? `PowerDNS ${dnsDetail.control.version}` : stateLabel(locale, dnsDetail.control.state),
                      technical: Boolean(dnsDetail.control.version),
                    },
                    {
                      id: 'zoneDir',
                      label: t('xwhmSecurity.dnsServer.zoneDirectory'),
                      value: dnsDetail.zoneDir,
                      technical: true,
                    },
                    {
                      id: 'observedAt',
                      label: t('xwhmSecurity.common.lastObserved'),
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
                title={t('xwhmSecurity.dnsServer.powerdnsHostObservationUnavailable')}
                message={t('xwhmSecurity.dnsServer.connectHostAgentInspectLive')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'settings',
            label: t('xwhmSecurity.dnsServer.nameserversDefaultTtl'),
            content: (
              <Card form={settingsCheck}>
                <CardHeader
                  title={t('xwhmSecurity.dnsServer.authoritativeDnsDefaults')}
                  subtitle={t('xwhmSecurity.dnsServer.defaultNameserversRecordTtlApplied')}
                />
                <CardBody>
                  <LiveFormNotice form={settingsForm} className="mb-4" />
                  <div className="grid gap-4 @min-[50rem]/page:grid-cols-2">
                    <ListTextareaField
                      label={t('xwhmSecurity.dnsServer.defaultNameserversOneHostnamePer')}
                      value={nameserversText}
                      onChange={setNameserversText}
                      placeholder={'ns1.example.com\nns2.example.com'}
                      rows={4}
                    />
                    <Field
                      label={t('xwhmSecurity.dnsServer.defaultRecordTtlSeconds')}
                      hint={t('xwhmSecurity.dnsServer.range6086400Seconds')}
                      required
                    >
                      {({ id }) => (
                        <Input
                          id={id}
                          type="number"
                          min={60}
                          max={86400}
                          step={1}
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
                    {t('xwhmSecurity.common.saveChanges')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
          {
            value: 'delegation',
            label: t('xwhmSecurity.dnsServer.nameserverReport'),
            content: !report ? (
              <ErrorState message={data?.reportError ?? undefined} onRetry={loadData} />
            ) : (
              <DataTable
                rows={report.zones}
                columns={reportColumns}
                getRowId={(row) => row.zone}
                getRowLabel={(row) => row.zone}
                searchPlaceholder={t('xwhmSecurity.dnsServer.searchZones')}
                searchMatcher={(row, q) => row.zone.toLowerCase().includes(q)}
                emptyTitle={t('xwhmSecurity.dnsServer.noDelegationReportRows')}
                emptyDescription={t('xwhmSecurity.dnsServer.provisionDnsZonesInspectNameserver')}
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
        title={t('xwhmSecurity.dnsServer.zoneSyntaxCheck')}
        description={checkZoneName ?? undefined}
        footer={
          <Button variant="secondary" onClick={() => setCheckZoneName(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {checkLoading ? (
          <p className="text-[14px] text-muted">{t('xwhmSecurity.dnsServer.runningPdnsutilCheckzone')}</p>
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
                  {t('xwhmSecurity.dnsServer.recordsRecordsErrorsErrorsWarnings', {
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
