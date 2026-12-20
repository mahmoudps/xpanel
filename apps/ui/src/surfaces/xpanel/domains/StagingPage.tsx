import { ArrowUpRight, CopyPlus, Eye, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  LiveReadState,
  PageHeader,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useDomainCopy } from './labels.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainKind,
  StagingRecord,
  StagingReviewResponse,
  StagingReviewRow,
  StagingWorkspaceResponse,
  WorkspacePageProps,
} from './types.ts'

/** What the server observed after the change; anything but the finished outcome needs a look. */
interface StagingOutcome {
  readonly outcome: 'copied' | 'promoted' | 'discarded' | 'incomplete' | 'unknown'
  readonly counts?: { readonly applied?: number }
  readonly results?: readonly unknown[]
}

interface StagingRow {
  readonly domainId: string
  readonly domain: string
  readonly kind: DomainKind
  readonly record: StagingRecord | null
}

export function StagingPage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadWorkspace,
  } = useLiveResource((signal) => apiGet<StagingWorkspaceResponse>('/api/account/staging', { signal }))
  const loadError = workspaceError ? parseApiError(workspaceError, t('states.errorDefaultBody')).message : null
  const [busyDomainId, setBusyDomainId] = useState<string | null>(null)

  // Review & Promote Drawer
  const [reviewTarget, setReviewTarget] = useState<StagingRow | null>(null)
  const [reviewData, setReviewData] = useState<StagingReviewResponse | null>(null)
  const [reviewLoading, setReviewLoading] = useState(false)
  const [reviewError, setReviewError] = useState<string | null>(null)
  const [reviewRecordsRevision, setReviewRecordsRevision] = useState('')
  const [promoteAck, setPromoteAck] = useState(false)
  const [promoting, setPromoting] = useState(false)

  // Copy and discard ConfirmDialogs
  const [copyTarget, setCopyTarget] = useState<StagingRow | null>(null)
  const [discardTarget, setDiscardTarget] = useState<StagingRow | null>(null)

  const rows = useMemo<StagingRow[]>(() => {
    if (!workspace) return []
    const byDomain = new Map(workspace.records.map(r => [r.domainId, r]))
    return workspace.domains.map(d => ({
      domainId: d.id,
      domain: d.name,
      kind: d.kind,
      record: byDomain.get(d.id) ?? null,
    }))
  }, [workspace])

  const agentConnected = workspace?.capabilities.agent ?? false

  const handleCopyStaging = useCallback(async (row: StagingRow) => {
    if (!workspace) return
    setBusyDomainId(row.domainId)
    try {
      const done = await apiPost<StagingOutcome>(`/api/account/staging/${row.domainId}/copy`, {
        expectedRecordsRevision: workspace.revision,
      })
      await loadWorkspace()
      if (done.outcome === 'copied') pushToast({ title: copy.staging.copyStarted, description: row.domain, tone: 'ok' })
      else pushToast({ title: copy.staging.copyUnfinished, description: row.domain, tone: 'warn' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setBusyDomainId(null)
    }
  }, [workspace, loadWorkspace, pushToast, copy.staging.copyStarted, copy.common.saveFailed])

  const openReviewDrawer = useCallback(async (row: StagingRow) => {
    setReviewTarget(row)
    setReviewData(null)
    setReviewError(null)
    setPromoteAck(false)
    setReviewRecordsRevision(workspace?.revision ?? '')
    setReviewLoading(true)
    try {
      const data = await apiPost<StagingReviewResponse>(`/api/account/staging/${row.domainId}/review`, {})
      setReviewData(data)
    } catch (err) {
      setReviewError(parseApiError(err, copy.common.saveFailed).message)
    } finally {
      setReviewLoading(false)
    }
  }, [copy.common.saveFailed, workspace?.revision])

  const handlePromote = async () => {
    if (!reviewTarget || !reviewData || !workspace || !promoteAck) return
    setPromoting(true)
    setReviewError(null)
    try {
      const done = await apiPost<StagingOutcome>(`/api/account/staging/${reviewTarget.domainId}/promote`, {
        expectedRecordsRevision: reviewRecordsRevision,
        expectedRevision: reviewData.revision,
      })
      await loadWorkspace()
      if (done.outcome === 'promoted') {
        pushToast({ title: copy.staging.promotedSuccess, description: reviewTarget.domain, tone: 'ok' })
        setReviewTarget(null)
        return
      }
      const applied = done.counts?.applied ?? 0
      setPromoteAck(false)
      setReviewData(null)
      setReviewError(copy.staging.promoteUnfinished(formatNumber(applied, locale), formatNumber(done.results?.length ?? applied, locale)))
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setReviewError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setPromoting(false)
    }
  }

  const handleDiscard = async () => {
    if (!discardTarget || !workspace) return
    const done = await apiPost<StagingOutcome>(`/api/account/staging/${discardTarget.domainId}/discard`, {
      expectedRecordsRevision: workspace.revision,
    })
    await loadWorkspace()
    if (done.outcome === 'discarded') pushToast({ title: copy.staging.discardedSuccess, description: discardTarget.domain, tone: 'ok' })
    else pushToast({ title: copy.staging.discardUnfinished, description: discardTarget.domain, tone: 'warn' })
  }

  const renderStateBadge = useCallback((record: StagingRecord | null) => {
    if (!record) return <StatusBadge tone="neutral" label={copy.staging.stateNone} />
    switch (record.state) {
      case 'ready':
        return <StatusBadge tone="ok" label={copy.staging.stateReady} />
      case 'incomplete':
        return <StatusBadge tone="warn" label={copy.staging.stateIncomplete} />
      case 'unknown':
        return <StatusBadge tone="bad" label={copy.staging.stateUnknown} />
    }
  }, [copy.staging])

  const columns = useMemo<DataTableColumn<StagingRow>[]>(() => [
    {
      id: 'domain',
      header: copy.common.domain,
      sortValue: row => row.domain,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-semibold text-text">
          <Bdi>{row.domain}</Bdi>
        </span>
      ),
    },
    {
      id: 'state',
      header: copy.common.status,
      sortValue: row => row.record?.state ?? 'none',
      mobileRole: 'secondary',
      cell: row => renderStateBadge(row.record),
    },
    {
      id: 'files',
      header: copy.staging.filesCount,
      numeric: true,
      sortValue: row => row.record?.files ?? 0,
      mobileRole: 'metric',
      cell: row => (
        <span className="tabular-nums text-text">
          {row.record ? formatNumber(row.record.files, locale) : '—'}
        </span>
      ),
    },
    {
      id: 'createdAt',
      header: copy.common.createdAt,
      sortValue: row => row.record?.createdAt ?? '',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2" data-ds-ts={row.record ? 'true' : undefined}>
          {row.record ? <Bdi>{formatDateTime(row.record.createdAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'promotedAt',
      header: copy.staging.promotedAt,
      sortValue: row => row.record?.promotedAt ?? '',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2" data-ds-ts={row.record?.promotedAt ? 'true' : undefined}>
          {row.record?.promotedAt ? <Bdi>{formatDateTime(row.record.promotedAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        const hasCopy = Boolean(row.record)
        const isReady = row.record?.state === 'ready'
        const isBusy = busyDomainId === row.domainId
        return (
          <div className="inline-flex items-center justify-end gap-2">
            {!hasCopy ? (
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<CopyPlus className="size-3.5" />}
                disabled={!agentConnected || isBusy}
                loading={isBusy}
                onClick={() => setCopyTarget(row)}
              >
                {copy.staging.createCopy}
              </Button>
            ) : (
              <ActionMenu
                items={[
                  {
                    id: 'review',
                    label: copy.staging.reviewAndPromote,
                    icon: <Eye className="size-4" />,
                    disabled: !agentConnected || !isReady,
                    onSelect: () => {
                      void openReviewDrawer(row)
                    },
                  },
                  {
                    id: 'discard',
                    label: copy.staging.discard,
                    icon: <Trash2 className="size-4" />,
                    destructive: true,
                    disabled: !agentConnected,
                    onSelect: () => setDiscardTarget(row),
                  },
                ]}
              />
            )}
          </div>
        )
      },
    },
  ], [copy, renderStateBadge, locale, busyDomainId, agentConnected, openReviewDrawer])

  const diffColumns = useMemo<DataTableColumn<StagingReviewRow>[]>(() => [
    {
      id: 'path',
      header: copy.staging.diffFile,
      sortValue: r => r.path,
      mobileRole: 'primary',
      cell: r => <span className="font-mono text-[13px] text-text"><Bdi>{r.path}</Bdi></span>,
    },
    {
      id: 'change',
      header: copy.staging.diffChange,
      sortValue: r => r.change,
      mobileRole: 'secondary',
      cell: r => (
        <StatusBadge
          tone={r.change === 'add' ? 'ok' : r.change === 'change' ? 'info' : 'bad'}
          label={
            r.change === 'add'
              ? copy.staging.changeAdd
              : r.change === 'change'
                ? copy.staging.changeUpdate
                : copy.staging.changeRemove
          }
        />
      ),
    },
    {
      id: 'bytes',
      header: copy.staging.diffSize,
      numeric: true,
      sortValue: r => r.bytes,
      mobileRole: 'metric',
      cell: r => <span className="tabular-nums text-text-2">{formatBytes(r.bytes, locale)}</span>,
    },
  ], [copy.staging, locale])

  const firstUnstaged = useMemo(() => rows.find(r => !r.record) ?? null, [rows])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={workspace && !agentConnected ? 'host-gated' : (page.disposition ?? 'verified')}
            detail={workspace && !agentConnected ? copy.common.hostAgentUnavailable : undefined}
          />
        }
        primaryAction={
          firstUnstaged
            ? {
                label: copy.staging.createCopy,
                icon: <CopyPlus className="size-4" />,
                disabled: !agentConnected || busyDomainId !== null,
                onClick: () => setCopyTarget(firstUnstaged),
              }
            : undefined
        }
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadWorkspace()
            },
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={loadWorkspace}
        />
      ) : loading && !workspace ? (
        <TableSkeleton rows={5} columns={5} />
      ) : (
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={row => row.domainId}
          getRowLabel={row => row.domain}
          searchable
          searchPlaceholder={copy.staging.searchPlaceholder}
          searchMatcher={(row, q) => row.domain.toLowerCase().includes(q)}
          emptyTitle={t('states.emptyDefaultTitle')}
          emptyDescription={copy.common.noDomains}
        />
      )}

      <Drawer
        open={Boolean(reviewTarget)}
        onOpenChange={(open) => {
          if (!open && !promoting) setReviewTarget(null)
        }}
        title={reviewTarget ? `${copy.staging.reviewTitle}: ${reviewTarget.domain}` : copy.staging.reviewTitle}
        description={copy.staging.reviewDesc}
        footer={
          <>
            <Button variant="secondary" onClick={() => setReviewTarget(null)} disabled={promoting}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              leadingIcon={<ArrowUpRight className="size-4" />}
              loading={promoting}
              disabled={!reviewData || !promoteAck || promoting}
              onClick={() => {
                void handlePromote()
              }}
            >
              {copy.staging.promoteAction}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          {reviewError && <ErrorState message={reviewError} />}

          {reviewLoading ? (
            <TableSkeleton rows={4} columns={3} />
          ) : reviewData ? (
            <>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 rounded-card border border-line bg-subtle p-4">
                <div>
                  <div className="text-[12px] leading-[18px] text-muted">{copy.staging.liveFolder}</div>
                  <div className="mt-1 font-mono text-[13px] text-text break-all">
                    <Bdi>{reviewData.live.path}</Bdi>
                  </div>
                  <div className="mt-1 text-[12px] leading-[18px] text-text-2 tabular-nums">
                    {formatNumber(reviewData.live.files, locale)} · {formatBytes(reviewData.live.bytes, locale)}
                  </div>
                </div>
                <div>
                  <div className="text-[12px] leading-[18px] text-muted">{copy.staging.stagingFolder}</div>
                  <div className="mt-1 font-mono text-[13px] text-text break-all">
                    <Bdi>{reviewData.staging.path}</Bdi>
                  </div>
                  <div className="mt-1 text-[12px] leading-[18px] text-text-2 tabular-nums">
                    {formatNumber(reviewData.staging.files, locale)} · {formatBytes(reviewData.staging.bytes, locale)}
                  </div>
                </div>
              </div>

              <DataTable
                rows={reviewData.rows}
                columns={diffColumns}
                getRowId={r => `${r.change}:${r.path}`}
                getRowLabel={r => r.path}
                searchable={false}
                pageSize={10}
                emptyTitle={copy.staging.noDiffChanges}
              />

              <Switch
                label={copy.staging.confirmPromoteLabel}
                checked={promoteAck}
                onCheckedChange={setPromoteAck}
                disabled={promoting}
              />
            </>
          ) : null}
        </div>
      </Drawer>

      <ConfirmDialog
        open={Boolean(copyTarget)}
        onOpenChange={(open) => {
          if (!open) setCopyTarget(null)
        }}
        title={copy.staging.copyTitle}
        description={copy.staging.copyDesc}
        targetLabel={copyTarget?.domain}
        confirmLabel={copy.staging.createCopy}
        onConfirm={async () => {
          if (copyTarget) await handleCopyStaging(copyTarget)
        }}
      />

      <ConfirmDialog
        open={Boolean(discardTarget)}
        onOpenChange={(open) => {
          if (!open) setDiscardTarget(null)
        }}
        title={copy.staging.discardTitle}
        description={copy.staging.discardDesc}
        targetLabel={discardTarget?.domain}
        destructive
        confirmLabel={copy.staging.discard}
        onConfirm={handleDiscard}
      />
    </div>
  )
}
