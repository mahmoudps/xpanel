import { Eye, Filter, RefreshCw, ShieldCheck } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type { AuditChainSummary, AuditEntry, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

interface AuditResponse {
  readonly entries: readonly AuditEntry[]
  readonly chain?: AuditChainSummary
}

export default function AuditLogPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()

  const [outcomeFilter, setOutcomeFilter] = useState<'all' | 'ok' | 'denied' | 'failed'>('all')
  const [actorFilter, setActorFilter] = useState('')
  const [actionFilter, setActionFilter] = useState('')
  const [targetFilter, setTargetFilter] = useState('')
  const [beforeCursor, setBeforeCursor] = useState<string | null>(null)
  const [filterDrawerOpen, setFilterDrawerOpen] = useState(false)
  const [selectedEntry, setSelectedEntry] = useState<AuditEntry | null>(null)

  const [appliedFilters, setAppliedFilters] = useState({
    outcome: 'all' as 'all' | 'ok' | 'denied' | 'failed',
    actor: '',
    action: '',
    target: '',
  })

  const auditResource = useLiveResource<AuditResponse>(
    async (signal) => {
      const params = new URLSearchParams({ limit: '100' })
      if (appliedFilters.outcome !== 'all') params.set('outcome', appliedFilters.outcome)
      if (appliedFilters.actor.trim()) params.set('actor', appliedFilters.actor.trim())
      if (appliedFilters.action.trim()) params.set('action', appliedFilters.action.trim())
      if (appliedFilters.target.trim()) params.set('target', appliedFilters.target.trim())
      if (beforeCursor) params.set('before', beforeCursor)
      return apiGet<AuditResponse>(`/api/audit?${params.toString()}`, { signal })
    },
    { deps: [appliedFilters, beforeCursor], topics: ['state', 'job', 'audit.entry'] },
  )

  const chain = auditResource.data?.chain
  const entries = auditResource.data?.entries ?? []

  const chainPill = useMemo(() => {
    if (!chain) return null
    if (chain.status === 'verified') {
      return (
        <StatusBadge
          tone="ok"
          icon={<ShieldCheck className="size-3.5 shrink-0" />}
          label={pick(locale, 'Chain verified ({verified}/{total})', 'السلسلة موثّقة ({verified}/{total})')
            .replace('{verified}', formatNumber(chain.entriesVerified, locale))
            .replace('{total}', formatNumber(chain.totalEntries, locale))}
        />
      )
    }
    if (chain.status === 'broken') {
      return (
        <StatusBadge
          tone="bad"
          label={pick(locale, 'Chain broken at #{seq}', 'انكسار في السلسلة عند #{seq}')
            .replace('{seq}', chain.brokenAtSeq !== null ? formatNumber(chain.brokenAtSeq, locale) : '?')}
        />
      )
    }
    return (
      <StatusBadge
        tone="warn"
        label={pick(locale, 'Partial chain ({verified}/{total})', 'سلسلة جزئية ({verified}/{total})')
          .replace('{verified}', formatNumber(chain.entriesVerified, locale))
          .replace('{total}', formatNumber(chain.totalEntries, locale))}
      />
    )
  }, [chain, locale])

  const columns = useMemo<DataTableColumn<AuditEntry>[]>(() => [
    {
      id: 'at',
      header: pick(locale, 'Timestamp', 'الوقت'),
      cell: (row) => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums whitespace-nowrap" data-ds-ts="true">
          <Bdi>{formatDateTime(row.at, locale)}</Bdi>
        </span>
      ),
      sortValue: (row) => row.at,
      mobileRole: 'secondary',
    },
    {
      id: 'action',
      header: pick(locale, 'Action', 'الإجراء'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text">
            <Bdi>{row.action}</Bdi>
          </div>
          <div className="text-[12px] leading-[18px] text-muted font-mono truncate">
            <Bdi>{row.target}</Bdi>
          </div>
        </div>
      ),
      sortValue: (row) => row.action,
      mobileRole: 'primary',
    },
    {
      id: 'actor',
      header: pick(locale, 'Actor', 'المنفّذ'),
      cell: (row) => (
        <span className="font-mono text-[13px] leading-[20px] text-text">
          <Bdi>{row.actor}</Bdi>
        </span>
      ),
      sortValue: (row) => row.actor,
    },
    {
      id: 'outcome',
      header: pick(locale, 'Outcome', 'النتيجة'),
      cell: (row) => (
        <StatusBadge
          tone={row.outcome === 'ok' ? 'ok' : row.outcome === 'denied' ? 'warn' : 'bad'}
          label={stateLabel(locale, row.outcome)}
        />
      ),
      sortValue: (row) => row.outcome,
      mobileRole: 'metric',
    },
    {
      id: 'ip',
      header: pick(locale, 'Source IP', 'عنوان IP'),
      cell: (row) => (
        <span className="font-mono text-[12px] leading-[18px] text-muted">
          {row.ip ? <Bdi>{row.ip}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'details',
      header: t('common.details'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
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
  ], [locale, t])

  const lastEntryId = entries.length > 0 ? String(entries[entries.length - 1]!.id) : null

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
          columns={columns}
          getRowId={(row) => String(row.id)}
          getRowLabel={(row) => `${row.actor} ${row.action} ${row.target} ${row.outcome}`}
          searchPlaceholder={pick(locale, 'Filter loaded entries...', 'تصفية السجلات المحمّلة...')}
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={pick(locale, 'Outcome', 'النتيجة')}
                value={appliedFilters.outcome}
                onValueChange={(val) => {
                  const next = val as 'all' | 'ok' | 'denied' | 'failed'
                  setOutcomeFilter(next)
                  setBeforeCursor(null)
                  setAppliedFilters(prev => ({ ...prev, outcome: next }))
                }}
                options={[
                  { value: 'all', label: t('common.all') },
                  { value: 'ok', label: pick(locale, 'Succeeded (ok)', 'ناجح (ok)') },
                  { value: 'denied', label: pick(locale, 'Denied', 'مرفوض (denied)') },
                  { value: 'failed', label: t('common.failed') },
                ]}
              />
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Filter className="size-4" />}
                onClick={() => setFilterDrawerOpen(true)}
              >
                {t('common.filter')}
              </Button>
              {beforeCursor && (
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => setBeforeCursor(null)}
                >
                  {pick(locale, 'Latest', 'الأحدث')}
                </Button>
              )}
              {lastEntryId && entries.length >= 100 && (
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => setBeforeCursor(lastEntryId)}
                >
                  {pick(locale, 'Older entries', 'سجلات أقدم')}
                </Button>
              )}
            </div>
          }
          emptyTitle={pick(locale, 'No audit entries match', 'لا توجد سجلات تدقيق مطابقة')}
          emptyDescription={pick(locale, 'Adjust query filters or reset the cursor to view recent activity.', 'عدّل مرشحات الاستعلام أو أعد ضبط المؤشر لعرض النشاط الأخير.')}
        />
      )}

      <Drawer
        open={filterDrawerOpen}
        onOpenChange={setFilterDrawerOpen}
        title={pick(locale, 'Query audit ledger', 'تصفية سجل التدقيق')}
        description={pick(locale, 'Filter server-side audit history by actor, action name, or target.', 'تصفية سجل التدقيق من الخادم حسب المنفّذ أو الإجراء أو الهدف.')}
        footer={
          <>
            <Button
              variant="ghost"
              onClick={() => {
                setActorFilter('')
                setActionFilter('')
                setTargetFilter('')
                setOutcomeFilter('all')
                setBeforeCursor(null)
                setAppliedFilters({ outcome: 'all', actor: '', action: '', target: '' })
                setFilterDrawerOpen(false)
              }}
            >
              {t('common.reset')}
            </Button>
            <Button
              variant="primary"
              onClick={() => {
                setBeforeCursor(null)
                setAppliedFilters({
                  outcome: outcomeFilter,
                  actor: actorFilter,
                  action: actionFilter,
                  target: targetFilter,
                })
                setFilterDrawerOpen(false)
              }}
            >
              {t('common.apply')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={pick(locale, 'Actor', 'المنفّذ')}>
            {({ id }) => (
              <Input
                id={id}
                value={actorFilter}
                onChange={(e) => setActorFilter(e.target.value)}
                placeholder="root"
                technicalLtr
              />
            )}
          </Field>
          <Field label={pick(locale, 'Action name', 'اسم الإجراء')}>
            {({ id }) => (
              <Input
                id={id}
                value={actionFilter}
                onChange={(e) => setActionFilter(e.target.value)}
                placeholder="server.alerts.updated"
                technicalLtr
              />
            )}
          </Field>
          <Field label={pick(locale, 'Target', 'الهدف')}>
            {({ id }) => (
              <Input
                id={id}
                value={targetFilter}
                onChange={(e) => setTargetFilter(e.target.value)}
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
        title={selectedEntry?.action ?? t('common.details')}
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
                <div className="text-muted">{pick(locale, 'Entry ID', 'معرّف السجل')}</div>
                <div className="mt-1 font-mono text-text"><Bdi>{String(selectedEntry.id)}</Bdi></div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Outcome', 'النتيجة')}</div>
                <div className="mt-1">
                  <StatusBadge
                    tone={selectedEntry.outcome === 'ok' ? 'ok' : selectedEntry.outcome === 'denied' ? 'warn' : 'bad'}
                    label={stateLabel(locale, selectedEntry.outcome)}
                  />
                </div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Timestamp', 'الوقت')}</div>
                <div className="mt-1 text-text tabular-nums" data-ds-ts="true">
                  <Bdi>{formatDateTime(selectedEntry.at, locale)}</Bdi>
                </div>
              </div>
              <div>
                <div className="text-muted">{pick(locale, 'Source IP', 'عنوان IP')}</div>
                <div className="mt-1 font-mono text-text">{selectedEntry.ip ? <Bdi>{selectedEntry.ip}</Bdi> : '—'}</div>
              </div>
            </div>

            <div className="space-y-2">
              <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                {pick(locale, 'Structured payload & chain metadata', 'البيانات المهيكلة وبيانات السلسلة')}
              </h3>
              <pre className="rounded-control bg-code text-code-text p-4 font-mono text-[12px] leading-[18px] overflow-x-auto whitespace-pre-wrap break-all">
                <Bdi>{JSON.stringify(selectedEntry.detail, null, 2)}</Bdi>
              </pre>
            </div>
          </div>
        )}
      </Drawer>
    </div>
  )
}
