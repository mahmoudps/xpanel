import { KeyRound, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  ActionMenu,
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
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

type DestinationKind = 's3' | 'sftp' | 'rsync' | 'backblaze' | 'ftp' | 'local'

interface CredentialProfile {
  readonly ref: string
  readonly label: string
  readonly kinds: readonly string[]
  readonly revision: string
  readonly publicKey: string | null
}

interface BackupDestinationRow {
  readonly id: string
  readonly name: string
  readonly kind: DestinationKind
  readonly endpoint: string
  readonly bucket: string | null
  readonly region: string | null
  readonly pathPrefix: string
  readonly username: string | null
  readonly retentionDays: number
  readonly enabled: boolean
  readonly credentialRef: string | null
  readonly state: 'active' | 'verified' | 'unverified' | 'unavailable'
  readonly effectiveActive: boolean
  readonly createdAt: string
}

interface DestinationLifecycleResponse {
  readonly revision: string
  readonly destinations: readonly BackupDestinationRow[]
  readonly capabilities: {
    readonly canTest: boolean
    readonly profiles: readonly CredentialProfile[]
  }
}

interface RetentionRow {
  readonly name: string
  readonly username: string
  readonly createdAt: string
  readonly bytes: number
  readonly action: 'keep' | 'delete'
  readonly reason: string
}

interface RetentionPreviewResponse {
  readonly destinationId: string
  readonly retentionDays: number
  readonly planDigest: string
  readonly rows: readonly RetentionRow[]
}

const DEST_KINDS: readonly DestinationKind[] = ['s3', 'sftp', 'rsync', 'backblaze', 'ftp', 'local']

function stateTone(state: BackupDestinationRow['state']): 'ok' | 'warn' | 'info' | 'neutral' {
  if (state === 'active') return 'ok'
  if (state === 'verified') return 'info'
  if (state === 'unverified') return 'warn'
  return 'neutral'
}

export default function BackupDestinationsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<DestinationLifecycleResponse | null>(null)
  const [credentials, setCredentials] = useState<readonly CredentialProfile[]>([])

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editing, setEditing] = useState<BackupDestinationRow | null>(null)
  const [name, setName] = useState('')
  const [kind, setKind] = useState<DestinationKind>('s3')
  const [endpoint, setEndpoint] = useState('https://s3.us-east-1.amazonaws.com')
  const [bucket, setBucket] = useState('')
  const [region, setRegion] = useState('us-east-1')
  const [pathPrefix, setPathPrefix] = useState('/backups/daily')
  const [username, setUsername] = useState('')
  const [retentionDays, setRetentionDays] = useState('30')
  const [credentialRef, setCredentialRef] = useState('')
  const [submitting, setSubmitting] = useState(false)

  const [keyDialogOpen, setKeyDialogOpen] = useState(false)
  const [keyRef, setKeyRef] = useState('')
  const [keyLabel, setKeyLabel] = useState('')
  const [createdKey, setCreatedKey] = useState<CredentialProfile | null>(null)

  const [deleteTarget, setDeleteTarget] = useState<BackupDestinationRow | null>(null)
  const [retentionDialog, setRetentionDialog] = useState<{
    dest: BackupDestinationRow
    preview: RetentionPreviewResponse | null
    space: { freeBytes: number; totalBytes: number } | null
  } | null>(null)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const lifecycle = await apiGet<DestinationLifecycleResponse>('/api/backups/workspace/destination-lifecycle')
      setData(lifecycle)
      try {
        const creds = await apiGet<{ profiles: readonly CredentialProfile[] }>('/api/backups/workspace/credentials')
        setCredentials(creds.profiles)
      } catch {
        setCredentials(lifecycle.capabilities.profiles)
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

  const openCreate = () => {
    setEditing(null)
    setName('')
    setKind('s3')
    setEndpoint('https://s3.us-east-1.amazonaws.com')
    setBucket('')
    setRegion('us-east-1')
    setPathPrefix('/backups/daily')
    setUsername('')
    setRetentionDays('30')
    setCredentialRef('')
    setDrawerOpen(true)
  }

  const openEdit = (row: BackupDestinationRow) => {
    setEditing(row)
    setName(row.name)
    setKind(row.kind)
    setEndpoint(row.endpoint)
    setBucket(row.bucket ?? '')
    setRegion(row.region ?? '')
    setPathPrefix(row.pathPrefix)
    setUsername(row.username ?? '')
    setRetentionDays(String(row.retentionDays))
    setCredentialRef(row.credentialRef ?? '')
    setDrawerOpen(true)
  }

  const handleSaveDestination = async () => {
    if (!data) return
    setSubmitting(true)
    try {
      const payload = {
        expectedRevision: data.revision,
        name: name.trim(),
        kind,
        endpoint: endpoint.trim(),
        bucket: bucket.trim() || null,
        region: region.trim() || null,
        pathPrefix: pathPrefix.trim(),
        username: username.trim() || null,
        retentionDays: Number(retentionDays) || 30,
        credentialRef: credentialRef.trim() || null,
      }
      if (editing) {
        await apiPatch(`/api/backups/workspace/destinations/${editing.id}`, payload)
      } else {
        await apiPost('/api/backups/workspace/destinations', payload)
      }
      setDrawerOpen(false)
      pushToast({
        title: editing
          ? bi(locale, 'Destination updated', 'تم تحديث الوجهة')
          : bi(locale, 'Destination created', 'تم إنشاء الوجهة'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const runLifecycleAction = async (row: BackupDestinationRow, action: 'test' | 'activate' | 'revoke') => {
    if (!data) return
    try {
      const res = await apiPost<{ outcome?: string; error?: string; verificationRequired?: boolean }>(
        `/api/backups/workspace/destinations/${row.id}/${action}`,
        { expectedRevision: data.revision },
      )
      pushToast({
        title: `${row.name}: ${res.outcome ?? action}`,
        description: res.error,
        tone: res.verificationRequired || res.outcome === 'failed' ? 'warn' : 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: row.name, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const openRetention = async (row: BackupDestinationRow) => {
    try {
      const [preview, spaceReply] = await Promise.all([
        apiGet<RetentionPreviewResponse>(`/api/backups/workspace/destinations/${row.id}/retention`),
        apiGet<{ space: { freeBytes: number; totalBytes: number } | null }>(`/api/backups/workspace/destinations/${row.id}/space`).catch(() => ({ space: null })),
      ])
      setRetentionDialog({ dest: row, preview, space: spaceReply.space })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: row.name, description: info.message, tone: 'bad' })
    }
  }

  const handleApplyRetention = async () => {
    if (!data || !retentionDialog?.preview) return
    const res = await apiPost<{ deleted: readonly string[]; outcome: string }>(
      `/api/backups/workspace/destinations/${retentionDialog.dest.id}/retention`,
      {
        expectedRevision: data.revision,
        expectedPlanDigest: retentionDialog.preview.planDigest,
      },
    )
    pushToast({
      title: bi(locale, 'Retention applied', 'تم تطبيق سياسة الاحتفاظ'),
      description: bi(locale, `${formatCount(res.deleted.length, locale)} deleted (${res.outcome})`, `تم حذف ${formatCount(res.deleted.length, locale)} (${res.outcome})`),
      tone: res.outcome === 'verified' ? 'ok' : 'warn',
    })
    setRetentionDialog(null)
    await loadAll()
  }

  const handleCreateSftpKey = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ profile: CredentialProfile }>('/api/backups/workspace/credentials', {
        ref: keyRef.trim(),
        label: keyLabel.trim(),
      })
      setCreatedKey(res.profile)
      setKeyRef('')
      setKeyLabel('')
      pushToast({ title: bi(locale, 'SFTP credential created', 'تم إنشاء بيانات اعتماد SFTP'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const columns = useMemo<DataTableColumn<BackupDestinationRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Destination', 'الوجهة'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-semibold text-text">{row.name}</div>
          <div className="text-[12px] text-muted font-mono">
            <Bdi>{row.endpoint}</Bdi>
          </div>
        </div>
      ),
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'kind',
      header: bi(locale, 'Protocol', 'البروتوكول'),
      cell: row => <StatusBadge tone="info" label={row.kind.toUpperCase()} />,
      sortValue: row => row.kind,
      mobileRole: 'secondary',
    },
    {
      id: 'retention',
      header: bi(locale, 'Retention', 'الاحتفاظ'),
      cell: row => <span className="tabular-nums">{formatCount(row.retentionDays, locale)} d</span>,
      sortValue: row => row.retentionDays,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={stateTone(row.state)} label={row.state} />,
      sortValue: row => row.state,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <ActionMenu
          items={[
            {
              id: 'test',
              label: bi(locale, 'Test connection', 'اختبار الاتصال'),
              icon: <ShieldCheck className="size-4" />,
              onSelect: () => {
                void runLifecycleAction(row, 'test')
              },
            },
            {
              id: 'activate',
              label: row.enabled ? bi(locale, 'Revoke active', 'إلغاء التفعيل') : bi(locale, 'Activate', 'تفعيل'),
              onSelect: () => {
                void runLifecycleAction(row, row.enabled ? 'revoke' : 'activate')
              },
            },
            {
              id: 'retention',
              label: bi(locale, 'Retention & space', 'الاحتفاظ والمساحة'),
              onSelect: () => {
                void openRetention(row)
              },
            },
            {
              id: 'edit',
              label: t('common.edit'),
              onSelect: () => openEdit(row),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteTarget(row),
            },
          ]}
        />
      ),
    },
  ], [locale, t, data])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Add destination', 'إضافة وجهة'),
          icon: <Plus className="size-4" />,
          disabled: loading || !data,
          onClick: openCreate,
        }}
        secondaryActions={[
          {
            id: 'sftp-key',
            label: bi(locale, 'SFTP credentials', 'بيانات اعتماد SFTP'),
            icon: <KeyRound className="size-4" />,
            onSelect: () => setKeyDialogOpen(true),
          },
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
        <DataTable
          rows={data?.destinations ?? []}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchMatcher={(row, q) =>
            row.name.toLowerCase().includes(q)
            || row.kind.toLowerCase().includes(q)
            || row.endpoint.toLowerCase().includes(q)
          }
          emptyTitle={bi(locale, 'No backup destinations', 'لا توجد وجهات نسخ احتياطي')}
          emptyDescription={bi(locale, 'Add an S3, SFTP, rsync, Backblaze, FTP, or local destination.', 'أضف وجهة S3 أو SFTP أو rsync أو Backblaze أو FTP أو محلية.')}
          emptyAction={
            <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={openCreate}>
              {bi(locale, 'Add destination', 'إضافة وجهة')}
            </Button>
          }
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        title={editing ? bi(locale, 'Edit backup destination', 'تعديل وجهة النسخ') : bi(locale, 'Add backup destination', 'إضافة وجهة نسخ')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)} disabled={submitting}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleSaveDestination()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Name', 'الاسم')} required>
            {({ id }) => <Input id={id} value={name} onChange={(e) => setName(e.target.value)} />}
          </Field>

          <Field label={bi(locale, 'Protocol', 'البروتوكول')} required>
            {({ id }) => (
              <Select
                id={id}
                value={kind}
                onValueChange={(val) => {
                  const next = val as DestinationKind
                  setKind(next)
                  if (next === 'local') setEndpoint('/var/backups/xpanel')
                  else if (next === 'sftp') setEndpoint('sftp://backup.example.com:22')
                  else if (next === 's3') setEndpoint('https://s3.us-east-1.amazonaws.com')
                }}
                options={DEST_KINDS.map(k => ({ value: k, label: k.toUpperCase() }))}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Endpoint or local path', 'نقطة النهاية أو المسار المحلي')} required>
            {({ id }) => <Input id={id} technicalLtr value={endpoint} onChange={(e) => setEndpoint(e.target.value)} />}
          </Field>

          <Field label={bi(locale, 'Path prefix', 'بادئة المسار')} required>
            {({ id }) => <Input id={id} technicalLtr value={pathPrefix} onChange={(e) => setPathPrefix(e.target.value)} />}
          </Field>

          {(kind === 's3' || kind === 'backblaze') && (
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={bi(locale, 'Bucket', 'الحاوية (Bucket)')}>
                {({ id }) => <Input id={id} technicalLtr value={bucket} onChange={(e) => setBucket(e.target.value)} />}
              </Field>
              <Field label={bi(locale, 'Region', 'المنطقة (Region)')}>
                {({ id }) => <Input id={id} technicalLtr value={region} onChange={(e) => setRegion(e.target.value)} />}
              </Field>
            </div>
          )}

          {kind !== 'local' && (
            <Field label={bi(locale, 'Username', 'اسم المستخدم')}>
              {({ id }) => <Input id={id} technicalLtr value={username} onChange={(e) => setUsername(e.target.value)} />}
            </Field>
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Retention days', 'أيام الاحتفاظ')} required>
              {({ id }) => (
                <Input id={id} type="number" min={1} max={3650} technicalLtr value={retentionDays} onChange={(e) => setRetentionDays(e.target.value)} />
              )}
            </Field>
            <Field label={bi(locale, 'Credential reference', 'مرجع الاعتماد')}>
              {({ id }) => (
                <Input
                  id={id}
                  technicalLtr
                  value={credentialRef}
                  onChange={(e) => setCredentialRef(e.target.value)}
                  placeholder={credentials[0]?.ref ?? 'cred-ref'}
                />
              )}
            </Field>
          </div>
        </div>
      </Drawer>

      <Dialog
        open={keyDialogOpen}
        onOpenChange={setKeyDialogOpen}
        title={bi(locale, 'Backup SFTP credential profiles', 'ملفات اعتماد SFTP للنسخ الاحتياطي')}
        description={bi(locale, 'Private keys remain confined to the host agent; copy the Ed25519 public key to the remote target.', 'تبقى المفاتيح الخاصة على الخادم؛ انسخ المفتاح العام Ed25519 إلى الوجهة البعيدة.')}
      >
        <div className="space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <Field label={bi(locale, 'Profile reference', 'معرّف الملف')}>
              {({ id }) => <Input id={id} technicalLtr value={keyRef} onChange={(e) => setKeyRef(e.target.value)} placeholder="sftp-primary" />}
            </Field>
            <Field label={bi(locale, 'Label', 'التسمية')}>
              {({ id }) => <Input id={id} value={keyLabel} onChange={(e) => setKeyLabel(e.target.value)} placeholder="Primary offsite" />}
            </Field>
          </div>
          <Button variant="primary" loading={submitting} disabled={!keyRef.trim() || !keyLabel.trim()} onClick={() => void handleCreateSftpKey()}>
            {bi(locale, 'Generate SFTP keypair', 'إنشاء زوج مفاتيح SFTP')}
          </Button>

          {createdKey?.publicKey && (
            <div className="rounded-control bg-subtle border border-line p-3 space-y-1">
              <p className="m-0 text-[12px] font-semibold text-text">{createdKey.label}</p>
              <code dir="ltr" className="block text-[12px] font-mono break-all text-text-2">
                {createdKey.publicKey}
              </code>
            </div>
          )}

          {credentials.length > 0 && (
            <Card flush>
              <CardHeader title={bi(locale, 'Available profiles', 'الملفات المتاحة')} className="px-4 pt-4" />
              <CardBody className="px-4 pb-4 space-y-2">
                {credentials.map(prof => (
                  <div key={prof.ref} className="rounded-control border border-line p-3 space-y-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-mono text-[13px] font-semibold text-text">
                        <Bdi>{prof.ref}</Bdi>
                      </span>
                      <StatusBadge tone="info" label={prof.kinds.join(', ')} />
                    </div>
                    {prof.publicKey && (
                      <code dir="ltr" className="block text-[12px] font-mono break-all text-muted">
                        {prof.publicKey}
                      </code>
                    )}
                  </div>
                ))}
              </CardBody>
            </Card>
          )}
        </div>
      </Dialog>

      <Dialog
        open={Boolean(retentionDialog)}
        onOpenChange={(open) => {
          if (!open) setRetentionDialog(null)
        }}
        title={retentionDialog ? `${retentionDialog.dest.name} — ${bi(locale, 'Retention & Space', 'الاحتفاظ والمساحة')}` : ''}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRetentionDialog(null)}>{t('common.close')}</Button>
            {retentionDialog?.preview && retentionDialog.preview.rows.some(r => r.action === 'delete') && (
              <Button variant="danger" onClick={() => void handleApplyRetention()}>
                {bi(locale, 'Prune expired archives', 'تنظيف الأرشيفات المنتهية')}
              </Button>
            )}
          </>
        }
      >
        {retentionDialog && (
          <div className="space-y-4">
            {retentionDialog.space && (
              <div className="rounded-control bg-subtle border border-line p-3 flex items-center justify-between gap-2 text-[13px]">
                <span className="text-text-2">{bi(locale, 'Remote free space', 'المساحة الحرة البعيدة')}</span>
                <span className="font-semibold tabular-nums">
                  {formatBytes(retentionDialog.space.freeBytes, locale)} / {formatBytes(retentionDialog.space.totalBytes, locale)}
                </span>
              </div>
            )}
            <div className="max-h-72 overflow-y-auto space-y-2">
              {(retentionDialog.preview?.rows ?? []).length === 0 ? (
                <p className="m-0 text-[13px] text-muted">{bi(locale, 'No remote archives listed.', 'لا توجد أرشيفات بعيدة.')}</p>
              ) : (
                retentionDialog.preview?.rows.map(item => (
                  <div key={item.name} className="rounded-control border border-line p-3 flex items-center justify-between gap-3">
                    <div className="min-w-0">
                      <div className="font-mono text-[13px] text-text truncate">
                        <Bdi>{item.name}</Bdi>
                      </div>
                      <div className="text-[12px] text-muted" data-ds-ts="true">
                        <Bdi>{formatTimestamp(item.createdAt, locale)}</Bdi> · {formatBytes(item.bytes, locale)}
                      </div>
                    </div>
                    <StatusBadge tone={item.action === 'delete' ? 'bad' : 'ok'} label={`${item.action} (${item.reason})`} />
                  </div>
                ))
              )}
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Delete backup destination', 'حذف وجهة النسخ الاحتياطي')}
        description={bi(locale, 'Type the destination name to confirm removal.', 'اكتب اسم الوجهة لتأكيد الحذف.')}
        targetLabel={deleteTarget?.name}
        requireTypedTarget
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !data) return
          await apiDelete(`/api/backups/workspace/destinations/${deleteTarget.id}`, {
            expectedRevision: data.revision,
          })
          pushToast({ title: bi(locale, 'Destination deleted', 'تم حذف الوجهة'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
