import { KeyRound, Link2, Plus, RefreshCw, RotateCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  DateCell,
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
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { CopyTextButton, parseApiError, useDomainHeader } from './shared.tsx'
import type { DynamicDnsEntry, DynamicDnsResponse, WorkspacePageProps } from './types.ts'
import './messages.ts'

const DDNS_HOST_RE = /^(?=.{1,253}$)[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/

export function DynamicDnsPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()

  const {
    data: view,
    loading,
    error: viewError,
    reload: loadView,
  } = useLiveResource((signal) => apiGet<DynamicDnsResponse>('/api/account/dynamic-dns', { signal }))
  const loadError = viewError ? parseApiError(viewError, t('states.errorDefaultBody')).message : null

  // Create Drawer
  const [createOpen, setCreateOpen] = useState(false)
  const [zone, setZone] = useState('')
  const [hostname, setHostname] = useState('')
  const [recordType, setRecordType] = useState<'A' | 'AAAA'>('A')
  const [description, setDescription] = useState('')
  const [formError, setFormError] = useState<string | null>(null)
  const [createRevision, setCreateRevision] = useState('')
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

  const openCreateDrawer = useCallback(() => {
    setZone(view?.zones[0]?.name ?? '')
    setHostname('')
    setRecordType('A')
    setDescription('')
    setFormError(null)
    setCreateRevision(view?.revision ?? '')
    setCreateOpen(true)
  }, [view?.zones, view?.revision])

  const handleCreate = async () => {
    if (!view) return
    const host = hostname.trim().toLowerCase()
    if (!DDNS_HOST_RE.test(host) || !zone || (host !== zone && !host.endsWith(`.${zone}`))) {
      setFormError(t('xpanelDomains.dynamicDns.invalidHostname'))
      return
    }
    setCreating(true)
    setFormError(null)
    try {
      const res = await apiPost<DynamicDnsResponse>('/api/account/dynamic-dns', {
        expectedRevision: createRevision,
        zone,
        hostname: host,
        type: recordType,
        description: description.trim(),
      })
      await loadView()
      setCreateOpen(false)
      if (res.issued) {
        setPreviewInfo({ id: res.issued.id, hostname: host, secret: res.issued.secret })
      }
      pushToast({ title: t('xpanelDomains.common.created'), description: host, tone: 'ok' })
    } catch (err) {
      const parsed = parseApiError(err, t('xpanelDomains.common.saveFailed'))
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
    await loadView()
    if (res.issued) {
      setPreviewInfo({ id: res.issued.id, hostname: rotateTarget.hostname, secret: res.issued.secret })
    }
    pushToast({ title: t('xpanelDomains.common.saved'), description: rotateTarget.hostname, tone: 'ok' })
  }

  const handleDelete = async () => {
    if (!deleteTarget || !view) return
    await apiDelete<DynamicDnsResponse>(`/api/account/dynamic-dns/${deleteTarget.id}`, {
      expectedRevision: view.revision,
    })
    await loadView()
    pushToast({ title: t('xpanelDomains.common.deleted'), description: deleteTarget.hostname, tone: 'ok' })
  }

  const columns = useMemo<DataTableColumn<DynamicDnsEntry>[]>(() => [
    {
      id: 'hostname',
      header: t('xpanelDomains.dynamicDns.hostname'),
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
      header: t('xpanelDomains.dynamicDns.recordType'),
      sortValue: r => r.type,
      mobileRole: 'secondary',
      cell: r => <StatusBadge tone="info" label={r.type} />,
    },
    {
      id: 'state',
      header: t('xpanelDomains.common.status'),
      sortValue: r => (r.pending ? 0 : 1),
      mobileRole: 'metric',
      cell: r => (
        r.pending
          ? <StatusBadge tone="warn" label={t('xpanelDomains.dynamicDns.pendingPublish')} />
          : <StatusBadge tone="ok" label={t('xpanelDomains.dynamicDns.activeState')} />
      ),
    },
    {
      id: 'lastChangedAt',
      header: t('xpanelDomains.dynamicDns.lastChanged'),
      sortValue: r => r.lastChangedAt ?? r.updatedAt,
      cell: r => (
        <span className="text-[13px] leading-[20px] text-text-2">
          {r.lastChangedAt ? <DateCell>{formatDateTime(r.lastChangedAt, locale)}</DateCell> : '—'}
        </span>
      ),
    },
  ], [t, locale])

  const rowActions = useMemo<readonly RowAction<DynamicDnsEntry>[]>(() => [
    {
      id: 'menu',
      action: r => (
        <ActionMenu
          items={[
            {
              id: 'preview-url',
              label: t('xpanelDomains.dynamicDns.updateUrl'),
              icon: <Link2 className="size-4" />,
              onSelect: () => setPreviewInfo({ id: r.id, hostname: r.hostname }),
            },
            {
              id: 'rotate',
              label: t('xpanelDomains.dynamicDns.rotateSecret'),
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
  ], [t])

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
          label: t('xpanelDomains.dynamicDns.createHostname'),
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
          onRetry={loadView}
        />
      ) : loading && !view ? (
        <TableSkeleton rows={4} columns={5} />
      ) : (
        <DataTable
          rows={view?.entries ?? []}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.hostname}
          searchable
          searchPlaceholder={t('xpanelDomains.dynamicDns.searchPlaceholder')}
          searchMatcher={(r, q) => r.hostname.toLowerCase().includes(q) || r.description.toLowerCase().includes(q)}
          emptyTitle={t('states.emptyDefaultTitle')}
          emptyDescription={t('states.emptyDefaultBody')}
          emptyAction={
            view && view.zones.length > 0 ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openCreateDrawer}>
                {t('xpanelDomains.dynamicDns.createHostname')}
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
        title={t('xpanelDomains.dynamicDns.createHostname')}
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
          <Field label={t('xpanelDomains.dynamicDns.zone')} required>
            {({ id }) => (
              <Select
                id={id}
                value={zone}
                onValueChange={setZone}
                options={(view?.zones ?? []).map(z => ({ value: z.name, label: z.name }))}
              />
            )}
          </Field>
          <Field label={t('xpanelDomains.dynamicDns.hostname')} required>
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
          <Field label={t('xpanelDomains.dynamicDns.recordType')} required>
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
          <Field label={t('xpanelDomains.dynamicDns.description')}>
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
        title={previewInfo?.secret ? t('xpanelDomains.dynamicDns.issuedTitle') : t('xpanelDomains.dynamicDns.updateUrl')}
        description={previewInfo?.secret ? t('xpanelDomains.dynamicDns.issuedWarning') : t('xpanelDomains.dynamicDns.endpointNote')}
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
                <span className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.dynamicDns.credentialId')}</span>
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
                    {t('xpanelDomains.dynamicDns.credentialSecret')}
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
                <span className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.dynamicDns.updateUrlLabel')}</span>
                <CopyTextButton value={previewUpdateUrl} />
              </div>
              <div className="font-mono text-[13px] text-text break-all">
                <Bdi>{previewUpdateUrl}</Bdi>
              </div>
            </div>

            <div className="rounded-control border border-line bg-subtle p-3 space-y-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[12px] leading-[18px] text-muted">{t('xpanelDomains.dynamicDns.curlExampleLabel')}</span>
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
        reversible={false}
        open={Boolean(rotateTarget)}
        onOpenChange={(open) => {
          if (!open) setRotateTarget(null)
        }}
        title={t('xpanelDomains.dynamicDns.rotateTitle')}
        description={t('xpanelDomains.dynamicDns.rotateDesc')}
        targetLabel={rotateTarget?.hostname ?? ''}
        confirmLabel={t('xpanelDomains.dynamicDns.rotateSecret')}
        onConfirm={handleRotate}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelDomains.dynamicDns.deleteTitle')}
        description={t('xpanelDomains.dynamicDns.deleteDesc')}
        targetLabel={deleteTarget?.hostname ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={handleDelete}
      />
    </div>
  )
}
