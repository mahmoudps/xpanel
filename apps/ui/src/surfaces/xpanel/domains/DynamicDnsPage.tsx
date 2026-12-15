import { KeyRound, Link2, Plus, RefreshCw, RotateCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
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
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useDomainCopy } from './labels.ts'
import { CopyTextButton, parseApiError, useDomainHeader } from './shared.tsx'
import type { DynamicDnsEntry, DynamicDnsResponse, WorkspacePageProps } from './types.ts'

const DDNS_HOST_RE = /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/

export function DynamicDnsPage(props: WorkspacePageProps) {
  const { page } = props
  const { t } = useI18n()
  const { locale, copy } = useDomainCopy()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const [view, setView] = useState<DynamicDnsResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)

  // Create Drawer
  const [createOpen, setCreateOpen] = useState(false)
  const [zone, setZone] = useState('')
  const [hostname, setHostname] = useState('')
  const [recordType, setRecordType] = useState<'A' | 'AAAA'>('A')
  const [description, setDescription] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)

  // Issued secret / URL preview Dialog
  const [previewInfo, setPreviewInfo] = useState<{
    readonly id: string
    readonly hostname: string
    readonly secret?: string
  } | null>(null)

  // Rotate & Delete ConfirmDialogs
  const [rotateTarget, setRotateTarget] = useState<DynamicDnsEntry | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<DynamicDnsEntry | null>(null)

  const loadView = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const data = await apiGet<DynamicDnsResponse>('/api/account/dynamic-dns')
      setView(data)
      setZone(prev => (prev && data.zones.some(z => z.name === prev) ? prev : (data.zones[0]?.name ?? '')))
    } catch (err) {
      setLoadError(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setLoading(false)
    }
  }, [t])

  useEffect(() => {
    void loadView()
  }, [loadView])

  const openCreateDrawer = useCallback(() => {
    setZone(view?.zones[0]?.name ?? '')
    setHostname('')
    setRecordType('A')
    setDescription('')
    setFormError(null)
    setCreateOpen(true)
  }, [view?.zones])

  const handleCreate = async () => {
    if (!view) return
    const host = hostname.trim().toLowerCase()
    if (!DDNS_HOST_RE.test(host) || !zone || (host !== zone && !host.endsWith(`.${zone}`))) {
      setFormError(copy.dynamicDns.invalidHostname)
      return
    }
    setCreating(true)
    setFormError(null)
    try {
      const res = await apiPost<DynamicDnsResponse>('/api/account/dynamic-dns', {
        expectedRevision: view.revision,
        zone,
        hostname: host,
        type: recordType,
        description: description.trim(),
      })
      setView(res)
      setCreateOpen(false)
      if (res.issued) {
        setPreviewInfo({ id: res.issued.id, hostname: host, secret: res.issued.secret })
      }
      pushToast({ title: copy.common.created, description: host, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, copy.common.saveFailed)
      setFormError(parsed.message)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setCreating(false)
    }
  }

  const handleRotate = async () => {
    if (!rotateTarget || !view) return
    const res = await apiPost<DynamicDnsResponse>(`/api/account/dynamic-dns/${rotateTarget.id}/rotate`, {
      expectedRevision: view.revision,
    })
    setView(res)
    if (res.issued) {
      setPreviewInfo({ id: res.issued.id, hostname: rotateTarget.hostname, secret: res.issued.secret })
    }
    pushToast({ title: copy.common.saved, description: rotateTarget.hostname, tone: 'ok' })
  }

  const handleDelete = async () => {
    if (!deleteTarget || !view) return
    const res = await apiDelete<DynamicDnsResponse>(`/api/account/dynamic-dns/${deleteTarget.id}`, {
      expectedRevision: view.revision,
    })
    setView(res)
    pushToast({ title: copy.common.deleted, description: deleteTarget.hostname, tone: 'ok' })
  }

  const columns = useMemo<DataTableColumn<DynamicDnsEntry>[]>(() => [
    {
      id: 'hostname',
      header: copy.dynamicDns.hostname,
      sortValue: r => r.hostname,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <div className="font-semibold text-text">
            <Bdi>{r.hostname}</Bdi>
          </div>
          {r.description && (
            <div className="mt-0.5 text-[12px] leading-[18px] text-muted truncate">
              {r.description}
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'type',
      header: copy.dynamicDns.recordType,
      sortValue: r => r.type,
      mobileRole: 'secondary',
      cell: r => <StatusBadge tone="info" label={r.type} />,
    },
    {
      id: 'state',
      header: copy.common.status,
      sortValue: r => (r.pending ? 0 : 1),
      mobileRole: 'metric',
      cell: r => (
        r.pending
          ? <StatusBadge tone="warn" label={copy.dynamicDns.pendingPublish} />
          : <StatusBadge tone="ok" label={copy.dynamicDns.activeState} />
      ),
    },
    {
      id: 'lastChangedAt',
      header: copy.dynamicDns.lastChanged,
      sortValue: r => r.lastChangedAt ?? r.updatedAt,
      cell: r => (
        <span className="text-[13px] leading-[20px] text-text-2" data-ds-ts={r.lastChangedAt ? 'true' : undefined}>
          {r.lastChangedAt ? <Bdi>{formatDateTime(r.lastChangedAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'actions',
      header: copy.common.actions,
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <ActionMenu
          items={[
            {
              id: 'preview-url',
              label: copy.dynamicDns.updateUrl,
              icon: <Link2 className="size-4" />,
              onSelect: () => setPreviewInfo({ id: r.id, hostname: r.hostname }),
            },
            {
              id: 'rotate',
              label: copy.dynamicDns.rotateSecret,
              icon: <RotateCw className="size-4" />,
              onSelect: () => setRotateTarget(r),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteTarget(r),
            },
          ]}
        />
      ),
    },
  ], [copy, locale, t])

  const origin = typeof window !== 'undefined' ? window.location.origin : ''
  const previewUpdateUrl = previewInfo
    ? `${origin}/nic/update?hostname=${encodeURIComponent(previewInfo.hostname)}`
    : ''
  const previewCurl = previewInfo
    ? `curl -fsS -u "${previewInfo.id}:${previewInfo.secret ?? '<secret>'}" "${previewUpdateUrl}"`
    : ''

  const countBadge = view
    ? `${formatNumber(view.entries.length, locale)} / ${formatNumber(view.limit, locale)}`
    : undefined

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} detail={countBadge} />}
        primaryAction={{
          label: copy.dynamicDns.createHostname,
          icon: <Plus className="size-4" />,
          disabled: !view || view.zones.length === 0 || view.entries.length >= view.limit,
          onClick: openCreateDrawer,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadView()
            },
          },
        ]}
      />

      {loadError ? (
        <ErrorState
          message={loadError}
          onRetry={() => {
            void loadView()
          }}
        />
      ) : loading && !view ? (
        <TableSkeleton rows={4} columns={5} />
      ) : (
        <DataTable
          rows={view?.entries ?? []}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.hostname}
          searchable
          searchPlaceholder={copy.dynamicDns.searchPlaceholder}
          searchMatcher={(r, q) => r.hostname.toLowerCase().includes(q) || r.description.toLowerCase().includes(q)}
          emptyTitle={t('states.emptyDefaultTitle')}
          emptyDescription={t('states.emptyDefaultBody')}
          emptyAction={
            view && view.zones.length > 0 ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openCreateDrawer}>
                {copy.dynamicDns.createHostname}
              </Button>
            ) : undefined
          }
        />
      )}

      <Drawer
        open={createOpen}
        onOpenChange={(open) => {
          if (!open && !creating) setCreateOpen(false)
        }}
        title={copy.dynamicDns.createHostname}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={creating}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={creating}
              onClick={() => {
                void handleCreate()
              }}
            >
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {formError && <ErrorState message={formError} />}
          <Field label={copy.dynamicDns.zone} required>
            {({ id }) => (
              <Select
                id={id}
                value={zone}
                onValueChange={setZone}
                options={(view?.zones ?? []).map(z => ({ value: z.name, label: z.name }))}
              />
            )}
          </Field>
          <Field label={copy.dynamicDns.hostname} required>
            {({ id }) => (
              <Input
                id={id}
                value={hostname}
                onChange={e => setHostname(e.target.value)}
                placeholder={zone ? `home.${zone}` : 'home.example.com'}
                technicalLtr
              />
            )}
          </Field>
          <Field label={copy.dynamicDns.recordType} required>
            {({ id }) => (
              <Select
                id={id}
                value={recordType}
                onValueChange={v => setRecordType(v as 'A' | 'AAAA')}
                options={[
                  { value: 'A', label: 'A (IPv4)' },
                  { value: 'AAAA', label: 'AAAA (IPv6)' },
                ]}
              />
            )}
          </Field>
          <Field label={copy.dynamicDns.description}>
            {({ id }) => (
              <Input
                id={id}
                value={description}
                onChange={e => setDescription(e.target.value)}
                maxLength={200}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Dialog
        open={Boolean(previewInfo)}
        onOpenChange={(open) => {
          if (!open) setPreviewInfo(null)
        }}
        title={previewInfo?.secret ? copy.dynamicDns.issuedTitle : copy.dynamicDns.updateUrl}
        description={previewInfo?.secret ? copy.dynamicDns.issuedWarning : copy.dynamicDns.endpointNote}
        footer={
          <Button variant="primary" onClick={() => setPreviewInfo(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {previewInfo && (
          <div className="space-y-4">
            <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[12px] leading-[18px] text-muted">{copy.dynamicDns.credentialId}</span>
                <CopyTextButton value={previewInfo.id} />
              </div>
              <div className="font-mono text-[13px] text-text break-all">
                <Bdi>{previewInfo.id}</Bdi>
              </div>
            </div>

            {previewInfo.secret && (
              <div className="rounded-control border border-warn-line bg-warn-soft p-3 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] leading-[18px] font-semibold text-warn flex items-center gap-1.5">
                    <KeyRound className="size-3.5" aria-hidden="true" />
                    {copy.dynamicDns.credentialSecret}
                  </span>
                  <CopyTextButton value={previewInfo.secret} />
                </div>
                <div className="font-mono text-[13px] text-text break-all">
                  <Bdi>{previewInfo.secret}</Bdi>
                </div>
              </div>
            )}

            <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[12px] leading-[18px] text-muted">{copy.dynamicDns.updateUrlLabel}</span>
                <CopyTextButton value={previewUpdateUrl} />
              </div>
              <div className="font-mono text-[13px] text-text break-all">
                <Bdi>{previewUpdateUrl}</Bdi>
              </div>
            </div>

            <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[12px] leading-[18px] text-muted">{copy.dynamicDns.curlExampleLabel}</span>
                <CopyTextButton value={previewCurl} />
              </div>
              <div className="font-mono text-[12px] text-text-2 break-all">
                <Bdi>{previewCurl}</Bdi>
              </div>
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={Boolean(rotateTarget)}
        onOpenChange={(open) => {
          if (!open) setRotateTarget(null)
        }}
        title={copy.dynamicDns.rotateTitle}
        description={copy.dynamicDns.rotateDesc}
        targetLabel={rotateTarget?.hostname}
        confirmLabel={copy.dynamicDns.rotateSecret}
        onConfirm={handleRotate}
      />

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={copy.dynamicDns.deleteTitle}
        description={copy.dynamicDns.deleteDesc}
        targetLabel={deleteTarget?.hostname}
        requireTypedTarget
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDelete}
      />
    </div>
  )
}
