import { ClipboardList, Mail, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useSearchParams } from 'react-router'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableBulkAction,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { MailProviderDrawer } from './MailProviderDrawer.tsx'
import { ProviderRecords } from './ProviderRecords.tsx'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DnsRecordItem,
  DnsRecordType,
  DnsZoneItem,
  DomainWorkspaceResponse,
  WorkspacePageProps,
} from './types.ts'
import { RECORD_TYPES, TTL_MAX, VALUE_EXAMPLE } from './types.ts'
import './messages.ts'

const RECORD_NAME_RE = /^(@|\*|(\*\.)?[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?(\.[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?)*)$/
const IPV4_RE = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/
const IPV6_RE = /^[0-9a-fA-F:]+$/
const HOST_RE = /^(?=.{1,253}$)[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9])?(?:\.[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9])?)*\.?$/
const PRIORITY_MAX = 65_535
const DEFAULT_TTL = 14400

function isValidIpv6(value: string): boolean {
  if (!IPV6_RE.test(value) || !value.includes(':')) return false
  try {
    const parsed = new URL(`http://[${value}]/`)
    return parsed.hostname.startsWith('[') && parsed.hostname.endsWith(']')
  } catch {
    return false
  }
}

function serializeRecords(records: readonly DnsRecordItem[], zoneName: string): Record<string, unknown>[] {
  return records.map(record => {
    const row: Record<string, unknown> = {
      id: record.id,
      zone: record.zone || zoneName,
      name: record.name,
      type: record.type,
      ttl: record.ttl,
      content: record.content,
    }
    if (record.priority !== null) {
      row.priority = record.priority
    }
    return row
  })
}

