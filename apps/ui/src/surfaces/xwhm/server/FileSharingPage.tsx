import { Copy, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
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
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [linksData, setLinksData] = useState<ShareLinksResponse | null>(null)
  const [nfsData, setNfsData] = useState<NfsWorkspaceResponse | null>(null)
  const [nfsError, setNfsError] = useState<string | null>(null)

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

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const links = await apiGet<ShareLinksResponse>('/api/server/file-sharing/links')
      setLinksData(links)
      try {
        const nfs = await apiGet<NfsWorkspaceResponse>('/api/server/file-sharing')
        setNfsData(nfs)
        setNfsError(null)
      } catch (err) {
        setNfsData(null)
        setNfsError(extractErrorInfo(err, locale).message)
      }
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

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
      setCreatedSharePath(`${window.location.origin}${res.path}`)
      pushToast({ title: bi(locale, 'Share link created', 'تم إنشاء رابط المشاركة'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'NFS export saved (apply to activate)', 'تم حفظ تصدير NFS (قم بالتطبيق للتفعيل)'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'NFS exports applied', 'تم تطبيق تصديرات NFS'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const linkColumns = useMemo<DataTableColumn<ShareLinkRow>[]>(() => [
    {
      id: 'file',
      header: bi(locale, 'File', 'الملف'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-mono text-[13px] font-medium text-text">
            <Bdi>{row.file}</Bdi>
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
      header: bi(locale, 'Size', 'الحجم'),
      cell: row => <span className="tabular-nums">{formatBytes(row.sizeBytes, locale)}</span>,
      sortValue: row => row.sizeBytes,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'expiresAt',
      header: bi(locale, 'Expires', 'ينتهي في'),
      cell: row => <span data-ds-ts="true"><Bdi>{formatTimestamp(row.expiresAt, locale)}</Bdi></span>,
      sortValue: row => row.expiresAt,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={row.state === 'active' ? 'ok' : 'neutral'} label={row.state} />,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-4" />}
          onClick={() => setRevokeTarget(row)}
        >
          {bi(locale, 'Revoke', 'إلغاء')}
        </Button>
      ),
    },
  ], [locale, t])

  const nfsColumns = useMemo<DataTableColumn<NfsShareConfig>[]>(() => [
    {
      id: 'path',
      header: bi(locale, 'Export path', 'مسار التصدير'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.path}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'clients',
      header: bi(locale, 'Allowed hosts', 'المضيفون المسموحون'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.clients.map(c => `${c.host} (${c.permission})`).join(', ')}</Bdi>
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'count',
      header: bi(locale, 'Clients', 'العملاء'),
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
          label: bi(locale, 'Create share link', 'إنشاء رابط مشاركة'),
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
              label: bi(locale, 'Temporary file links', 'روابط الملفات المؤقتة'),
              content: (
                <DataTable
                  rows={linksData?.links ?? []}
                  columns={linkColumns}
                  getRowId={r => r.id}
                  getRowLabel={r => r.file}
                  searchMatcher={(r, q) => r.file.toLowerCase().includes(q) || r.username.toLowerCase().includes(q)}
                  emptyTitle={bi(locale, 'No active share links', 'لا توجد روابط مشاركة نشطة')}
                  emptyDescription={bi(locale, 'Create a time-limited link for a regular file inside an active account.', 'أنشئ رابطاً مؤقتاً لملف داخل حساب نشط.')}
                />
              ),
            },
            {
              value: 'nfs',
              label: bi(locale, 'NFS exports', 'تصديرات NFS'),
              content: nfsError ? (
                <ErrorState message={nfsError} onRetry={() => void loadAll()} />
              ) : (
                <div className="space-y-4">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Host NFS state', 'حالة NFS على الخادم')}
                      actions={
                        <div className="flex flex-wrap items-center gap-2">
                          <Button variant="secondary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setNfsDrawerOpen(true)}>
                            {bi(locale, 'Add export', 'إضافة تصدير')}
                          </Button>
                          <Button variant="primary" size="sm" leadingIcon={<ShieldCheck className="size-4" />} loading={submitting} onClick={() => void handleApplyNfs()}>
                            {bi(locale, 'Apply exports', 'تطبيق التصديرات')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="flex flex-wrap items-center gap-3 text-[13px]">
                      <StatusBadge
                        tone={nfsData?.observed.state === 'read' ? 'ok' : 'warn'}
                        label={nfsData?.observed.state === 'read' ? t('states.verified') : nfsData?.observed.reason ?? t('states.hostGated')}
                      />
                      <span className="text-text-2">
                        {bi(locale, 'Foreign exports:', 'تصديرات خارجية:')} {formatCount(nfsData?.observed.foreignExports.length ?? 0, locale)}
                      </span>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={nfsData?.config.shares ?? []}
                    columns={nfsColumns}
                    getRowId={(r) => r.id ?? r.path}
                    getRowLabel={(r) => r.path}
                    searchable={false}
                    emptyTitle={bi(locale, 'No NFS shares configured', 'لا توجد مشاركات NFS مهيأة')}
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
        title={bi(locale, 'Create file share link', 'إنشاء رابط مشاركة ملف')}
        description={bi(locale, 'The secret download URL is shown once upon creation.', 'يُعرض رابط التحميل السري مرة واحدة فقط عند الإنشاء.')}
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
          <Field label={bi(locale, 'Absolute file path', 'مسار الملف الكامل')} required>
            {({ id }) => <Input id={id} technicalLtr value={filePath} onChange={(e) => setFilePath(e.target.value)} placeholder="/home/account/archive.tar.gz" />}
          </Field>
          <Field label={bi(locale, 'Expires in (hours)', 'صلاحية الرابط (ساعات)')} required>
            {({ id }) => <Input id={id} type="number" min={1} max={168} technicalLtr value={expiresHours} onChange={(e) => setExpiresHours(e.target.value)} />}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={nfsDrawerOpen}
        onOpenChange={setNfsDrawerOpen}
        title={bi(locale, 'Add NFS export', 'إضافة تصدير NFS')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setNfsDrawerOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleAddNfsShare()}>{t('common.save')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Directory path', 'مسار المجلد')} required>
            {({ id }) => <Input id={id} technicalLtr value={nfsPath} onChange={(e) => setNfsPath(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Client IP or CIDR', 'عنوان IP أو CIDR للعميل')} required>
            {({ id }) => <Input id={id} technicalLtr value={nfsHost} onChange={(e) => setNfsHost(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Permission', 'الصلاحية')}>
            {({ id }) => (
              <Select
                id={id}
                value={nfsPermission}
                onValueChange={(v) => setNfsPermission(v as 'ro' | 'rw')}
                options={[
                  { value: 'ro', label: bi(locale, 'Read-only (ro)', 'قراءة فقط (ro)') },
                  { value: 'rw', label: bi(locale, 'Read/write (rw)', 'قراءة وكتابة (rw)') },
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
        title={bi(locale, 'Share link created', 'تم إنشاء رابط المشاركة')}
        description={bi(locale, 'Copy this link now. It cannot be retrieved again after closing.', 'انسخ هذا الرابط الآن؛ لا يمكن استرجاعه بعد إغلاق النافذة.')}
        footer={
          <Button variant="primary" onClick={() => setCreatedSharePath(null)}>{t('common.close')}</Button>
        }
      >
        {createdSharePath && (
          <div className="rounded-control bg-subtle border border-line p-3 flex items-center justify-between gap-2">
            <code dir="ltr" className="text-[12px] font-mono break-all text-text">{createdSharePath}</code>
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<Copy className="size-4" />}
              onClick={() => {
                void navigator.clipboard?.writeText(createdSharePath)
                pushToast({ title: bi(locale, 'Copied to clipboard', 'تم النسخ إلى الحافظة'), tone: 'ok' })
              }}
            >
              {bi(locale, 'Copy', 'نسخ')}
            </Button>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={Boolean(revokeTarget)}
        onOpenChange={(open) => {
          if (!open) setRevokeTarget(null)
        }}
        title={bi(locale, 'Revoke share link', 'إلغاء رابط المشاركة')}
        description={bi(locale, 'Immediately invalidates the download token.', 'سيؤدي هذا إلى إبطال رمز التحميل فوراً.')}
        targetLabel={revokeTarget?.file}
        destructive
        confirmLabel={bi(locale, 'Revoke', 'إلغاء')}
        onConfirm={async () => {
          if (!revokeTarget) return
          await apiDelete(`/api/server/file-sharing/links/${revokeTarget.id}`)
          pushToast({ title: bi(locale, 'Link revoked', 'تم إلغاء الرابط'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
