import { Download, Eye, Filter, RefreshCw, ShieldCheck } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { AuditChainSummary, AuditEntry, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

interface AuditResponse {
  readonly entries: readonly AuditEntry[]
  readonly total: number
}

type Outcome = 'all' | 'ok' | 'denied' | 'failed'

const NO_FILTERS = { q: '', outcome: 'all' as Outcome, actor: '', action: '', target: '' }

/** The filters as the page and the export both send them. */
function filterParams(filters: typeof NO_FILTERS): URLSearchParams {
  const params = new URLSearchParams()
  if (filters.outcome !== 'all') params.set('outcome', filters.outcome)
  for (const key of ['q', 'actor', 'action', 'target'] as const) {
    if (filters[key].trim()) params.set(key, filters[key].trim())
  }
  return params
}

const INTEGRITY_EVERY_MS = 60_000

export default function AuditLogPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const { principal } = useAuth()
  const isRoot = principal?.kind === 'root'

  const [filters, setFilters] = useState(NO_FILTERS)
  const [draft, setDraft] = useState(NO_FILTERS)
  const [page, setPage] = useState({ page: 1, pageSize: 25 })
  const [filterDrawerOpen, setFilterDrawerOpen] = useState(false)
  const [selectedEntry, setSelectedEntry] = useState<AuditEntry | null>(null)
  const applyFilters = (next: typeof NO_FILTERS) => {
    setFilters(next)
    setPage(prev => ({ ...prev, page: 1 }))
  }

  const auditResource = useLiveResource<AuditResponse>(
    async (signal) => {
      const params = filterParams(filters)
      params.set('limit', String(page.pageSize))
      params.set('offset', String((page.page - 1) * page.pageSize))
      return apiGet<AuditResponse>(`/api/audit?${params.toString()}`, { signal })
    },
    { deps: [filters, page, locale], topics: ['state', 'job', 'audit.entry'] },
  )
  const entries = auditResource.data?.entries ?? []

  const [verifyRun, setVerifyRun] = useState(0)
  // The server reads the whole log to check its chain, so new entries wait up to a minute for it.
  const integrity = useLiveResource<{ readonly chain: AuditChainSummary } | null>(
    async (signal) => (isRoot ? apiGet<{ readonly chain: AuditChainSummary }>('/api/audit/integrity', { signal }) : null),
    { deps: [isRoot, verifyRun], topics: [], everyMs: INTEGRITY_EVERY_MS },
  )
  const chain = integrity.data?.chain

  const chainPill = useMemo(() => {
    if (!isRoot) return null
    if (integrity.loading) return <StatusBadge tone="neutral" label={translate(locale, 'xwhmMonitoring.auditLog.integrityChecking')} />
    if (!chain) return <StatusBadge tone="warn" label={translate(locale, 'xwhmMonitoring.auditLog.integrityUnread')} />
    if (chain.status === 'broken') {
      return (
        <StatusBadge
          tone="bad"
          label={chain.brokenAtSeq === null
            ? translate(locale, 'xwhmMonitoring.auditLog.integrityBroken')
            : translate(locale, 'xwhmMonitoring.auditLog.integrityBrokenAt', { seq: formatNumber(chain.brokenAtSeq, locale) })}
        />
      )
    }
    if (chain.status === 'verified') {
      return (
        <StatusBadge
          tone="ok"
          icon={<ShieldCheck className="size-3.5 shrink-0" />}
          label={translate(locale, 'xwhmMonitoring.auditLog.integrityVerified', { count: formatNumber(chain.entriesVerified, locale) })}
        />
      )
    }
    return (
      <StatusBadge
        tone="warn"
        label={translate(locale, 'xwhmMonitoring.auditLog.integrityPartial', {
          count: formatNumber(chain.entriesVerified, locale),
          unsealed: formatNumber(chain.totalEntries - chain.entriesVerified, locale),
        })}
      />
    )
  }, [chain, integrity.loading, isRoot, locale])

  const exportLog = (format: 'csv' | 'json') => {
    const params = filterParams(filters)
    params.set('format', format)
    params.set('locale', locale)
    const link = document.createElement('a')
    link.href = `/api/audit/export?${params.toString()}`
    link.download = `audit-log.${format}`
    link.click()
  }

  const columns = useMemo<DataTableColumn<AuditEntry>[]>(() => [
    {
      id: 'at',
      header: translate(locale, 'xwhmMonitoring.common.timestamp'),
      cell: (row) => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          <Bdi>{formatDateTime(row.at, locale)}</Bdi>
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'action',
      header: translate(locale, 'xwhmMonitoring.common.action'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="text-[14px] leading-[20px] font-semibold text-text">{row.label}</div>
          <div className="text-[12px] leading-[18px] text-muted font-mono truncate">
            <Bdi>{row.action} · {row.target}</Bdi>
          </div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'actor',
      header: translate(locale, 'xwhmMonitoring.common.actor'),
      cell: (row) => (
        <span className="font-mono text-[13px] leading-[20px] text-text">
          <Bdi>{row.actor}</Bdi>
        </span>
      ),
    },
    {
      id: 'outcome',
      header: translate(locale, 'xwhmMonitoring.common.outcome'),
      cell: (row) => (
        <StatusBadge
          tone={row.outcome === 'ok' ? 'ok' : row.outcome === 'denied' ? 'warn' : 'bad'}
          label={stateLabel(locale, row.outcome)}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'ip',
      header: translate(locale, 'xwhmMonitoring.auditLog.sourceIp'),
      cell: (row) => (
        <span className="font-mono text-[12px] leading-[18px] text-muted">
          {row.ip ? <Bdi>{row.ip}</Bdi> : '—'}
        </span>
      ),
    },
  ], [locale])

  const rowActions = useMemo<RowAction<AuditEntry>[]>(() => [
    {
      id: 'details',
      action: (row) => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Eye className="size-3.5" />}
          onClick={() => setSelectedEntry(row)}
        >
          {t('common.details')}
        </Button>
      ),
    },
  ], [t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={chainPill}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: auditResource.reload,
          },
          ...(isRoot
            ? [{
                id: 'verify',
                label: translate(locale, 'xwhmMonitoring.auditLog.verifyIntegrity'),
                icon: <ShieldCheck className="size-4" />,
                onSelect: () => setVerifyRun(run => run + 1),
              }]
            : []),
          ...(['csv', 'json'] as const).map(format => ({
            id: `export-${format}`,
            label: translate(locale, 'xwhmMonitoring.auditLog.exportAs', { format: format.toUpperCase() }),
            icon: <Download className="size-4" />,
            onSelect: () => exportLog(format),
          })),
        ]}
      />

      {auditResource.error && (
        <ErrorState
          message={auditResource.error.message}
          unknownOutcome={auditResource.error instanceof ApiError ? auditResource.error.unknownOutcome : false}
          onRetry={auditResource.reload}
        />
      )}

      {auditResource.loading && !auditResource.data ? (
        <TableSkeleton rows={8} columns={6} />
      ) : (
        <DataTable
          rows={entries}
          serverPage={{
            ...page,
            total: auditResource.data?.total ?? 0,
            query: filters.q,
            onChange: ({ query, ...next }) => {
              setPage(next)
              if (query !== filters.q) setFilters(prev => ({ ...prev, q: query }))
            },
          }}
          columns={columns}
          rowActions={rowActions}
          getRowId={(row) => String(row.id)}
          getRowLabel={(row) => `${row.actor} ${row.action} ${row.target} ${row.outcome}`}
          searchPlaceholder={translate(locale, 'xwhmMonitoring.auditLog.searchLog')}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={translate(locale, 'xwhmMonitoring.common.outcome')}
                value={filters.outcome}
                onValueChange={val => applyFilters({ ...filters, outcome: val as Outcome })}
                options={[
                  { value: 'all', label: t('common.all') },
                  { value: 'ok', label: translate(locale, 'xwhmMonitoring.auditLog.succeededOk') },
                  { value: 'denied', label: translate(locale, 'xwhmMonitoring.auditLog.denied') },
                  { value: 'failed', label: t('common.failed') },
                ]}
              />
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Filter className="size-4" />}
                onClick={() => {
                  setDraft(filters)
                  setFilterDrawerOpen(true)
                }}
              >
                {t('common.filter')}
              </Button>
            </div>
          }
          emptyTitle={translate(locale, 'xwhmMonitoring.auditLog.noAuditEntriesMatch')}
          emptyDescription={translate(locale, 'xwhmMonitoring.auditLog.adjustQueryFiltersResetCursor')}
        />
      )}

      <Drawer
        open={filterDrawerOpen}
        onOpenChange={setFilterDrawerOpen}
        title={translate(locale, 'xwhmMonitoring.auditLog.queryAuditLedger')}
        description={translate(locale, 'xwhmMonitoring.auditLog.filterServersideAuditHistoryActor')}
        footer={
          <>
            <Button
              variant="ghost"
              onClick={() => {
                applyFilters(NO_FILTERS)
                setFilterDrawerOpen(false)
              }}
            >
              {t('common.reset')}
            </Button>
            <Button
              variant="primary"
              onClick={() => {
                applyFilters({ ...draft, q: filters.q })
                setFilterDrawerOpen(false)
              }}
            >
              {t('common.apply')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmMonitoring.common.actor')}>
            {({ id }) => (
              <Input
                id={id}
                value={draft.actor}
                onChange={(e) => setDraft(prev => ({ ...prev, actor: e.target.value }))}
                placeholder="root"
                technicalLtr
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMonitoring.auditLog.actionName')}>
            {({ id }) => (
              <Input
                id={id}
                value={draft.action}
                onChange={(e) => setDraft(prev => ({ ...prev, action: e.target.value }))}
                placeholder="server.alerts.updated"
                technicalLtr
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMonitoring.auditLog.target')}>
            {({ id }) => (
              <Input
                id={id}
                value={draft.target}
                onChange={(e) => setDraft(prev => ({ ...prev, target: e.target.value }))}
                placeholder="account:example"
                technicalLtr
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={selectedEntry !== null}
        onOpenChange={(open) => {
          if (!open) setSelectedEntry(null)
        }}
        title={selectedEntry?.label ?? t('common.details')}
        description={selectedEntry ? `${selectedEntry.actor} · ${selectedEntry.target}` : undefined}
        footer={
          <Button variant="primary" onClick={() => setSelectedEntry(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedEntry && (
          <div className="space-y-4">
            <div className="rounded-control border border-line bg-subtle p-3 grid grid-cols-2 gap-3 text-[13px] leading-[20px]">
              <div>
                <div className="text-muted">{translate(locale, 'xwhmMonitoring.auditLog.entryId')}</div>
                <div className="mt-1 font-mono text-text"><Bdi>{String(selectedEntry.id)}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmMonitoring.common.outcome')}</div>
                <div className="mt-1">
                  <StatusBadge
                    tone={selectedEntry.outcome === 'ok' ? 'ok' : selectedEntry.outcome === 'denied' ? 'warn' : 'bad'}
                    label={stateLabel(locale, selectedEntry.outcome)}
                  />
                </div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmMonitoring.common.timestamp')}</div>
                <div className="mt-1 text-text tabular-nums" data-ds-ts="true">
                  <Bdi>{formatDateTime(selectedEntry.at, locale)}</Bdi>
                </div>
              </div>
              <div>
                <div className="text-muted">{translate(locale, 'xwhmMonitoring.auditLog.sourceIp')}</div>
                <div className="mt-1 font-mono text-text">{selectedEntry.ip ? <Bdi>{selectedEntry.ip}</Bdi> : '—'}</div>
              </div>
            </div>

            <div className="space-y-2">
              <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                {translate(locale, 'xwhmMonitoring.auditLog.structuredPayloadChainMetadata')}
              </h3>
              <pre className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto whitespace-pre-wrap wrap-anywhere">
                <Bdi>{JSON.stringify(selectedEntry.detail, null, 2)}</Bdi>
              </pre>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  )
}
