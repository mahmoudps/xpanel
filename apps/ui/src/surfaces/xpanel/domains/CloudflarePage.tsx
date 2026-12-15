import { Cloud, Flame, RefreshCw, Search } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useDomainCopy } from './labels.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  CloudflareComparedRecord,
  CloudflareDomainItem,
  CloudflareZoneDetail,
  WorkspacePageProps,
} from './types.ts'

export function CloudflarePage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const [domains, setDomains] = useState<CloudflareDomainItem[]>([])
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)

  const [zoneDetail, setZoneDetail] = useState<CloudflareZoneDetail | null>(null)
  const [zoneLoading, setZoneLoading] = useState(false)
  const [zoneError, setZoneError] = useState<string | null>(null)
  const [purgeTarget, setPurgeTarget] = useState<string | null>(null)

  const inspectZone = useCallback(async (domain: string) => {
    setZoneLoading(true)
    setZoneError(null)
    try {
      const detail = await apiGet<CloudflareZoneDetail>(
        `/api/account/sec/cloudflare/zone?domain=${encodeURIComponent(domain)}`,
      )
      setZoneDetail(detail)
    } catch (err) {
      setZoneDetail(null)
      setZoneError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setZoneLoading(false)
    }
  }, [t])

  const loadDomains = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const data = await apiGet<{ domains: CloudflareDomainItem[] }>('/api/account/sec/cloudflare')
      setDomains(data.domains ?? [])
    } catch (err) {
      setLoadError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void loadDomains()
  }, [loadDomains])

  const handlePurge = async () => {
    if (!purgeTarget) return
    await apiPost('/api/account/sec/cloudflare/purge', { domain: purgeTarget })
    pushToast({ title: copy.cloudflare.purgeSuccess, description: purgeTarget, tone: 'ok' })
  }

  const firstLinked = useMemo(() => domains.find(d => d.linked) ?? null, [domains])

  const domainColumns = useMemo<DataTableColumn<CloudflareDomainItem>[]>(() => [
    {
      id: 'domain',
      header: copy.common.domain,
      sortValue: d => d.domain,
      mobileRole: 'primary',
      cell: d => <span className="font-semibold text-text"><Bdi>{d.domain}</Bdi></span>,
    },
    {
      id: 'linked',
      header: copy.common.status,
      sortValue: d => (d.linked ? 1 : 0),
      mobileRole: 'metric',
      cell: d => (
        d.linked
          ? <StatusBadge tone="ok" label={copy.cloudflare.linked} icon={<Cloud className="size-3.5 shrink-0" />} />
          : <StatusBadge tone="neutral" label={copy.cloudflare.notLinked} />
      ),
    },
    {
      id: 'zoneId',
      header: copy.cloudflare.zoneId,
      sortValue: d => d.zoneId ?? '',
      mobileRole: 'secondary',
      cell: d => (
        d.zoneId
          ? <span className="font-mono text-[13px] text-text-2"><Bdi>{d.zoneId}</Bdi></span>
          : <span className="text-[13px] text-muted">{copy.cloudflare.notLinkedHint}</span>
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: d => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Search className="size-3.5" />}
            disabled={!d.linked}
            onClick={() => {
              void inspectZone(d.domain)
            }}
          >
            {copy.cloudflare.inspectZone}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Flame className="size-3.5" />}
            disabled={!d.linked}
            onClick={() => setPurgeTarget(d.domain)}
          >
            {copy.cloudflare.purgeCache}
          </Button>
        </div>
      ),
    },
  ], [copy, inspectZone])

  const recordColumns = useMemo<DataTableColumn<CloudflareComparedRecord>[]>(() => [
    {
      id: 'name',
      header: copy.cloudflare.recordName,
      sortValue: r => r.name,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-medium text-text"><Bdi>{r.name}</Bdi></span>,
    },
    {
      id: 'type',
      header: copy.common.type,
      sortValue: r => r.type,
      mobileRole: 'secondary',
      cell: r => <StatusBadge tone="info" label={r.type} />,
    },
    {
      id: 'local',
      header: copy.cloudflare.localRecords,
      cell: r => (
        r.local.length > 0
          ? <span className="font-mono text-[12px] text-text-2"><Bdi>{r.local.join(', ')}</Bdi></span>
          : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'cloudflare',
      header: copy.cloudflare.cloudflareRecords,
      cell: r => (
        r.cloudflare.length > 0
          ? <span className="font-mono text-[12px] text-text-2"><Bdi>{r.cloudflare.join(', ')}</Bdi></span>
          : <span className="text-muted">—</span>
      ),
    },
    {
      id: 'proxied',
      header: copy.cloudflare.proxied,
      cell: r => (
        r.proxied === null
          ? <span className="text-muted">—</span>
          : <StatusBadge tone={r.proxied ? 'warn' : 'neutral'} label={r.proxied ? copy.common.yes : copy.common.no} />
      ),
    },
    {
      id: 'state',
      header: copy.common.status,
      sortValue: r => r.state,
      mobileRole: 'metric',
      cell: (r) => {
        if (r.state === 'match') return <StatusBadge tone="ok" label={copy.cloudflare.stateMatch} />
        if (r.state === 'differs') return <StatusBadge tone="warn" label={copy.cloudflare.stateDiffers} />
        if (r.state === 'missing_at_cloudflare') return <StatusBadge tone="warn" label={copy.cloudflare.stateMissingRemote} />
        return <StatusBadge tone="info" label={copy.cloudflare.stateOnlyRemote} />
      },
    },
  ], [copy])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={domains.length > 0 && !firstLinked ? 'host-gated' : (page.disposition ?? 'verified')}
          />
        }
        primaryAction={
          firstLinked
            ? {
                label: copy.cloudflare.inspectZone,
                icon: <Search className="size-4" />,
                onClick: () => {
                  void inspectZone(firstLinked.domain)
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
              void loadDomains()
            },
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={() => {
            void loadDomains()
          }}
        />
      ) : loading && domains.length === 0 ? (
        <TableSkeleton rows={4} columns={4} />
      ) : (
        <>
          <DataTable
            rows={domains}
            columns={domainColumns}
            getRowId={d => d.domain}
            getRowLabel={d => d.domain}
            searchable
            searchPlaceholder={copy.cloudflare.searchPlaceholder}
            searchMatcher={(d, q) => d.domain.toLowerCase().includes(q) || (d.zoneId?.toLowerCase().includes(q) ?? false)}
            emptyTitle={t('states.emptyDefaultTitle')}
            emptyDescription={copy.common.noDomains}
          />

          {zoneLoading ? (
            <Skeleton heightClass="h-64" />
          ) : zoneError ? (
            <ErrorState message={zoneError} />
          ) : zoneDetail ? (
            <Card>
              <CardHeader
                title={
                  <span className="inline-flex items-center gap-2">
                    <span>{copy.cloudflare.zoneDetailsTitle}:</span>
                    <Bdi>{zoneDetail.domain}</Bdi>
                  </span>
                }
                subtitle={zoneDetail.truncated ? copy.cloudflare.truncatedNotice : undefined}
                actions={
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<Flame className="size-3.5" />}
                    onClick={() => setPurgeTarget(zoneDetail.domain)}
                  >
                    {copy.cloudflare.purgeCache}
                  </Button>
                }
              />
              <CardBody>
                <div className="space-y-6">
                  <dl className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-4 m-0">
                    <div>
                      <dt className="text-[12px] leading-[18px] text-muted">{copy.cloudflare.zoneStatus}</dt>
                      <dd className="mt-1 m-0 font-medium text-text">
                        <StatusBadge
                          tone={zoneDetail.status === 'active' && !zoneDetail.paused ? 'ok' : 'warn'}
                          label={zoneDetail.paused ? copy.cloudflare.paused : zoneDetail.status}
                        />
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[12px] leading-[18px] text-muted">{copy.cloudflare.sslMode}</dt>
                      <dd className="mt-1 m-0 font-mono text-[14px] text-text">
                        <Bdi>{zoneDetail.sslMode}</Bdi>
                      </dd>
                    </div>
                    <div className="sm:col-span-2">
                      <dt className="text-[12px] leading-[18px] text-muted">{copy.cloudflare.nameservers}</dt>
                      <dd className="mt-1 m-0 font-mono text-[13px] text-text-2">
                        <Bdi>{zoneDetail.nameServers.join(', ') || '—'}</Bdi>
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[12px] leading-[18px] text-muted">{copy.cloudflare.observedAt}</dt>
                      <dd className="mt-1 m-0 text-[13px] text-text-2" data-ds-ts="true">
                        <Bdi>{formatDateTime(zoneDetail.observedAt, locale)}</Bdi>
                      </dd>
                    </div>
                  </dl>

                  <DataTable
                    rows={zoneDetail.records}
                    columns={recordColumns}
                    getRowId={r => `${r.name}:${r.type}`}
                    getRowLabel={r => `${r.name} ${r.type}`}
                    searchable
                    searchPlaceholder={copy.zoneEditor.searchPlaceholder}
                    searchMatcher={(r, q) => r.name.toLowerCase().includes(q) || r.type.toLowerCase().includes(q)}
                  />
                </div>
              </CardBody>
            </Card>
          ) : null}
        </>
      )}

      <ConfirmDialog
        open={Boolean(purgeTarget)}
        onOpenChange={(open) => {
          if (!open) setPurgeTarget(null)
        }}
        title={copy.cloudflare.purgeTitle}
        description={copy.cloudflare.purgeDesc}
        targetLabel={purgeTarget ?? undefined}
        confirmLabel={copy.cloudflare.purgeCache}
        onConfirm={handlePurge}
      />
    </div>
  )
}