export function ZoneEditorPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const [searchParams, setSearchParams] = useSearchParams()

  const [pickedZoneName, setSelectedZoneName] = useState('')
  const [typeFilter, setTypeFilter] = useState<'ALL' | DnsRecordType>('ALL')
  const { data, loading, error: dataError, reload: loadAll } = useLiveResource(async (signal) => {
    const [zonesRes, domRes] = await Promise.allSettled([
      apiGet<{ zones: DnsZoneItem[] }>('/api/dns/zones', { signal }),
      apiGet<DomainWorkspaceResponse>('/api/domains', { signal }),
    ])
    if (zonesRes.status === 'rejected') throw zonesRes.reason
    const loadedZones = zonesRes.value.zones ?? []
    const ownedNames = Array.from(new Set([
      ...loadedZones.map(z => z.name),
      ...(domRes.status === 'fulfilled' ? domRes.value.domains.map(d => d.name) : []),
    ])).sort()
    return {
      zones: loadedZones,
      domainNames: ownedNames,
      domainsFailure: domRes.status === 'rejected' ? (domRes.reason as unknown) : null,
    }
  })
  const loadError = dataError ? parseApiError(dataError, t('states.errorDefaultBody')).message : null
  // Without the domain list the picker holds only domains that already have a zone.
  const domainsError = data?.domainsFailure ? parseApiError(data.domainsFailure, t('states.errorDefaultBody')).message : null
  const zones = useMemo(() => data?.zones ?? [], [data])
  const domainNames = useMemo(() => data?.domainNames ?? [], [data])
  const requestedZone = searchParams.get('zone')?.toLowerCase()
  const selectedZoneName = useMemo(() => {
    if (requestedZone && domainNames.includes(requestedZone)) return requestedZone
    if (pickedZoneName && domainNames.includes(pickedZoneName)) return pickedZoneName
    return zones[0]?.name ?? domainNames[0] ?? ''
  }, [requestedZone, pickedZoneName, zones, domainNames])

  // Add/Edit record Drawer
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingRecord, setEditingRecord] = useState<DnsRecordItem | null>(null)
  const [recType, setRecType] = useState<DnsRecordType>('A')
  const [recName, setRecName] = useState('@')
  const [recTtl, setRecTtl] = useState(String(DEFAULT_TTL))
  const [recPriority, setRecPriority] = useState('10')
  const [recContent, setRecContent] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [drawerRevision, setDrawerRevision] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  // Delete ConfirmDialogs
  const [deleteRecordTargets, setDeleteRecordTargets] = useState<readonly DnsRecordItem[] | null>(null)
  const [deleteZoneOpen, setDeleteZoneOpen] = useState(false)
  const [providerOpen, setProviderOpen] = useState(false)
  const [recordsOpen, setRecordsOpen] = useState(false)

  const activeZone = useMemo(
    () => zones.find(z => z.name === selectedZoneName) ?? null,
    [zones, selectedZoneName],
  )

  const filteredRecords = useMemo(() => {
    const recs = activeZone?.records ?? []
    if (typeFilter === 'ALL') return recs
    return recs.filter(r => r.type === typeFilter)
  }, [activeZone?.records, typeFilter])

  const saveZoneRecords = useCallback(async (
    zoneName: string,
    nextRecords: readonly DnsRecordItem[],
    expectedRevision: string | null,
  ) => {
    const res = await apiPut<{ zone: Omit<DnsZoneItem, 'revision'>; revision: string }>(
      `/api/dns/zones/${encodeURIComponent(zoneName)}`,
      {
        records: serializeRecords(nextRecords, zoneName),
        expectedZoneRevision: expectedRevision,
      },
    )
    const updatedZone: DnsZoneItem = { ...res.zone, revision: res.revision }
    await loadAll()
    return updatedZone
  }, [loadAll])

  const openAddDrawer = useCallback(() => {
    setEditingRecord(null)
    setRecType('A')
    setRecName('@')
    setRecTtl(String(DEFAULT_TTL))
    setRecPriority('10')
    setRecContent('')
    setFormError(null)
    setDrawerRevision(activeZone?.revision ?? null)
    setDrawerOpen(true)
  }, [activeZone?.revision])

  const openEditDrawer = useCallback((record: DnsRecordItem) => {
    setEditingRecord(record)
    setRecType(record.type)
    setRecName(record.name)
    setRecTtl(String(record.ttl))
    setRecPriority(record.priority !== null ? String(record.priority) : '10')
    setRecContent(record.content)
    setFormError(null)
    setDrawerRevision(activeZone?.revision ?? null)
    setDrawerOpen(true)
  }, [activeZone?.revision])

  const validateRecordForm = useCallback((): { ok: true; record: DnsRecordItem } | { ok: false; message: string } => {
    const name = recName.trim().toLowerCase()
    if (!RECORD_NAME_RE.test(name)) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidName') }
    }
    const ttlNum = Number(recTtl.trim() || String(DEFAULT_TTL))
    if (!Number.isSafeInteger(ttlNum) || ttlNum < 0 || ttlNum > TTL_MAX) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidTtl') }
    }
    const needsPriority = recType === 'MX' || recType === 'SRV'
    let priority: number | null = null
    if (needsPriority) {
      const pNum = Number(recPriority.trim())
      if (!Number.isSafeInteger(pNum) || pNum < 0 || pNum > PRIORITY_MAX) {
        return { ok: false, message: t('xpanelDomains.zoneEditor.invalidPriority') }
      }
      priority = pNum
    }
    const content = recContent.trim()
    if (!content) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidValue') }
    }
    if (recType === 'A' && !IPV4_RE.test(content)) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidIpv4') }
    }
    if (recType === 'AAAA' && !isValidIpv6(content)) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidIpv6') }
    }
    if ((recType === 'CNAME' || recType === 'MX' || recType === 'NS' || recType === 'PTR') && !HOST_RE.test(content.toLowerCase())) {
      return { ok: false, message: t('xpanelDomains.zoneEditor.invalidHost') }
    }
    return {
      ok: true,
      record: {
        id: editingRecord?.id ?? crypto.randomUUID(),
        zone: selectedZoneName,
        name,
        type: recType,
        ttl: ttlNum,
        content,
        priority,
      },
    }
  }, [recName, recTtl, recType, recPriority, recContent, editingRecord?.id, selectedZoneName, t])

  const handleSaveRecord = async () => {
    if (!selectedZoneName) return
    const check = validateRecordForm()
    if (!check.ok) {
      setFormError(check.message)
      return
    }
    setSaving(true)
    setFormError(null)
    try {
      const currentRecords = activeZone?.records ?? []
      const nextRecords = editingRecord
        ? currentRecords.map(r => (r.id === editingRecord.id ? check.record : r))
        : [...currentRecords, check.record]
      await saveZoneRecords(selectedZoneName, nextRecords, drawerRevision)
      setDrawerOpen(false)
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      setFormError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const putBack = async (zoneName: string, records: readonly DnsRecordItem[], revision: string | null) => {
    try {
      await saveZoneRecords(zoneName, records, revision)
      pushToast({ title: t('xpanelDomains.common.saved'), tone: 'ok' })
    } catch (err) {
      pushToast({ title: parseApiError(err, t('xpanelDomains.common.saveFailed')).message, tone: 'bad' })
    }
  }

  const routeBack = async (domain: string, mode: string) => {
    try {
      const { revision } = await apiGet<{ revision: string }>('/api/account/mailx/routing')
      await apiPut('/api/account/mailx/routing', { domain, mode, expectedRevision: revision })
    } catch (err) {
      pushToast({ title: parseApiError(err, t('xpanelDomains.common.saveFailed')).message, tone: 'bad' })
    }
  }

  const handleDeleteRecord = async () => {
    if (!deleteRecordTargets || !activeZone) return
    const ids = new Set(deleteRecordTargets.map(r => r.id))
    const previousRecords = activeZone.records
    const nextRecords = previousRecords.filter(r => !ids.has(r.id))
    const updated = await saveZoneRecords(activeZone.name, nextRecords, activeZone.revision)
    pushToast({
      title: t('xpanelDomains.common.deleted'),
      description: deleteRecordTargets.map(r => `${r.name} (${r.type})`).join(', '),
      tone: 'ok',
      onUndo: () => putBack(updated.name, previousRecords, updated.revision),
    })
  }

  const handleDeleteZone = async () => {
    if (!activeZone) return
    await apiDelete(`/api/dns/zones/${encodeURIComponent(activeZone.name)}`, {
      expectedZoneRevision: activeZone.revision,
    })
    await loadAll()
    pushToast({ title: t('xpanelDomains.common.deleted'), description: activeZone.name, tone: 'ok' })
  }

  const bulkActions = useMemo<DataTableBulkAction<DnsRecordItem>[]>(() => [
    {
      id: 'delete-selected',
      label: t('common.delete'),
      variant: 'danger',
      onAction: rows => setDeleteRecordTargets(rows),
    },
  ], [t])

  const columns = useMemo<DataTableColumn<DnsRecordItem>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDomains.zoneEditor.recordName'),
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.name}</Bdi></span>,
    },
    {
      id: 'type',
      header: t('xpanelDomains.zoneEditor.recordType'),
      sortValue: r => r.type,
      mobileRole: 'secondary',
      cell: r => <StatusBadge tone="info" label={r.type} />,
    },
    {
      id: 'ttl',
      header: 'TTL',
      numeric: true,
      sortValue: r => r.ttl,
      mobileRole: 'metric',
      cell: r => (
        <span className="tabular-nums whitespace-nowrap text-[13px] text-text-2">
          {`${formatNumber(r.ttl, locale)} (${formatDuration(r.ttl, locale)})`}
        </span>
      ),
    },
    {
      id: 'content',
      header: t('xpanelDomains.zoneEditor.recordValue'),
      sortValue: r => r.content,
      cell: r => (
        <div className="font-mono text-[13px] text-text wrap-anywhere">
          {r.priority !== null && (
            <span className="me-2 font-semibold text-muted tabular-nums">
              [{formatNumber(r.priority, locale)}]
            </span>
          )}
          <Bdi>{r.content}</Bdi>
        </div>
      ),
    },
  ], [t, locale])

  const rowActions = useMemo<readonly RowAction<DnsRecordItem>[]>(() => [
    {
      id: 'edit',
      action: r => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={`${t('common.edit')} ${r.name} ${r.type}`}
          onClick={() => openEditDrawer(r)}
        >
          <Pencil className="size-4" />
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={`${t('common.delete')} ${r.name} ${r.type}`}
          onClick={() => setDeleteRecordTargets([r])}
        >
          <Trash2 className="size-4 text-bad" />
        </Button>
      ),
    },
  ], [t, openEditDrawer])

  const needsPriority = recType === 'MX' || recType === 'SRV'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={page.disposition ?? 'verified'}
            detail={activeZone ? `${t('xpanelDomains.zoneEditor.serialLabel')}: ${String(activeZone.serial)}` : undefined}
          />
        }
        primaryAction={{
          label: t('xpanelDomains.zoneEditor.addRecord'),
          icon: <Plus className="size-4" />,
          disabled: !selectedZoneName,
          onClick: openAddDrawer,
        }}
        secondaryActions={[
          {
            id: 'provider-records',
            label: t('xpanelDomains.providerRecords.drawer'),
            icon: <ClipboardList className="size-4" />,
            disabled: !activeZone,
            onSelect: () => setRecordsOpen(true),
          },
          {
            id: 'mail-provider',
            label: t('xpanelDomains.mailProvider.title'),
            icon: <Mail className="size-4" />,
            disabled: !activeZone?.revision,
            onSelect: () => setProviderOpen(true),
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAll()
            },
          },
          {
            id: 'delete-zone',
            label: t('xpanelDomains.zoneEditor.deleteZone'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            disabled: !activeZone,
            onSelect: () => setDeleteZoneOpen(true),
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={loadAll}
        />
      ) : loading && zones.length === 0 && domainNames.length === 0 ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <>
          {domainsError && (
            <ErrorState tone="warn" title={t('states.partialDataTitle')} message={domainsError} onRetry={loadAll} />
          )}
          {activeZone && <ProviderRecords key={activeZone.name} zone={activeZone.name} open={recordsOpen} onOpenChange={setRecordsOpen} />}
          <DataTable
            rows={filteredRecords}
            columns={columns}
            rowActions={rowActions}
            getRowId={r => r.id}
            getRowLabel={r => `${r.name} ${r.type}`}
            selectable
            bulkActions={bulkActions}
            searchable
            searchPlaceholder={t('xpanelDomains.zoneEditor.searchPlaceholder')}
            searchMatcher={(r, q) => r.name.toLowerCase().includes(q) || r.content.toLowerCase().includes(q) || r.type.toLowerCase().includes(q)}
            toolbarExtra={
              <div className="flex flex-wrap items-center gap-2">
                <div className="min-w-[190px]">
                  <Select
                    ariaLabel={t('xpanelDomains.zoneEditor.zoneLabel')}
                    value={selectedZoneName}
                    onValueChange={(next) => {
                      setSelectedZoneName(next)
                      setSearchParams({ zone: next }, { replace: true })
                    }}
                    options={domainNames.map(name => ({ value: name, label: name }))}
                  />
                </div>
                <div className="min-w-[130px]">
                  <Select
                    ariaLabel={t('xpanelDomains.zoneEditor.recordType')}
                    value={typeFilter}
                    onValueChange={v => setTypeFilter(v as 'ALL' | DnsRecordType)}
                    options={[
                      { value: 'ALL', label: t('xpanelDomains.zoneEditor.filterAll') },
                      ...RECORD_TYPES.map(rt => ({ value: rt, label: rt })),
                    ]}
                  />
                </div>
              </div>
            }
            emptyTitle={activeZone ? t('states.emptyDefaultTitle') : t('xpanelDomains.zoneEditor.uncreatedZoneTitle')}
            emptyDescription={activeZone ? t('xpanelDomains.zoneEditor.emptyZoneDesc') : t('xpanelDomains.zoneEditor.uncreatedZoneDesc')}
            emptyAction={
              selectedZoneName ? (
                <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openAddDrawer}>
                  {t('xpanelDomains.zoneEditor.addRecord')}
                </Button>
              ) : undefined
            }
          />
        </>
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={(open) => {
          if (!open && !saving) setDrawerOpen(false)
        }}
        title={editingRecord ? t('xpanelDomains.zoneEditor.editRecord') : t('xpanelDomains.zoneEditor.addRecord')}
        description={selectedZoneName}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={saving}
              onClick={() => {
                void handleSaveRecord()
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {formError && <ErrorState message={formError} />}
          <Field label={t('xpanelDomains.zoneEditor.recordType')} required>
            {({ id }) => (
              <Select
                id={id}
                value={recType}
                onValueChange={v => setRecType(v as DnsRecordType)}
                options={RECORD_TYPES.map(rt => ({ value: rt, label: rt }))}
              />
            )}
          </Field>
          <Field label={t('xpanelDomains.zoneEditor.recordName')} required hint={t('xpanelDomains.zoneEditor.recordNameHint')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={recName}
                onChange={e => setRecName(e.target.value)}
                placeholder="@"
                technicalLtr
              />
            )}
          </Field>
          <Field label={t('xpanelDomains.zoneEditor.ttlSeconds')} required>
            {({ id }) => (
              <Input
                id={id}
                type="number"
                min={0}
                max={TTL_MAX}
                value={recTtl}
                onChange={e => setRecTtl(e.target.value)}
                technicalLtr
              />
            )}
          </Field>
          {needsPriority && (
            <Field label={t('xpanelDomains.zoneEditor.priority')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  min={0}
                  max={PRIORITY_MAX}
                  value={recPriority}
                  onChange={e => setRecPriority(e.target.value)}
                  technicalLtr
                />
              )}
            </Field>
          )}
          <Field label={t('xpanelDomains.zoneEditor.recordValue')} required>
            {({ id }) => (
              <Input
                id={id}
                value={recContent}
                onChange={e => setRecContent(e.target.value)}
                placeholder={VALUE_EXAMPLE[recType]}
                technicalLtr
              />
            )}
          </Field>
        </div>
      </Drawer>

      {providerOpen && activeZone?.revision && (
        <MailProviderDrawer
          zone={activeZone.name}
          revision={activeZone.revision}
          onClose={() => setProviderOpen(false)}
          onSaved={(saved) => {
            const { name, records } = activeZone
            setProviderOpen(false)
            void loadAll()
            pushToast({
              title: t('xpanelDomains.mailProvider.saved'),
              tone: 'ok',
              onUndo: async () => {
                await putBack(name, records, saved.revision)
                if (saved.routing && saved.routing.before !== saved.routing.after) await routeBack(saved.domain, saved.routing.before)
              },
            })
          }}
        />
      )}

      <ConfirmDialog
        reversible
        open={Boolean(deleteRecordTargets)}
        onOpenChange={(open) => {
          if (!open) setDeleteRecordTargets(null)
        }}
        title={t('xpanelDomains.zoneEditor.deleteRecordTitle')}
        description={t('xpanelDomains.zoneEditor.deleteRecordDesc')}
        targetLabel={deleteRecordTargets?.map(r => `${r.name} (${r.type})`).join(', ') ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteRecord}
      />

      <ConfirmDialog
        reversible={false}
        open={deleteZoneOpen}
        onOpenChange={setDeleteZoneOpen}
        title={t('xpanelDomains.zoneEditor.deleteZoneTitle')}
        description={t('xpanelDomains.zoneEditor.deleteZoneDesc')}
        targetLabel={activeZone?.name ?? ''}
        destructive
        confirmLabel={t('xpanelDomains.zoneEditor.deleteZone')}
        onConfirm={handleDeleteZone}
      />
    </div>
  )
}
