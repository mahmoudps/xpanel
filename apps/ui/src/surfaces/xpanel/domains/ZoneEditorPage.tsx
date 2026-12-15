import { Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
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
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useDomainCopy } from './labels.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DnsRecordItem,
  DnsRecordType,
  DnsZoneItem,
  DomainWorkspaceResponse,
  WorkspacePageProps,
} from './types.ts'

const RECORD_TYPES: readonly DnsRecordType[] = ['A', 'AAAA', 'CNAME', 'MX', 'TXT', 'SRV', 'CAA', 'NS']
const RECORD_NAME_RE = /^(@|\*|(\*\.)?[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?(\.[a-z0-9_]([a-z0-9_-]{0,61}[a-z0-9_])?)*)$/
const IPV4_RE = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/
const IPV6_RE = /^[0-9a-fA-F:]+$/
const HOST_RE = /^(?=.{1,253}$)[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9])?(?:\.[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9])?)*\.?$/
const TTL_MAX = 2_147_483_647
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
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const [searchParams, setSearchParams] = useSearchParams()

  const [zones, setZones] = useState<DnsZoneItem[]>([])
  const [domainNames, setDomainNames] = useState<string[]>([])
  const [selectedZoneName, setSelectedZoneName] = useState('')
  const [typeFilter, setTypeFilter] = useState<'ALL' | DnsRecordType>('ALL')
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)

  // Add/Edit record Drawer
  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingRecord, setEditingRecord] = useState<DnsRecordItem | null>(null)
  const [recType, setRecType] = useState<DnsRecordType>('A')
  const [recName, setRecName] = useState('@')
  const [recTtl, setRecTtl] = useState(String(DEFAULT_TTL))
  const [recPriority, setRecPriority] = useState('10')
  const [recContent, setRecContent] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)

  // Delete ConfirmDialogs
  const [deleteRecordTarget, setDeleteRecordTarget] = useState<DnsRecordItem | null>(null)
  const [deleteZoneOpen, setDeleteZoneOpen] = useState(false)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const [zonesRes, domRes] = await Promise.all([
        apiGet<{ zones: DnsZoneItem[] }>('/api/dns/zones'),
        apiGet<DomainWorkspaceResponse>('/api/domains').catch(() => null),
      ])
      const loadedZones = zonesRes.zones ?? []
      setZones(loadedZones)
      const ownedNames = Array.from(new Set([
        ...loadedZones.map(z => z.name),
        ...(domRes?.domains.map(d => d.name) ?? []),
      ])).sort()
      setDomainNames(ownedNames)

      const requestedZone = searchParams.get('zone')?.toLowerCase()
      setSelectedZoneName(prev => {
        if (requestedZone && ownedNames.includes(requestedZone)) return requestedZone
        if (prev && ownedNames.includes(prev)) return prev
        return loadedZones[0]?.name ?? ownedNames[0] ?? ''
      })
    } catch (err) {
      setLoadError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setLoading(false)
    }
  }, [searchParams, t])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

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
    const res = await apiPut<{ zone: DnsZoneItem; revision: string }>(
      `/api/dns/zones/${encodeURIComponent(zoneName)}`,
      {
        records: serializeRecords(nextRecords, zoneName),
        expectedZoneRevision: expectedRevision,
      },
    )
    const updatedZone: DnsZoneItem = { ...res.zone, revision: res.revision }
    setZones(prev => {
      const exists = prev.some(z => z.name === updatedZone.name)
      return exists ? prev.map(z => (z.name === updatedZone.name ? updatedZone : z)) : [...prev, updatedZone]
    })
    return updatedZone
  }, [])

  const openAddDrawer = useCallback(() => {
    setEditingRecord(null)
    setRecType('A')
    setRecName('@')
    setRecTtl(String(DEFAULT_TTL))
    setRecPriority('10')
    setRecContent('')
    setFormError(null)
    setDrawerOpen(true)
  }, [])

  const openEditDrawer = useCallback((record: DnsRecordItem) => {
    setEditingRecord(record)
    setRecType(record.type)
    setRecName(record.name)
    setRecTtl(String(record.ttl))
    setRecPriority(record.priority !== null ? String(record.priority) : '10')
    setRecContent(record.content)
    setFormError(null)
    setDrawerOpen(true)
  }, [])

  const validateRecordForm = useCallback((): { ok: true; record: DnsRecordItem } | { ok: false; message: string } => {
    const name = recName.trim().toLowerCase()
    if (!RECORD_NAME_RE.test(name)) {
      return { ok: false, message: copy.zoneEditor.invalidName }
    }
    const ttlNum = Number(recTtl.trim() || String(DEFAULT_TTL))
    if (!Number.isSafeInteger(ttlNum) || ttlNum < 0 || ttlNum > TTL_MAX) {
      return { ok: false, message: copy.zoneEditor.invalidTtl }
    }
    const needsPriority = recType === 'MX' || recType === 'SRV'
    let priority: number | null = null
    if (needsPriority) {
      const pNum = Number(recPriority.trim())
      if (!Number.isSafeInteger(pNum) || pNum < 0 || pNum > PRIORITY_MAX) {
        return { ok: false, message: copy.zoneEditor.invalidPriority }
      }
      priority = pNum
    }
    const content = recContent.trim()
    if (!content) {
      return { ok: false, message: copy.zoneEditor.invalidValue }
    }
    if (recType === 'A' && !IPV4_RE.test(content)) {
      return { ok: false, message: copy.zoneEditor.invalidIpv4 }
    }
    if (recType === 'AAAA' && !isValidIpv6(content)) {
      return { ok: false, message: copy.zoneEditor.invalidIpv6 }
    }
    if ((recType === 'CNAME' || recType === 'MX' || recType === 'NS') && !HOST_RE.test(content.toLowerCase())) {
      return { ok: false, message: copy.zoneEditor.invalidHost }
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
  }, [recName, recTtl, recType, recPriority, recContent, editingRecord?.id, selectedZoneName, copy.zoneEditor])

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
      await saveZoneRecords(selectedZoneName, nextRecords, activeZone?.revision ?? null)
      setDrawerOpen(false)
      pushToast({ title: copy.common.saved, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setFormError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const handleDeleteRecord = async () => {
    if (!deleteRecordTarget || !activeZone) return
    const previousRecords = activeZone.records
    const nextRecords = previousRecords.filter(r => r.id !== deleteRecordTarget.id)
    const updated = await saveZoneRecords(activeZone.name, nextRecords, activeZone.revision)
    pushToast({
      title: copy.common.deleted,
      description: `${deleteRecordTarget.name} (${deleteRecordTarget.type})`,
      tone: 'ok',
      onUndo: async () => {
        try {
          await saveZoneRecords(updated.name, previousRecords, updated.revision)
          pushToast({ title: copy.common.saved, tone: 'ok' })
        } catch (err) {
          pushToast({ title: parseApiError(err, copy.common.saveFailed).message, tone: 'bad' })
        }
      },
    })
  }

  const handleBulkDeleteRecords = useCallback(async (rows: readonly DnsRecordItem[]) => {
    if (!activeZone || rows.length === 0) return
    const ids = new Set(rows.map(r => r.id))
    const nextRecords = activeZone.records.filter(r => !ids.has(r.id))
    try {
      await saveZoneRecords(activeZone.name, nextRecords, activeZone.revision)
      pushToast({ title: copy.common.deleted, tone: 'ok' })
    } catch (err) {
      pushToast({ title: parseApiError(err, copy.common.saveFailed).message, tone: 'bad' })
    }
  }, [activeZone, saveZoneRecords, pushToast, copy.common.deleted, copy.common.saveFailed])

  const handleDeleteZone = async () => {
    if (!activeZone) return
    await apiDelete(`/api/dns/zones/${encodeURIComponent(activeZone.name)}`, {
      expectedZoneRevision: activeZone.revision,
    })
    setZones(prev => prev.filter(z => z.name !== activeZone.name))
    pushToast({ title: copy.common.deleted, description: activeZone.name, tone: 'ok' })
  }

  const bulkActions = useMemo<DataTableBulkAction<DnsRecordItem>[]>(() => [
    {
      id: 'delete-selected',
      label: t('common.delete'),
      variant: 'danger',
      onAction: rows => {
        void handleBulkDeleteRecords(rows)
      },
    },
  ], [t, handleBulkDeleteRecords])

  const columns = useMemo<DataTableColumn<DnsRecordItem>[]>(() => [
    {
      id: 'name',
      header: copy.zoneEditor.recordName,
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.name}</Bdi></span>,
    },
    {
      id: 'type',
      header: copy.zoneEditor.recordType,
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
        <span className="tabular-nums text-[13px] text-text-2">
          <Bdi>{`${formatNumber(r.ttl, locale)} (${formatDuration(r.ttl, locale)})`}</Bdi>
        </span>
      ),
    },
    {
      id: 'content',
      header: copy.zoneEditor.recordValue,
      sortValue: r => r.content,
      cell: r => (
        <div className="font-mono text-[13px] text-text break-all">
          {r.priority !== null && (
            <span className="me-2 font-semibold text-muted tabular-nums">
              [{formatNumber(r.priority, locale)}]
            </span>
          )}
          <Bdi>{r.content}</Bdi>
        </div>
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex items-center justify-end gap-1">
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.edit')} ${r.name} ${r.type}`}
            onClick={() => openEditDrawer(r)}
          >
            <Pencil className="size-4" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.delete')} ${r.name} ${r.type}`}
            onClick={() => setDeleteRecordTarget(r)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [copy.zoneEditor, copy.common.actions, locale, t, openEditDrawer])

  const needsPriority = recType === 'MX' || recType === 'SRV'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={page.disposition ?? 'verified'}
            detail={activeZone ? `${copy.zoneEditor.serialLabel}: ${formatNumber(activeZone.serial, locale)}` : undefined}
          />
        }
        primaryAction={{
          label: copy.zoneEditor.addRecord,
          icon: <Plus className="size-4" />,
          disabled: !selectedZoneName,
          onClick: openAddDrawer,
        }}
        secondaryActions={[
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
            label: copy.zoneEditor.deleteZone,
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
          onRetry={() => {
            void loadAll()
          }}
        />
      ) : loading && zones.length === 0 && domainNames.length === 0 ? (
        <TableSkeleton rows={6} columns={5} />
      ) : (
        <DataTable
          rows={filteredRecords}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => `${r.name} ${r.type}`}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={copy.zoneEditor.searchPlaceholder}
          searchMatcher={(r, q) => r.name.toLowerCase().includes(q) || r.content.toLowerCase().includes(q) || r.type.toLowerCase().includes(q)}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <div className="min-w-[190px]">
                <Select
                  ariaLabel={copy.zoneEditor.zoneLabel}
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
                  ariaLabel={copy.zoneEditor.recordType}
                  value={typeFilter}
                  onValueChange={v => setTypeFilter(v as 'ALL' | DnsRecordType)}
                  options={[
                    { value: 'ALL', label: copy.zoneEditor.filterAll },
                    ...RECORD_TYPES.map(rt => ({ value: rt, label: rt })),
                  ]}
                />
              </div>
            </div>
          }
          emptyTitle={activeZone ? t('states.emptyDefaultTitle') : copy.zoneEditor.uncreatedZoneTitle}
          emptyDescription={activeZone ? copy.zoneEditor.emptyZoneDesc : copy.zoneEditor.uncreatedZoneDesc}
          emptyAction={
            selectedZoneName ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openAddDrawer}>
                {copy.zoneEditor.addRecord}
              </Button>
            ) : undefined
          }
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={(open) => {
          if (!open && !saving) setDrawerOpen(false)
        }}
        title={editingRecord ? copy.zoneEditor.editRecord : copy.zoneEditor.addRecord}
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
          <Field label={copy.zoneEditor.recordType} required>
            {({ id }) => (
              <Select
                id={id}
                value={recType}
                onValueChange={v => setRecType(v as DnsRecordType)}
                options={RECORD_TYPES.map(rt => ({ value: rt, label: rt }))}
              />
            )}
          </Field>
          <Field label={copy.zoneEditor.recordName} required hint={copy.zoneEditor.recordNameHint}>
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
          <Field label={copy.zoneEditor.ttlSeconds} required>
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
            <Field label={copy.zoneEditor.priority} required>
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
          <Field label={copy.zoneEditor.recordValue} required>
            {({ id }) => (
              <Input
                id={id}
                value={recContent}
                onChange={e => setRecContent(e.target.value)}
                placeholder={
                  recType === 'A'
                    ? '203.0.113.10'
                    : recType === 'AAAA'
                      ? '2001:db8::10'
                      : recType === 'TXT'
                        ? 'v=spf1 a mx ~all'
                        : 'target.example.com'
                }
                technicalLtr
              />
            )}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        open={Boolean(deleteRecordTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteRecordTarget(null)
        }}
        title={copy.zoneEditor.deleteRecordTitle}
        description={copy.zoneEditor.deleteRecordDesc}
        targetLabel={deleteRecordTarget ? `${deleteRecordTarget.name} (${deleteRecordTarget.type})` : undefined}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteRecord}
      />

      <ConfirmDialog
        open={deleteZoneOpen}
        onOpenChange={setDeleteZoneOpen}
        title={copy.zoneEditor.deleteZoneTitle}
        description={copy.zoneEditor.deleteZoneDesc}
        targetLabel={activeZone?.name}
        requireTypedTarget
        destructive
        confirmLabel={copy.zoneEditor.deleteZone}
        onConfirm={handleDeleteZone}
      />
    </div>
  )
}
