import { FileCode2, Plus, RefreshCw, ShieldCheck, Trash2, Wrench } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { isDomain, isNetwork } from '../../../lib/form-rules.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { HostnameRecordCard, ZoneCatalogCard } from './DnsUpkeep.tsx'
import {
  CutNotice,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  Textarea,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { RECORD_TYPES, TTL_MAX, VALUE_EXAMPLE, type DnsRecordType } from '../../xpanel/domains/types.ts'
import './messages.ts'

interface DnsRecordRow {
  readonly id: string
  readonly zone: string
  readonly name: string
  readonly type: DnsRecordType
  readonly ttl: number
  readonly content: string
  readonly priority: number | null
}

interface DnsZoneItem {
  readonly id: string
  readonly name: string
  readonly accountId: string | null
  readonly serial: number
  readonly records: readonly DnsRecordRow[]
  readonly revision: string
}

interface AccountSummary {
  readonly id: string
  readonly username: string
}

interface ZoneFilePreview {
  readonly zone: string
  readonly revision: string | null
  readonly differences: readonly {
    readonly name: string
    readonly type: string
    readonly current: string | null
    readonly imported: string | null
    readonly action: 'add' | 'remove' | 'change'
  }[]
  readonly skipped: readonly string[]
  readonly records: readonly Omit<DnsRecordRow, 'zone'>[]
}

interface DnssecStatus {
  readonly view: {
    readonly zone: string
    readonly store: 'ready' | 'unconfigured'
    readonly served: boolean
    readonly signing: 'unsigned' | 'signed' | 'pending'
    readonly publication: 'none' | 'current' | 'pending'
    readonly dnskeyTtl: number | null
    readonly observedAt: string
    readonly keys: readonly {
      readonly id: number
      readonly type: 'KSK' | 'ZSK' | 'CSK'
      readonly active: boolean
      readonly published: boolean
      readonly bits: number
      readonly algorithm: string
      readonly tag: number
      readonly ds: readonly { readonly keyTag: number; readonly digestType: number; readonly digest: string }[]
    }[]
  }
  readonly rollovers: readonly {
    readonly keyId: number
    readonly newKeyId: number
    readonly type: 'KSK' | 'ZSK' | 'CSK'
    readonly startedAt: string
    readonly notBefore: string
    readonly ready: boolean
  }[]
}

interface DnsToolsOverview {
  readonly observedAt: string
  readonly zones: readonly {
    readonly zone: string
    readonly revision: string | null
    readonly records: number
    readonly minTtl: number | null
    readonly maxTtl: number | null
  }[]
}

export default function DnsZonesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const [activeTab, setActiveTab] = useState('zones')
  const zonesResource = useLiveResource(async (signal) => {
    const [zonesRes, accRes] = await Promise.all([
      apiGet<{ zones: DnsZoneItem[] }>('/api/dns/zones', { signal }),
      apiGet<{ accounts: AccountSummary[] }>('/api/accounts', { signal }),
    ])
    return { zones: zonesRes.zones ?? [], accounts: accRes.accounts ?? [] }
  })
  const { loading, reload: loadZones } = zonesResource
  const error = zonesResource.error ? extractErrorMessage(zonesResource.error, locale) : null
  const zones: readonly DnsZoneItem[] = zonesResource.data?.zones ?? []
  const accounts: readonly AccountSummary[] = zonesResource.data?.accounts ?? []

  // Create zone dialog
  const [createOpen, setCreateOpen] = useState(false)
  const [newZoneName, setNewZoneName] = useState('')
  const [newZoneAccountId, setNewZoneAccountId] = useState('')
  const [newZoneTemplate, setNewZoneTemplate] = useState<'none' | 'standard' | 'simple' | 'virtualftp'>('standard')
  const [creatingZone, setCreatingZone] = useState(false)
  const [createZoneError, setCreateZoneError] = useState<string | null>(null)

  // Selected zone & record editor
  const [selectedZoneChoice, setSelectedZoneName] = useState<string>('')
  const selectedZoneName =
    selectedZoneChoice && zones.some(z => z.name === selectedZoneChoice) ? selectedZoneChoice : zones[0]?.name ?? ''
  const [savingZone, setSavingZone] = useState(false)
  const [lastSaved, setLastSaved] = useState('')
  const [deleteTarget, setDeleteTarget] = useState<DnsZoneItem | null>(null)

  // Add/Edit record dialog
  const [recordDialogOpen, setRecordDialogOpen] = useState(false)
  const [editingRecordId, setEditingRecordId] = useState<string | null>(null)
  const [recName, setRecName] = useState('@')
  const [recType, setRecType] = useState<DnsRecordRow['type']>('A')
  const [recTtl, setRecTtl] = useState('3600')
  const [recContent, setRecContent] = useState('')
  const [recPriority, setRecPriority] = useState('10')

  // Zone file export/import dialog
  const [zoneFileOpen, setZoneFileOpen] = useState(false)
  const [zoneFileText, setZoneFileText] = useState('')
  const [zoneFilePreview, setZoneFilePreview] = useState<ZoneFilePreview | null>(null)
  const [zoneFileBusy, setZoneFileBusy] = useState(false)

  // DNSSEC tab state
  const [dnssecZone, setDnssecZone] = useState('')
  const dnssecResource = useLiveResource(
    (signal) =>
      dnssecZone
        ? apiGet<DnssecStatus>(`/api/dns/zones/${encodeURIComponent(dnssecZone)}/dnssec`, { signal })
        : Promise.resolve(null),
    { deps: [dnssecZone] },
  )
  const dnssecData = dnssecResource.data ?? null
  const dnssecError = dnssecResource.error ? extractErrorMessage(dnssecResource.error, locale).message : null
  const [dnssecActing, setDnssecLoading] = useState(false)
  const dnssecLoading = dnssecActing || (dnssecZone !== '' && dnssecResource.loading)
  const [dnssecDisableOpen, setDnssecDisableOpen] = useState(false)

  // Diagnostics & TTL tools tab state (root)
  // Loaded on first visit to the tools tab, then kept live.
  const [toolsRequested, setToolsRequested] = useState(false)
  const toolsResource = useLiveResource(
    async (signal) => {
      if (!isRoot || !toolsRequested) return null
      try {
        return await apiGet<DnsToolsOverview>('/api/server/dns-tools', { signal })
      } catch (err) {
        if (!signal.aborted) {
          pushToast({ title: translate(locale, 'xwhmMail.dnsZones.dnsToolsUnavailable'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
        }
        throw err
      }
    },
    { deps: [isRoot, toolsRequested] },
  )
  const toolsData = toolsResource.data ?? null
  const [toolsActing, setToolsLoading] = useState(false)
  const toolsLoading = toolsActing || (toolsRequested && toolsResource.loading)
  const [bulkTtlValue, setBulkTtlValue] = useState('3600')
  const bulkTtlZones = useMemo(() => (toolsData?.zones ?? []).slice(0, 10).map(z => z.zone), [toolsData])
  const [bulkTtlPreview, setBulkTtlPreview] = useState<readonly { zone: string; state: string; changes: number; revision: string | null }[] | null>(null)
  const [compareRows, setCompareRows] = useState<readonly { zone: string; drift: readonly string[]; saved: { stateSerial: number | null }; live: { state: string; serial: number | null } }[]>([])
  const [nsRows, setNsRows] = useState<readonly { zone: string; soa: string; nameservers: readonly { host: string; result: string }[] }[]>([])
  // The server reads one page of the zones for each of the two reports and names how many there are.
  const [zoneTotal, setZoneTotal] = useState(0)
  const [cleanupPreview, setCleanupPreview] = useState<{ removedZones: readonly string[]; keptZones: readonly string[] } | null>(null)

  const accountMap = useMemo(() => new Map(accounts.map(a => [a.id, a.username])), [accounts])
  const selectedZone = useMemo(
    () => zones.find(z => z.name === selectedZoneName) ?? null,
    [zones, selectedZoneName],
  )

  // The record editor: seeded from the selected zone's saved records and its revision.
  const savedZone = useMemo(
    () => (selectedZone ? { records: selectedZone.records.map(r => ({ ...r })), revision: selectedZone.revision } : null),
    [selectedZone],
  )
  const zoneForm = useLiveForm<{ records: DnsRecordRow[]; revision: string }>(savedZone, { records: [], revision: '' })
  const draftRecords = zoneForm.values.records
  const setDraftRecords = (next: (prev: DnsRecordRow[]) => DnsRecordRow[]) =>
    zoneForm.setValues(current => ({ ...current, records: next(current.records) }))
  const discardZoneEdits = zoneForm.discard
  // Switching zones shows the newly selected zone's records, as before.
  useEffect(() => {
    discardZoneEdits()
  }, [selectedZoneName, discardZoneEdits])

  const loadDnssec = async (zoneName: string) => {
    if (!zoneName) return
    if (zoneName === dnssecZone) await dnssecResource.reload()
    else setDnssecZone(zoneName)
  }

  const loadTools = async () => {
    if (!isRoot) return
    if (toolsRequested) await toolsResource.reload()
    else setToolsRequested(true)
  }

  const handleCreateZone = async () => {
    if (creatingZone) return
    const name = newZoneName.trim().toLowerCase()
    setCreatingZone(true)
    setCreateZoneError(null)
    try {
      if (newZoneTemplate !== 'none' && newZoneAccountId) {
        await apiPost('/api/dns/templates/apply', {
          template: newZoneTemplate,
          domain: name,
          accountId: newZoneAccountId,
        })
      } else {
        await apiPut(`/api/dns/zones/${encodeURIComponent(name)}`, {
          records: [
            {
              id: crypto.randomUUID(),
              zone: name,
              name: '@',
              type: 'A',
              ttl: 3600,
              content: '203.0.113.10',
              priority: null,
            },
          ],
          accountId: newZoneAccountId || null,
          expectedZoneRevision: null,
        })
      }
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.dnsZoneCreated'), description: name, tone: 'ok' })
      setCreateOpen(false)
      setNewZoneName('')
      setSelectedZoneName(name)
      await loadZones()
    } catch (err) {
      setCreateZoneError(extractErrorMessage(err, locale).message)
    } finally {
      setCreatingZone(false)
    }
  }

  const handleSaveZone = async () => {
    if (!selectedZone || savingZone) return
    setSavingZone(true)
    try {
      const { zone, revision } = await apiPut<{ zone: Omit<DnsZoneItem, 'revision'>; revision: string }>(`/api/dns/zones/${encodeURIComponent(selectedZone.name)}`, {
        records: draftRecords,
        accountId: selectedZone.accountId,
        expectedZoneRevision: zoneForm.values.revision,
      })
      zoneForm.markSaved()
      zonesResource.apply(current => ({
        ...current,
        zones: current.zones.map(item => (item.name === zone.name ? { ...item, ...zone, revision } : item)),
      }))
      setLastSaved(zone.name)
      pushToast({
        title: translate(locale, 'xwhmMail.dnsZones.dnsZoneSaved'),
        description: selectedZone.name,
        tone: 'ok',
      })
      await loadZones()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmMail.dnsZones.failedSaveZone'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSavingZone(false)
    }
  }

  const handleDeleteZone = async () => {
    if (!deleteTarget) return
    await apiDelete(`/api/dns/zones/${encodeURIComponent(deleteTarget.name)}`, {
      expectedZoneRevision: deleteTarget.revision,
    })
    pushToast({ title: translate(locale, 'xwhmMail.dnsZones.zoneDeleted'), description: deleteTarget.name, tone: 'ok' })
    setDeleteTarget(null)
    await loadZones()
  }

  const openAddRecord = () => {
    setEditingRecordId(null)
    setRecName('@')
    setRecType('A')
    setRecTtl('3600')
    setRecContent('')
    setRecPriority('10')
    setRecordDialogOpen(true)
  }

  const openEditRecord = (rec: DnsRecordRow) => {
    setEditingRecordId(rec.id)
    setRecName(rec.name)
    setRecType(rec.type)
    setRecTtl(String(rec.ttl))
    setRecContent(rec.content)
    setRecPriority(rec.priority !== null ? String(rec.priority) : '10')
    setRecordDialogOpen(true)
  }

  const addressProblem = () => {
    if (recType !== 'A' && recType !== 'AAAA') return null
    const content = recContent.trim()
    const fits = isNetwork(content) && !content.includes('/') && content.includes(':') === (recType === 'AAAA')
    return fits ? null : t('forms.address', { example: VALUE_EXAMPLE[recType] })
  }

  const commitRecordDraft = () => {
    if (!selectedZone) return
    const ttlNum = Number(recTtl)
    const needsPriority = recType === 'MX' || recType === 'SRV'
    const prioNum = needsPriority ? Number(recPriority) : null
    const nextRow: DnsRecordRow = {
      id: editingRecordId ?? crypto.randomUUID(),
      zone: selectedZone.name,
      name: recName.trim(),
      type: recType,
      ttl: ttlNum,
      content: recContent.trim(),
      priority: prioNum,
    }
    setDraftRecords(prev => (
      editingRecordId
        ? prev.map(r => (r.id === editingRecordId ? nextRow : r))
        : [...prev, nextRow]
    ))
    setRecordDialogOpen(false)
  }

  const openZoneFileModal = async () => {
    if (!selectedZone) return
    setZoneFileOpen(true)
    setZoneFilePreview(null)
    setZoneFileBusy(true)
    try {
      const res = await apiGet<{ text: string }>(`/api/dns/zones/${encodeURIComponent(selectedZone.name)}/zone-file`)
      setZoneFileText(res.text)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.zoneFileExportFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setZoneFileBusy(false)
    }
  }

  const previewBindImport = async () => {
    if (!selectedZone || zoneFileBusy) return
    setZoneFileBusy(true)
    try {
      const preview = await apiPost<ZoneFilePreview>(
        `/api/dns/zones/${encodeURIComponent(selectedZone.name)}/zone-file`,
        { text: zoneFileText },
      )
      setZoneFilePreview(preview)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.bindParseFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setZoneFileBusy(false)
    }
  }

  const applyBindImport = async () => {
    if (!selectedZone || !zoneFilePreview || zoneFileBusy) return
    setZoneFileBusy(true)
    try {
      await apiPut(`/api/dns/zones/${encodeURIComponent(selectedZone.name)}`, {
        records: zoneFilePreview.records.map(r => ({ ...r, zone: selectedZone.name })),
        accountId: selectedZone.accountId,
        expectedZoneRevision: zoneFilePreview.revision,
      })
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.bindZoneImported'), description: selectedZone.name, tone: 'ok' })
      setZoneFileOpen(false)
      await loadZones()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.importFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setZoneFileBusy(false)
    }
  }

  const handleDnssecAction = async (body: Record<string, unknown>) => {
    if (!selectedZone) return
    setDnssecLoading(true)
    try {
      await apiPost<DnssecStatus>(`/api/dns/zones/${encodeURIComponent(selectedZone.name)}/dnssec`, body)
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.dnssecUpdated'), description: selectedZone.name, tone: 'ok' })
      await loadDnssec(selectedZone.name)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.dnssecRequestFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setDnssecLoading(false)
    }
  }

  const runBulkTtlPreview = async () => {
    const ttl = Number.parseInt(bulkTtlValue, 10)
    if (!Number.isSafeInteger(ttl) || ttl < 1 || bulkTtlZones.length === 0) return
    setToolsLoading(true)
    try {
      const res = await apiPost<{ zones: readonly { zone: string; state: string; changes: number; revision: string | null }[] }>(
        '/api/server/dns-tools/ttl/preview',
        { ttl, zones: bulkTtlZones.slice(0, 32) },
      )
      setBulkTtlPreview(res.zones)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.ttlPreviewFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setToolsLoading(false)
    }
  }

  const runBulkTtlApply = async () => {
    if (!bulkTtlPreview) return
    const ttl = Number.parseInt(bulkTtlValue, 10)
    const ready = bulkTtlPreview.filter(z => z.state === 'ready' && z.revision)
    if (ready.length === 0) return
    setToolsLoading(true)
    try {
      await apiPost('/api/server/dns-tools/ttl/apply', {
        ttl,
        zones: ready.map(z => ({ zone: z.zone, expectedZoneRevision: z.revision })),
      })
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.ttlUpdated'), tone: 'ok' })
      setBulkTtlPreview(null)
      await Promise.all([loadTools(), loadZones()])
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.ttlUpdateFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setToolsLoading(false)
    }
  }

  const runZoneCompare = async () => {
    setToolsLoading(true)
    try {
      const res = await apiGet<{ zones: typeof compareRows; total?: number }>('/api/server/dns-tools/compare?page=1')
      setCompareRows(res.zones ?? [])
      setZoneTotal(res.total ?? 0)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.comparisonFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setToolsLoading(false)
    }
  }

  const runNameserverAudit = async () => {
    setToolsLoading(true)
    try {
      const res = await apiGet<{ zones: typeof nsRows; total?: number }>('/api/server/dns-tools/nameservers?page=1')
      setNsRows(res.zones ?? [])
      setZoneTotal(res.total ?? 0)
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.nameserverAuditFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setToolsLoading(false)
    }
  }

  const runCleanup = async (dryRun: boolean) => {
    try {
      const res = await apiPost<{ removedZones: string[]; keptZones: string[] }>('/api/dns/cleanup', { dryRun })
      setCleanupPreview(res)
      if (!dryRun) {
        pushToast({
          title: translate(locale, 'xwhmMail.dnsZones.orphanedZonesCleanedUp'),
          description: translate(locale, 'xwhmMail.dnsZones.removedRemovedzonescountZoneS', { removedZonesCount: formatNumber(res.removedZones.length, locale) }),
          tone: 'ok',
        })
        await loadZones()
      }
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsZones.cleanupFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    }
  }

  const zoneColumns = useMemo<DataTableColumn<DnsZoneItem>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.common.zone'),
      cell: row => <Bdi className="font-mono font-medium text-text">{row.name}</Bdi>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmMail.common.account'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.accountId ? (accountMap.get(row.accountId) ?? row.accountId) : translate(locale, 'xwhmMail.common.server')}</Bdi>
        </span>
      ),
      sortValue: row => (row.accountId ? accountMap.get(row.accountId) ?? '' : ''),
      mobileRole: 'secondary',
    },
    {
      id: 'records',
      header: translate(locale, 'xwhmMail.dnsZones.records'),
      numeric: true,
      cell: row => formatNumber(row.records.length, locale),
      sortValue: row => row.records.length,
      mobileRole: 'metric',
    },
    {
      id: 'serial',
      header: translate(locale, 'xwhmMail.dnsZones.serial'),
      numeric: true,
      cell: row => <Bdi className="font-mono text-[13px]">{String(row.serial)}</Bdi>,
      sortValue: row => row.serial,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            onClick={() => {
              setSelectedZoneName(row.name)
              setActiveTab('editor')
            }}
          >
            {translate(locale, 'xwhmMail.dnsZones.editRecords')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={translate(locale, 'xwhmMail.dnsZones.deleteName', { name: row.name })}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, accountMap])

  const recordColumns = useMemo<DataTableColumn<DnsRecordRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.dnsZones.hostName'),
      cell: row => <Bdi className="font-mono text-[13px] font-medium text-text">{row.name}</Bdi>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'type',
      header: translate(locale, 'xwhmMail.common.type'),
      cell: row => <StatusBadge tone="info" label={row.type} />,
      sortValue: row => row.type,
      mobileRole: 'secondary',
    },
    {
      id: 'ttl',
      header: 'TTL',
      numeric: true,
      cell: row => <Bdi className="font-mono text-[13px]">{formatNumber(row.ttl, locale)}</Bdi>,
      sortValue: row => row.ttl,
    },
    {
      id: 'content',
      header: translate(locale, 'xwhmMail.dnsZones.contentTarget'),
      cell: row => (
        <Bdi className="font-mono text-[13px] text-text-2 wrap-anywhere">{row.content}</Bdi>
      ),
      sortValue: row => row.content,
    },
    {
      id: 'priority',
      header: translate(locale, 'xwhmMail.common.priority'),
      numeric: true,
      cell: row => (row.priority !== null ? formatNumber(row.priority, locale) : '—'),
      sortValue: row => row.priority ?? -1,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" onClick={() => openEditRecord(row)}>
            {t('common.edit')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => setDraftRecords(prev => prev.filter(r => r.id !== row.id))}
          >
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const zonesTab = loading ? (
    <TableSkeleton rows={6} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadZones()} />
  ) : (
    <DataTable
      rows={zones}
      columns={zoneColumns}
      getRowId={r => r.name}
      getRowLabel={r => r.name}
      searchable
      searchPlaceholder={translate(locale, 'xwhmMail.dnsZones.searchDnsZones')}
      emptyTitle={translate(locale, 'xwhmMail.dnsZones.noDnsZonesFound')}
      emptyDescription={translate(locale, 'xwhmMail.dnsZones.createDnsZoneManageAuthoritative')}
      emptyAction={
        <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateOpen(true)}>
          {translate(locale, 'xwhmMail.dnsZones.addZone')}
        </Button>
      }
    />
  )

  const editorTab = (
    <div className="space-y-4">
      <LiveFormNotice form={zoneForm} />
      {/* Stays after the toast is gone: records are a draft until the zone is saved. */}
      <p role="status" className="text-[13px] leading-(--ds-lh-13) text-text-2 empty:hidden">
        {selectedZone && (zoneForm.dirty
          ? translate(locale, 'xwhmMail.dnsZones.recordChangesNotSaved')
          : lastSaved === selectedZone.name ? translate(locale, 'xwhmMail.dnsZones.zoneSavedSerial', {
              serial: String(selectedZone.serial), records: formatNumber(selectedZone.records.length, locale),
            }) : null)}
      </p>
      <DataTable
        rows={draftRecords}
        columns={recordColumns}
        getRowId={r => r.id}
        getRowLabel={r => `${r.name} ${r.type}`}
        searchable
        searchPlaceholder={translate(locale, 'xwhmMail.dnsZones.filterRecords')}
        searchMatcher={(row, q) =>
          row.name.toLowerCase().includes(q)
          || row.type.toLowerCase().includes(q)
          || row.content.toLowerCase().includes(q)}
        toolbarExtra={
          <div className="flex flex-wrap items-center gap-2">
            <Select
              value={selectedZoneName}
              onValueChange={setSelectedZoneName}
              ariaLabel={translate(locale, 'xwhmMail.dnsZones.selectZone')}
              className="w-52"
              options={zones.map(z => ({ value: z.name, label: z.name }))}
            />
            <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-4" />} disabled={!selectedZone} onClick={openAddRecord}>
              {translate(locale, 'xwhmMail.common.addRecord')}
            </Button>
            <Button variant="secondary" size="sm" leadingIcon={<FileCode2 className="size-4" />} disabled={!selectedZone} onClick={() => void openZoneFileModal()}>
              {translate(locale, 'xwhmMail.dnsZones.zoneFile')}
            </Button>
            <Button variant="primary" size="sm" loading={savingZone} disabled={!selectedZone} onClick={() => void handleSaveZone()}>
              {translate(locale, 'xwhmMail.dnsZones.saveZone')}
            </Button>
          </div>
        }
      />
    </div>
  )

  const dnssecTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={translate(locale, 'xwhmMail.dnsZones.dnssecSigningKeys')}
          subtitle={translate(locale, 'xwhmMail.dnsZones.inspectDsRecordsKeyRollover')}
          actions={
            <div className="flex items-center gap-2">
              <Select
                value={selectedZoneName}
                onValueChange={(val) => {
                  setSelectedZoneName(val)
                  void loadDnssec(val)
                }}
                ariaLabel={translate(locale, 'xwhmMail.dnsZones.zoneDnssec')}
                className="w-52"
                options={zones.map(z => ({ value: z.name, label: z.name }))}
              />
              <Button variant="secondary" size="sm" loading={dnssecLoading} onClick={() => void loadDnssec(selectedZoneName)}>
                {t('common.refresh')}
              </Button>
            </div>
          }
        />
        <CardBody>
          {dnssecError ? (
            <ErrorState message={dnssecError} onRetry={() => void loadDnssec(selectedZoneName)} />
          ) : !dnssecData ? (
            <Button variant="secondary" onClick={() => void loadDnssec(selectedZoneName)} disabled={!selectedZoneName}>
              {translate(locale, 'xwhmMail.dnsZones.readDnssecState')}
            </Button>
          ) : (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center gap-3">
                <StatusBadge
                  tone={dnssecData.view.signing === 'signed' ? 'ok' : dnssecData.view.signing === 'pending' ? 'warn' : 'neutral'}
                  label={dnssecData.view.signing}
                />
                <span className="text-[13px] text-muted">
                  {translate(locale, 'xwhmMail.dnsZones.observed')}{' '}
                  <Bdi data-ds-ts="true">{formatTimestamp(dnssecData.view.observedAt, locale)}</Bdi>
                </span>
              </div>

              <div className="flex flex-wrap gap-2">
                {dnssecData.view.signing === 'unsigned' ? (
                  <Button
                    variant="primary"
                    size="sm"
                    leadingIcon={<ShieldCheck className="size-4" />}
                    onClick={() => void handleDnssecAction({ op: 'enable', algorithm: 'ECDSAP256SHA256', layout: 'csk' })}
                  >
                    {translate(locale, 'xwhmMail.dnsZones.enableDnssecCsk')}
                  </Button>
                ) : (
                  <Button variant="danger" size="sm" onClick={() => setDnssecDisableOpen(true)}>
                    {translate(locale, 'xwhmMail.dnsZones.disableDnssec')}
                  </Button>
                )}
              </div>

              {dnssecData.view.keys.length > 0 && (
                <DataTable
                  rows={dnssecData.view.keys}
                  getRowId={k => String(k.id)}
                  getRowLabel={k => `${k.type} ${k.tag}`}
                  searchable={false}
                  columns={[
                    { id: 'type', header: translate(locale, 'xwhmMail.common.type'), cell: k => <StatusBadge tone="info" label={k.type} />, mobileRole: 'primary' },
                    { id: 'tag', header: translate(locale, 'xwhmMail.dnsZones.keyTag'), numeric: true, cell: k => <Bdi className="font-mono">{String(k.tag)}</Bdi>, mobileRole: 'metric' },
                    { id: 'algo', header: translate(locale, 'xwhmMail.dnsZones.algorithm'), cell: k => <Bdi className="font-mono text-[13px]">{k.algorithm}</Bdi>, mobileRole: 'secondary' },
                    { id: 'active', header: t('common.status'), cell: k => <StatusBadge tone={k.active ? 'ok' : 'neutral'} label={k.active ? t('common.active') : t('common.disabled')} /> },
                    {
                      id: 'ds',
                      header: 'DS',
                      cell: k => <Bdi className="font-mono text-[12px] wrap-anywhere">{k.ds.map(ds => ds.digest).join(', ') || '—'}</Bdi>,
                    },
                  ]}
                />
              )}
            </div>
          )}
        </CardBody>
      </Card>
    </div>
  )

  const toolsTab = (
    <div className="space-y-6">
      <Columns>
        <Card>
          <CardHeader
            title={translate(locale, 'xwhmMail.dnsZones.bulkTtlUpdate')}
            subtitle={translate(locale, 'xwhmMail.dnsZones.previewApplyUniformTtlAcross')}
            actions={
              <Button variant="secondary" size="sm" onClick={() => void loadTools()} loading={toolsLoading}>
                {t('common.refresh')}
              </Button>
            }
          />
          <CardBody>
            <div className="ds-form">
              <Field label={translate(locale, 'xwhmMail.dnsZones.targetTtlSeconds')}>
                {({ id, describedBy, invalid }) => (
                  <Input
                    id={id}
                    aria-describedby={describedBy}
                    aria-invalid={invalid || undefined}
                    type="number"
                    min={1}
                    max={TTL_MAX}
                    technicalLtr
                    value={bulkTtlValue}
                    onChange={e => setBulkTtlValue(e.target.value)}
                  />
                )}
              </Field>
              <p className="text-[13px] text-muted">
                {translate(locale, 'xwhmMail.dnsZones.selectedZonesBulkttlzonescountBulkttlzonesBulkttlzonescount2', { bulkTtlZonesCount: formatNumber(bulkTtlZones.length, locale), bulkTtlZones: bulkTtlZones.slice(0, 5).join(translate(locale, 'common.listSeparator')), bulkTtlZonesCount2: bulkTtlZones.length > 5 ? '…' : '' })}
              </p>
              {bulkTtlPreview && (
                <ul className="ps-5 space-y-1 text-[13px] text-text-2">
                  {bulkTtlPreview.map(row => (
                    <li key={row.zone}>
                      <Bdi className="font-mono">{row.zone}</Bdi> — {stateLabel(locale, row.state)} ({formatNumber(row.changes, locale)})
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </CardBody>
          <CardFooter>
            <Button variant="secondary" onClick={() => void runBulkTtlPreview()} disabled={toolsLoading || bulkTtlZones.length === 0}>
              {translate(locale, 'xwhmMail.dnsZones.previewTtlChanges')}
            </Button>
            {bulkTtlPreview && (
              <Button variant="primary" onClick={() => void runBulkTtlApply()} disabled={toolsLoading}>
                {t('common.apply')}
              </Button>
            )}
          </CardFooter>
        </Card>
        <Card>
          <CardHeader
            title={translate(locale, 'xwhmMail.dnsZones.orphanedZoneCleanup')}
            subtitle={translate(locale, 'xwhmMail.dnsZones.findRemoveDnsZonesWithout')}
          />
          <CardBody>
            {cleanupPreview ? (
              <div className="space-y-2 text-[13px]">
                <p className="font-medium text-text">
                  {translate(locale, 'xwhmMail.dnsZones.orphanedZonesFoundRemovedzonescount', { removedZonesCount: formatNumber(cleanupPreview.removedZones.length, locale) })}
                </p>
                {cleanupPreview.removedZones.length > 0 && (
                  <p className="font-mono text-text-2">
                    <Bdi>{cleanupPreview.removedZones.join(', ')}</Bdi>
                  </p>
                )}
              </div>
            ) : (
              <p className="text-[13px] text-muted">
                {translate(locale, 'xwhmMail.dnsZones.runDryrunScanBeforeDeleting')}
              </p>
            )}
          </CardBody>
          <CardFooter>
            <Button variant="secondary" onClick={() => void runCleanup(true)}>
              {translate(locale, 'xwhmMail.dnsZones.scanDryRun')}
            </Button>
            {cleanupPreview && cleanupPreview.removedZones.length > 0 && (
              <Button variant="danger" onClick={() => void runCleanup(false)}>
                {translate(locale, 'xwhmMail.dnsZones.deleteOrphanedZones')}
              </Button>
            )}
          </CardFooter>
        </Card>
      </Columns>

      <Columns>
        <HostnameRecordCard onSaved={loadZones} />
        <ZoneCatalogCard />
      </Columns>

      <Card>
        <CardHeader
          title={translate(locale, 'xwhmMail.dnsZones.zoneConsistencyNameserverAudit')}
          subtitle={translate(locale, 'xwhmMail.dnsZones.compareSavedZonesAgainstLive')}
          actions={
            <div className="flex flex-wrap gap-2">
              <Button variant="secondary" size="sm" leadingIcon={<Wrench className="size-4" />} onClick={() => void runZoneCompare()} loading={toolsLoading}>
                {translate(locale, 'xwhmMail.dnsZones.compareLiveVsSaved')}
              </Button>
              <Button variant="secondary" size="sm" onClick={() => void runNameserverAudit()} loading={toolsLoading}>
                {translate(locale, 'xwhmMail.dnsZones.auditNameservers')}
              </Button>
            </div>
          }
        />
        {(compareRows.length > 0 || nsRows.length > 0) && (
          <CardBody className="space-y-4">
            {compareRows.length > 0 && (
              <DataTable
                rows={compareRows}
                getRowId={r => r.zone}
                getRowLabel={r => r.zone}
                searchable={false}
                toolbarExtra={zoneTotal > compareRows.length && <CutNotice shown={compareRows.length} locale={locale} />}
                columns={[
                  { id: 'zone', header: translate(locale, 'xwhmMail.common.zone'), cell: r => <Bdi className="font-mono">{r.zone}</Bdi>, mobileRole: 'primary' },
                  { id: 'saved', header: translate(locale, 'xwhmMail.dnsZones.savedSerial'), numeric: true, cell: r => <Bdi className="font-mono">{r.saved.stateSerial ?? '—'}</Bdi> },
                  { id: 'live', header: translate(locale, 'xwhmMail.dnsZones.liveSerial'), numeric: true, cell: r => <Bdi className="font-mono">{r.live.serial ?? stateLabel(locale, r.live.state)}</Bdi>, mobileRole: 'secondary' },
                  { id: 'drift', header: translate(locale, 'xwhmMail.dnsZones.drift'), cell: r => <StatusBadge tone={r.drift.length === 0 ? 'ok' : 'warn'} label={r.drift.length === 0 ? translate(locale, 'xwhmMail.dnsZones.sync') : r.drift.join(', ')} />, mobileRole: 'metric' },
                ]}
              />
            )}
            {nsRows.length > 0 && (
              <DataTable
                rows={nsRows}
                getRowId={r => r.zone}
                getRowLabel={r => r.zone}
                searchable={false}
                toolbarExtra={zoneTotal > nsRows.length && <CutNotice shown={nsRows.length} locale={locale} />}
                columns={[
                  { id: 'zone', header: translate(locale, 'xwhmMail.common.zone'), cell: r => <Bdi className="font-mono">{r.zone}</Bdi>, mobileRole: 'primary' },
                  { id: 'soa', header: 'SOA', cell: r => <StatusBadge tone={r.soa === 'answered' ? 'ok' : 'warn'} label={stateLabel(locale, r.soa)} />, mobileRole: 'secondary' },
                  { id: 'ns', header: translate(locale, 'xwhmMail.dnsZones.nameservers'), cell: r => <Bdi className="font-mono text-[12px]">{r.nameservers.map(n => `${n.host} (${n.result})`).join(', ')}</Bdi>, mobileRole: 'metric' },
                ]}
              />
            )}
          </CardBody>
        )}
      </Card>
    </div>
  )

  const tabItems: TabItem[] = [
    { value: 'zones', label: translate(locale, 'xwhmMail.dnsZones.zones'), content: zonesTab },
    { value: 'editor', label: translate(locale, 'xwhmMail.dnsZones.recordEditor'), content: editorTab },
    { value: 'dnssec', label: 'DNSSEC', content: dnssecTab },
    ...(isRoot ? [{ value: 'tools', label: translate(locale, 'xwhmMail.dnsZones.diagnosticsTtl'), content: toolsTab }] : []),
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state="verified" />}
        primaryAction={{
          label: translate(locale, 'xwhmMail.dnsZones.addZone'),
          icon: <Plus className="size-4" />,
          onClick: () => setCreateOpen(true),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadZones()
            },
          },
        ]}
      />

      <Tabs
        items={tabItems}
        value={activeTab}
        onValueChange={(next) => {
          setActiveTab(next)
          if (next === 'dnssec' && selectedZoneName && !dnssecData) {
            void loadDnssec(selectedZoneName)
          }
          if (next === 'tools' && isRoot && !toolsData) {
            void loadTools()
          }
        }}
      />

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={translate(locale, 'xwhmMail.dnsZones.addDnsZone')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={creatingZone}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={creatingZone} onClick={() => void handleCreateZone()}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field
            label={translate(locale, 'xwhmMail.dnsZones.zoneDomainName')}
            required
            problem={isDomain(newZoneName.trim()) ? null : t('forms.domain')}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                value={newZoneName}
                onChange={e => setNewZoneName(e.target.value)}
                placeholder="example.com"
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.dnsZones.accountOwner')}>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={newZoneAccountId}
                onValueChange={setNewZoneAccountId}
                options={[
                  ...(isRoot ? [{ value: '', label: translate(locale, 'xwhmMail.dnsZones.serverlevelUnassigned') }] : []),
                  ...accounts.map(a => ({ value: a.id, label: a.username })),
                ]}
              />
            )}
          </Field>
          {newZoneAccountId && (
            <Field label={translate(locale, 'xwhmMail.dnsZones.initialDnsTemplate')}>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  value={newZoneTemplate}
                  onValueChange={v => setNewZoneTemplate(v as typeof newZoneTemplate)}
                  options={[
                    { value: 'standard', label: translate(locale, 'xwhmMail.dnsZones.standardWebMail') },
                    { value: 'simple', label: translate(locale, 'xwhmMail.dnsZones.simpleRecord') },
                    { value: 'virtualftp', label: 'VirtualFTP' },
                    { value: 'none', label: translate(locale, 'xwhmMail.dnsZones.minimalSingleRecord') },
                  ]}
                />
              )}
            </Field>
          )}
          {createZoneError && <ErrorState message={createZoneError} />}
        </div>
      </Dialog>

      <Dialog
        open={recordDialogOpen}
        onOpenChange={setRecordDialogOpen}
        title={editingRecordId ? translate(locale, 'xwhmMail.dnsZones.editDnsRecord') : translate(locale, 'xwhmMail.dnsZones.addDnsRecord')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRecordDialogOpen(false)}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" onClick={commitRecordDraft}>
              {editingRecordId ? t('common.save') : t('common.add')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmMail.dnsZones.hostName')} required>
              {({ id, describedBy, invalid }) => (
                <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} technicalLtr value={recName} onChange={e => setRecName(e.target.value)} />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmMail.common.type')} required>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  value={recType}
                  onValueChange={v => setRecType(v as DnsRecordRow['type'])}
                  options={RECORD_TYPES.map(rt => ({ value: rt, label: rt }))}
                />
              )}
            </Field>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label="TTL" required>
              {({ id, describedBy, invalid }) => (
                <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={0} max={TTL_MAX} step={1} technicalLtr value={recTtl} onChange={e => setRecTtl(e.target.value)} />
              )}
            </Field>
            {(recType === 'MX' || recType === 'SRV') && (
              <Field label={translate(locale, 'xwhmMail.common.priority')} required>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={0} max={65535} step={1} technicalLtr value={recPriority} onChange={e => setRecPriority(e.target.value)} />
                )}
              </Field>
            )}
          </div>
          <Field label={translate(locale, 'xwhmMail.dnsZones.contentTarget')} required problem={addressProblem()}>
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} technicalLtr value={recContent} onChange={e => setRecContent(e.target.value)} placeholder={VALUE_EXAMPLE[recType]} />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={zoneFileOpen}
        onOpenChange={setZoneFileOpen}
        title={translate(locale, 'xwhmMail.dnsZones.bindZoneFileName', { name: selectedZone?.name ?? '' })}
        footer={
          <>
            <Button variant="secondary" onClick={() => setZoneFileOpen(false)} disabled={zoneFileBusy}>
              {t('common.close')}
            </Button>
            <Button variant="secondary" onClick={() => void previewBindImport()} loading={zoneFileBusy}>
              {translate(locale, 'xwhmMail.dnsZones.previewImportDiff')}
            </Button>
            {zoneFilePreview && (
              <Button variant="primary" onClick={() => void applyBindImport()} loading={zoneFileBusy}>
                {translate(locale, 'xwhmMail.dnsZones.applyImportedZone')}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmMail.dnsZones.bindZoneText')}>
            {({ id, describedBy }) => (
              <Textarea
                id={id}
                aria-describedby={describedBy}
                technicalLtr
                rows={10}
                value={zoneFileText}
                onChange={e => setZoneFileText(e.target.value)}
              />
            )}
          </Field>
          {zoneFilePreview && (
            <div className="rounded-control border border-line bg-subtle p-3 space-y-2 text-[13px]">
              <p className="font-semibold text-text">
                {translate(locale, 'xwhmMail.dnsZones.changesDetectedDifferencescount', { differencesCount: formatNumber(zoneFilePreview.differences.length, locale) })}
              </p>
              <ul className="ps-5 space-y-1 text-text-2 max-h-40 overflow-y-auto">
                {zoneFilePreview.differences.map((d, idx) => (
                  <li key={idx}>
                    <StatusBadge tone={d.action === 'add' ? 'ok' : d.action === 'remove' ? 'bad' : 'warn'} label={stateLabel(locale, d.action)} />{' '}
                    <Bdi className="font-mono">{d.name} {d.type}</Bdi>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xwhmMail.dnsZones.deleteDnsZone')}
        description={translate(locale, 'xwhmMail.dnsZones.allDnsRecordsZoneDeleted')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDeleteZone}
      />

      <ConfirmDialog
        reversible
        open={dnssecDisableOpen}
        onOpenChange={setDnssecDisableOpen}
        title={translate(locale, 'xwhmMail.dnsZones.disableDnssec')}
        description={translate(locale, 'xwhmMail.dnsZones.zoneNoLongerSignedRegistrar')}
        targetLabel={selectedZone?.name ?? ''}
        destructive
        confirmLabel={translate(locale, 'xwhmMail.dnsZones.disableDnssec')}
        onConfirm={async () => {
          if (!selectedZone) return
          await handleDnssecAction({ op: 'disable' })
        }}
      />
    </div>
  )
}
