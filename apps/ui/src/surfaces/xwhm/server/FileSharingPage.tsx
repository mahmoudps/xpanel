import { Copy, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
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
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { FolderPathField } from '../../xpanel/files/FolderPathField.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { readableName } from '../../../lib/file-names.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface ShareLinkRow {
  readonly id: string
  readonly username: string
  readonly file: string
  readonly sizeBytes: number
  readonly expiresAt: string
  readonly createdAt: string
  readonly createdBy: string
  readonly state: 'active' | 'expired'
}

interface ShareLinksResponse {
  readonly revision: string
  readonly invalid: boolean
  readonly links: readonly ShareLinkRow[]
}

interface NfsClient {
  readonly host: string
  readonly permission: 'ro' | 'rw'
  readonly squashRoot: boolean
  readonly subtreeCheck: boolean
}

interface NfsShareConfig {
  readonly id?: string
  readonly path: string
  readonly clients: readonly NfsClient[]
}

interface NfsWorkspaceResponse {
  readonly config: { readonly shares: readonly NfsShareConfig[] }
  readonly savedRevision: string
  readonly activeRevision: string
  readonly invalid: boolean
  readonly observed: {
    readonly state: 'read' | 'unavailable'
    readonly managedPresent: boolean
    readonly shares: readonly { readonly id: string; readonly path: string; readonly exportState: string }[]
    readonly foreignExports: readonly string[]
    readonly reason: string | null
  }
}

export default function FileSharingPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const links = await apiGet<ShareLinksResponse>('/api/server/file-sharing/links', { signal })
    try {
      const nfs = await apiGet<NfsWorkspaceResponse>('/api/server/file-sharing', { signal })
      return { links, nfs, nfsError: null }
    } catch (err) {
      return { links, nfs: null, nfsError: err }
    }
  })
  const linksData = data?.links ?? null
  const nfsData = data?.nfs ?? null
  const nfsError = data?.nfsError ? extractErrorInfo(data.nfsError, locale).message : null
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const [createOpen, setCreateOpen] = useState(false)
  const [filePath, setFilePath] = useState('')
  const [expiresHours, setExpiresHours] = useState('24')
  const [createdSharePath, setCreatedSharePath] = useState<string | null>(null)
  const [revokeTarget, setRevokeTarget] = useState<ShareLinkRow | null>(null)

  const [nfsDrawerOpen, setNfsDrawerOpen] = useState(false)
  const [nfsPath, setNfsPath] = useState('/srv/shares/public')
  const [nfsHost, setNfsHost] = useState('10.0.0.0/24')
  const [nfsPermission, setNfsPermission] = useState<'ro' | 'rw'>('ro')
  const [submitting, setSubmitting] = useState(false)

  const handleCreateLink = async () => {
    if (!linksData) return
    setSubmitting(true)
    try {
      const res = await apiPost<{ link: ShareLinkRow; path: string }>('/api/server/file-sharing/links', {
        path: filePath.trim(),
        expiresHours: Number(expiresHours) || 24,
        expectedRevision: linksData.revision,
      })
      setCreateOpen(false)
      setFilePath('')
      setCreatedSharePath(new URL(res.path, window.location.origin).href)
      pushToast({ title: translate(locale, 'xwhmServer.fileSharing.shareLinkCreated'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.fileSharing.createFileShareLink') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleAddNfsShare = async () => {
    if (!nfsData) return
    setSubmitting(true)
    try {
      const nextShares = [
        ...nfsData.config.shares,
        {
          path: nfsPath.trim(),
          clients: [{ host: nfsHost.trim(), permission: nfsPermission, squashRoot: true, subtreeCheck: false }],
        },
      ]
      await apiPut('/api/server/file-sharing', {
        config: { shares: nextShares },
        expectedSavedRevision: nfsData.savedRevision,
      })
      setNfsDrawerOpen(false)
      pushToast({ title: translate(locale, 'xwhmServer.fileSharing.nfsExportSavedApplyActivate'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.fileSharing.addNfsExport') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleApplyNfs = async () => {
    if (!nfsData) return
    setSubmitting(true)
    try {
      await apiPost('/api/server/file-sharing/apply', {
        expectedRevision: nfsData.savedRevision,
        expectedActiveRevision: nfsData.activeRevision,
      })
      pushToast({ title: translate(locale, 'xwhmServer.fileSharing.nfsExportsApplied'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.fileSharing.applyExports') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const linkColumns = useMemo<DataTableColumn<ShareLinkRow>[]>(() => [
    {
      id: 'file',
      header: translate(locale, 'xwhmServer.common.file'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-mono text-[13px] font-medium text-text">
            <Bdi>{readableName(row.file)}</Bdi>
          </div>
          <div className="text-[12px] text-muted font-mono">
            <Bdi>{row.username}</Bdi>
          </div>
        </div>
      ),
      sortValue: row => row.file,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmServer.common.size'),
      cell: row => <span className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</span>,
      sortValue: row => row.sizeBytes,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'expiresAt',
      header: translate(locale, 'xwhmServer.fileSharing.expires'),
      cell: row => <DateCell>{formatTimestamp(row.expiresAt, locale)}</DateCell>,
      sortValue: row => row.expiresAt,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={row.state === 'active' ? 'ok' : 'neutral'} label={stateLabel(locale, row.state)} />,
    },
  ], [locale, t])

  const rowActions: readonly RowAction<ShareLinkRow>[] = [
    {
      id: 'revoke',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-4" />}
          onClick={() => setRevokeTarget(row)}
        >
          {translate(locale, 'xwhmServer.fileSharing.revoke')}
        </Button>
      ),
    },
  ]

  const nfsColumns = useMemo<DataTableColumn<NfsShareConfig>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xwhmServer.fileSharing.exportPath'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.path}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'clients',
      header: translate(locale, 'xwhmServer.fileSharing.allowedHosts'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.clients.map(c => `${c.host} (${c.permission})`).join(', ')}</Bdi>
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'count',
      header: translate(locale, 'xwhmServer.fileSharing.clients'),
      cell: row => <span className="tabular-nums">{formatCount(row.clients.length, locale)}</span>,
      numeric: true,
      mobileRole: 'metric',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.fileSharing.createShareLink'),
          icon: <Plus className="size-4" />,
          disabled: loading || !linksData,
          onClick: () => setCreateOpen(true),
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
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <Skeleton heightClass="h-64" />
      ) : (
        <Tabs
          defaultValue="links"
          items={[
            {
              value: 'links',
              label: translate(locale, 'xwhmServer.fileSharing.temporaryFileLinks'),
              content: (
                <DataTable
                  rows={linksData?.links ?? []}
                  columns={linkColumns}
                  rowActions={rowActions}
                  getRowId={r => r.id}
                  getRowLabel={r => readableName(r.file)}
                  searchMatcher={(r, q) => readableName(r.file).toLowerCase().includes(q) || r.username.toLowerCase().includes(q)}
                  emptyTitle={translate(locale, 'xwhmServer.fileSharing.noActiveShareLinks')}
                  emptyDescription={translate(locale, 'xwhmServer.fileSharing.createTimelimitedLinkRegularFile')}
                />
              ),
            },
            {
              value: 'nfs',
              label: translate(locale, 'xwhmServer.fileSharing.nfsExports'),
              content: nfsError ? (
                <ErrorState message={nfsError} onRetry={() => void loadAll()} />
              ) : (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmServer.fileSharing.hostNfsState')}
                      actions={
                        <div className="flex flex-wrap items-center gap-2">
                          <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setNfsDrawerOpen(true)}>
                            {translate(locale, 'xwhmServer.fileSharing.addExport')}
                          </Button>
                          <Button variant="primary" size="sm" leadingIcon={<ShieldCheck className="size-4" />} loading={submitting} onClick={() => void handleApplyNfs()}>
                            {translate(locale, 'xwhmServer.fileSharing.applyExports')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="flex flex-wrap items-center gap-3 text-[13px]">
                      <StatusBadge
                        tone={nfsData?.observed.state === 'read' ? 'ok' : 'warn'}
                        label={nfsData?.observed.state === 'read' ? t('states.verified') : reasonLabel(locale, nfsData?.observed.reason) ?? t('states.hostGated')}
                      />
                      <span className="text-text-2">
                        {translate(locale, 'xwhmServer.fileSharing.foreignExports')} {formatCount(nfsData?.observed.foreignExports.length ?? 0, locale)}
                      </span>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={nfsData?.config.shares ?? []}
                    columns={nfsColumns}
                    getRowId={(r) => r.id ?? r.path}
                    getRowLabel={(r) => r.path}
                    searchable={false}
                    emptyTitle={translate(locale, 'xwhmServer.fileSharing.noNfsSharesConfigured')}
                  />
                </div>
              ),
            },
          ]}
        />
      )}

      <Drawer
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={translate(locale, 'xwhmServer.fileSharing.createFileShareLink')}
        description={translate(locale, 'xwhmServer.fileSharing.secretDownloadUrlShownOnce')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} disabled={!filePath.trim()} onClick={() => void handleCreateLink()}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <FolderPathField
            label={translate(locale, 'xwhmServer.fileSharing.absoluteFilePath')}
            value={filePath}
            onChange={setFilePath}
            expect="file"
            server
            placeholder="/home/account/archive.tar.gz"
            required
          />
          <Field label={translate(locale, 'xwhmServer.fileSharing.expiresHours')} required>
            {({ id }) => <Input id={id} type="number" min={1} max={168} technicalLtr value={expiresHours} onChange={(e) => setExpiresHours(e.target.value)} />}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={nfsDrawerOpen}
        onOpenChange={setNfsDrawerOpen}
        title={translate(locale, 'xwhmServer.fileSharing.addNfsExport')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setNfsDrawerOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleAddNfsShare()}>{t('common.save')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <FolderPathField
            label={translate(locale, 'xwhmServer.fileSharing.directoryPath')}
            value={nfsPath}
            onChange={setNfsPath}
            server
            required
          />
          <Field label={translate(locale, 'xwhmServer.fileSharing.clientIpCidr')} required>
            {({ id }) => <Input id={id} technicalLtr value={nfsHost} onChange={(e) => setNfsHost(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.fileSharing.permission')}>
            {({ id }) => (
              <Select
                id={id}
                value={nfsPermission}
                onValueChange={(v) => setNfsPermission(v as 'ro' | 'rw')}
                options={[
                  { value: 'ro', label: translate(locale, 'xwhmServer.fileSharing.readonlyRo') },
                  { value: 'rw', label: translate(locale, 'xwhmServer.fileSharing.readWriteRw') },
                ]}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Dialog
        open={Boolean(createdSharePath)}
        onOpenChange={(open) => {
          if (!open) setCreatedSharePath(null)
        }}
        title={translate(locale, 'xwhmServer.fileSharing.shareLinkCreated')}
        description={translate(locale, 'xwhmServer.fileSharing.copyLinkNowCannotRetrieved')}
        footer={
          <Button variant="primary" onClick={() => setCreatedSharePath(null)}>{t('common.close')}</Button>
        }
      >
        {createdSharePath && (
          <div className="rounded-control bg-subtle border border-line p-3 flex items-center justify-between gap-2">
            <code dir="ltr" className="text-[12px] font-mono wrap-anywhere text-text">{createdSharePath}</code>
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<Copy className="size-4" />}
              onClick={() => {
                void navigator.clipboard?.writeText(createdSharePath)
                pushToast({ title: translate(locale, 'xwhmServer.fileSharing.copiedClipboard'), tone: 'ok' })
              }}
            >
              {translate(locale, 'xwhmServer.common.copy')}
            </Button>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(revokeTarget)}
        onOpenChange={(open) => {
          if (!open) setRevokeTarget(null)
        }}
        title={translate(locale, 'xwhmServer.fileSharing.revokeShareLink')}
        description={translate(locale, 'xwhmServer.fileSharing.linkStopsWorkingOnceEveryone')}
        targetLabel={revokeTarget ? readableName(revokeTarget.file) : ''}
        destructive
        confirmLabel={translate(locale, 'xwhmServer.fileSharing.revoke')}
        onConfirm={async () => {
          if (!revokeTarget) return
          await apiDelete(`/api/server/file-sharing/links/${revokeTarget.id}`)
          pushToast({ title: translate(locale, 'xwhmServer.fileSharing.linkRevoked'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
