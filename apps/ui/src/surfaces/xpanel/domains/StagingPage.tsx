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
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainKind,
  StagingRecord,
  StagingReviewResponse,
  StagingReviewRow,
  StagingWorkspaceResponse,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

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
  const { locale, t } = useI18n()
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
  const [promoting, setPromoting] = useState(false)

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
      if (done.outcome === 'copied') pushToast({ title: t('xpanelDomains.staging.copyStarted'), description: row.domain, tone: 'ok' })
      else pushToast({ title: t('xpanelDomains.staging.copyUnfinished'), description: row.domain, tone: 'warn' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setBusyDomainId(null)
    }
  }, [workspace, loadWorkspace, pushToast, t])

  const openReviewDrawer = useCallback(async (row: StagingRow) => {
    setReviewTarget(row)
    setReviewData(null)
    setReviewError(null)
    setReviewRecordsRevision(workspace?.revision ?? '')
    setReviewLoading(true)
    try {
      const data = await apiPost<StagingReviewResponse>(`/api/account/staging/${row.domainId}/review`, {})
      setReviewData(data)
    } catch (err) {
      setReviewError(parseApiError(err, t('xpanelDomains.common.saveFailed')).message)
    } finally {
      setReviewLoading(false)
    }
  }, [t, workspace?.revision])

  const handlePromote = async () => {
    if (!reviewTarget || !reviewData || !workspace) return
    setPromoting(true)
    setReviewError(null)
    try {
      const done = await apiPost<StagingOutcome>(`/api/account/staging/${reviewTarget.domainId}/promote`, {
        expectedRecordsRevision: reviewRecordsRevision,
        expectedRevision: reviewData.revision,
      })
      await loadWorkspace()
      if (done.outcome === 'promoted') {
        pushToast({ title: t('xpanelDomains.staging.promotedSuccess'), description: reviewTarget.domain, tone: 'ok' })
        setReviewTarget(null)
        return
      }
      const applied = done.counts?.applied ?? 0
      setReviewData(null)
      setReviewError(t('xpanelDomains.staging.promoteUnfinished', { applied: formatNumber(applied, locale), total: formatNumber(done.results?.length ?? applied, locale) }))
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
    if (done.outcome === 'discarded') pushToast({ title: t('xpanelDomains.staging.discardedSuccess'), description: discardTarget.domain, tone: 'ok' })
    else pushToast({ title: t('xpanelDomains.staging.discardUnfinished'), description: discardTarget.domain, tone: 'warn' })
  }

  const renderStateBadge = useCallback((record: StagingRecord | null) => {
    if (!record) return <StatusBadge tone="neutral" label={t('xpanelDomains.staging.stateNone')} />
    switch (record.state) {
      case 'ready':
        return <StatusBadge tone="ok" label={t('xpanelDomains.staging.stateReady')} />
      case 'incomplete':
        return <StatusBadge tone="warn" label={t('xpanelDomains.staging.stateIncomplete')} />
      case 'unknown':
        return <StatusBadge tone="bad" label={t('xpanelDomains.staging.stateUnknown')} />
    }
  }, [t])

  const columns = useMemo<DataTableColumn<StagingRow>[]>(() => [
    {
      id: 'domain',
      header: t('xpanelDomains.common.domain'),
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
      header: t('xpanelDomains.common.status'),
      sortValue: row => row.record?.state ?? 'none',
      mobileRole: 'secondary',
      cell: row => renderStateBadge(row.record),
    },
    {
      id: 'files',
      header: t('xpanelDomains.staging.filesCount'),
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
      header: t('xpanelDomains.common.createdAt'),
      sortValue: row => row.record?.createdAt ?? '',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2" data-ds-ts={row.record ? 'true' : undefined}>
          {row.record ? <Bdi>{formatDateTime(row.record.createdAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'promotedAt',
      header: t('xpanelDomains.staging.promotedAt'),
      sortValue: row => row.record?.promotedAt ?? '',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2" data-ds-ts={row.record?.promotedAt ? 'true' : undefined}>
          {row.record?.promotedAt ? <Bdi>{formatDateTime(row.record.promotedAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('xpanelDomains.common.actions'),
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
                onClick={() => {
                  void handleCopyStaging(row)
                }}
              >
                {t('xpanelDomains.staging.createCopy')}
              </Button>
            ) : (
              <ActionMenu
                items={[
                  {
                    id: 'review',
                    label: t('xpanelDomains.staging.reviewAndPromote'),
                    icon: <Eye className="size-4" />,
                    disabled: !agentConnected || !isReady,
                    onSelect: () => {
                      void openReviewDrawer(row)
                    },
                  },
                  {
                    id: 'discard',
                    label: t('xpanelDomains.staging.discard'),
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
  ], [t, renderStateBadge, locale, busyDomainId, agentConnected, openReviewDrawer, handleCopyStaging])

  const diffColumns = useMemo<DataTableColumn<StagingReviewRow>[]>(() => [
    {
      id: 'path',
      header: t('xpanelDomains.staging.diffFile'),
      sortValue: r => r.path,
      mobileRole: 'primary',
      cell: r => <span className="font-mono text-[13px] text-text"><Bdi>{r.path}</Bdi></span>,
    },
    {
      id: 'change',
      header: t('xpanelDomains.staging.diffChange'),
      sortValue: r => r.change,
      mobileRole: 'secondary',
      cell: r => (
        <StatusBadge
          tone={r.change === 'add' ? 'ok' : r.change === 'change' ? 'info' : 'bad'}
          label={
            r.change === 'add'
              ? t('xpanelDomains.staging.changeAdd')
              : r.change === 'change'
                ? t('xpanelDomains.staging.changeUpdate')
                : t('xpanelDomains.staging.changeRemove')
          }
        />
      ),
    },
    {
      id: 'bytes',
      header: t('xpanelDomains.staging.diffSize'),
      numeric: true,
      sortValue: r => r.bytes,
      mobileRole: 'metric',
      cell: r => <span className="tabular-nums text-text-2">{formatBytes(r.bytes, locale)}</span>,
    },
  ], [t, locale])

  const firstUnstaged = useMemo(() => rows.find(r => !r.record) ?? null, [rows])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={workspace && !agentConnected ? 'host-gated' : (page.disposition ?? 'verified')}
            detail={workspace && !agentConnected ? t('xpanelDomains.common.hostAgentUnavailable') : undefined}
          />
        }
        primaryAction={
          firstUnstaged
            ? {
                label: t('xpanelDomains.staging.createCopy'),
                icon: <CopyPlus className="size-4" />,
                disabled: !agentConnected || busyDomainId !== null,
                onClick: () => {
                  void handleCopyStaging(firstUnstaged)
                },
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
          searchPlaceholder={t('xpanelDomains.staging.searchPlaceholder')}
          searchMatcher={(row, q) => row.domain.toLowerCase().includes(q)}
          emptyTitle={t('states.emptyDefaultTitle')}
          emptyDescription={t('xpanelDomains.common.noDomains')}
        />
      )}

      <Drawer
        open={Boolean(reviewTarget)}
        onOpenChange={(open) => {
          if (!open && !promoting) setReviewTarget(null)
        }}
        title={reviewTarget ? `${t('xpanelDomains.staging.reviewTitle')}: ${reviewTarget.domain}` : t('xpanelDomains.staging.reviewTitle')}
        description={t('xpanelDomains.staging.reviewDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setReviewTarget(null)} disabled={promoting}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              leadingIcon={<ArrowUpRight className="size-4" />}
              loading={promoting}
              disabled={!reviewData || promoting}
              onClick={() => {
                void handlePromote()
              }}
            >
              {t('xpanelDomains.staging.promoteAction')}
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
                  <div className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.staging.liveFolder')}</div>
                  <div className="mt-1 font-mono text-[13px] text-text break-all">
                    <Bdi>{reviewData.live.path}</Bdi>
                  </div>
                  <div className="mt-1 text-[12px] leading-[18px] text-text-2 tabular-nums">
                    {formatNumber(reviewData.live.files, locale)} · {formatBytes(reviewData.live.bytes, locale)}
                  </div>
                </div>
                <div>
                  <div className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.staging.stagingFolder')}</div>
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
                emptyTitle={t('xpanelDomains.staging.noDiffChanges')}
              />

              <p className="text-[13px] leading-[20px] text-text-2">{t('xpanelDomains.staging.promoteNote')}</p>
            </>
          ) : null}
        </div>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={Boolean(discardTarget)}
        onOpenChange={(open) => {
          if (!open) setDiscardTarget(null)
        }}
        title={t('xpanelDomains.staging.discardTitle')}
        description={t('xpanelDomains.staging.discardDesc')}
        targetLabel={discardTarget?.domain ?? ''}
        destructive
        confirmLabel={t('xpanelDomains.staging.discard')}
        onConfirm={handleDiscard}
      />
    </div>
  )
}
