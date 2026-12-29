import { Download, KeyRound, Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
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
  type RowAction,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { FolderPathField } from '../../xpanel/files/FolderPathField.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

type DestinationKind = 's3' | 'backblaze' | 'sftp' | 'rsync' | 'ftp' | 'local'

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

const DEST_KINDS: readonly DestinationKind[] = ['s3', 'backblaze', 'sftp', 'rsync', 'ftp', 'local']

/** What a fetch of one archive answers; `proven` says its bytes match the checksum sent with it. */
interface FetchedArchive {
  readonly proven: boolean
}

/** The built-in profile of a local destination (a separate disk of this server). */
const LOCAL_DISK_REF = 'local-disk'

/** The endpoint a new destination of each kind starts from; a local disk has none. */
const DEFAULT_ENDPOINT: Record<DestinationKind, string> = {
  s3: 'https://s3.us-east-1.amazonaws.com',
  backblaze: 'https://s3.us-west-004.backblazeb2.com',
  sftp: 'sftp://backup.example.com:22',
  rsync: 'ssh://backup.example.com:22',
  ftp: 'ftps://ftp.example.com:990',
  local: '',
}

function kindLabel(kind: DestinationKind, locale: LocaleCode): string {
  if (kind === 'local') return translate(locale, 'xwhmServer.backupDestinations.localDisk')
  if (kind === 'backblaze') return 'Backblaze B2'
  if (kind === 'rsync') return 'rsync (SSH)'
  if (kind === 'ftp') return 'FTP (TLS)'
  return kind.toUpperCase()
}

function stateTone(state: BackupDestinationRow['state']): 'ok' | 'warn' | 'info' | 'neutral' {
  if (state === 'active') return 'ok'
  if (state === 'verified') return 'info'
  if (state === 'unverified') return 'warn'
  return 'neutral'
}

export default function BackupDestinationsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data: loaded, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const lifecycle = await apiGet<DestinationLifecycleResponse>('/api/backups/workspace/destination-lifecycle', { signal })
    let credentials: readonly CredentialProfile[]
    try {
      const creds = await apiGet<{ profiles: readonly CredentialProfile[] }>('/api/backups/workspace/credentials', { signal })
      credentials = creds.profiles
    } catch {
      credentials = lifecycle.capabilities.profiles
    }
    return { lifecycle, credentials }
  })
  const data = loaded?.lifecycle ?? null
  const credentials = loaded?.credentials ?? []
  const error = loadError ? extractErrorInfo(loadError, locale) : null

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
  // The revision the drawer's fields were read at: a concurrent change makes the save fail (409).
  const [drawerRevision, setDrawerRevision] = useState('')

  const [keyDialogOpen, setKeyDialogOpen] = useState(false)
  const [keyRef, setKeyRef] = useState('')
  const [keyLabel, setKeyLabel] = useState('')
  const [createdKey, setCreatedKey] = useState<CredentialProfile | null>(null)
  const [ftpRef, setFtpRef] = useState('')
  const [ftpLabel, setFtpLabel] = useState('')
  const [ftpPassword, setFtpPassword] = useState('')
  const [s3Ref, setS3Ref] = useState('')
  const [s3Label, setS3Label] = useState('')
  const [s3KeyId, setS3KeyId] = useState('')
  const [s3Secret, setS3Secret] = useState('')

  const [deleteTarget, setDeleteTarget] = useState<BackupDestinationRow | null>(null)
  const [profileDeleteTarget, setProfileDeleteTarget] = useState<CredentialProfile | null>(null)
  const [retentionDialog, setRetentionDialog] = useState<{
    dest: BackupDestinationRow
    preview: RetentionPreviewResponse | null
    space: { freeBytes: number; totalBytes: number } | null
    revision: string
  } | null>(null)

  const fetchJob = useJobRun()

  const fetchArchive = async (dest: BackupDestinationRow, archive: string) => {
    setRetentionDialog(null)
    try {
      const res = await fetchJob.follow<FetchedArchive>(apiPost<JobStarted>(
        `/api/backups/workspace/destinations/${dest.id}/recover`,
        { archive },
      ))
      pushToast({
        title: t('xwhmServer.backupDestinations.archiveFetched'),
        description: t(res.proven ? 'xwhmServer.backupDestinations.archiveFetchedProven' : 'xwhmServer.backupDestinations.archiveFetchedUnproven'),
        tone: res.proven ? 'ok' : 'warn',
      })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.backupDestinations.fetchArchive') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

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
    setDrawerRevision(data?.revision ?? '')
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
    setDrawerRevision(data?.revision ?? '')
    setDrawerOpen(true)
  }

  const handleSaveDestination = async () => {
    if (!data) return
    setSubmitting(true)
    try {
      const payload = {
        expectedRevision: drawerRevision,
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
          ? translate(locale, 'xwhmServer.backupDestinations.destinationUpdated')
          : translate(locale, 'xwhmServer.backupDestinations.destinationCreated'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t(editing ? 'xwhmServer.backupDestinations.editBackupDestination' : 'xwhmServer.backupDestinations.addBackupDestination') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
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
        title: `${row.name}: ${stateLabel(locale, res.outcome ?? action)}`,
        description: res.error,
        tone: res.verificationRequired || res.outcome === 'failed' ? 'warn' : res.outcome === 'no-backup-yet' ? 'info' : 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: row.name, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const openRetention = async (row: BackupDestinationRow) => {
    const revision = data?.revision ?? ''
    try {
      const [preview, spaceReply] = await Promise.all([
        apiGet<RetentionPreviewResponse>(`/api/backups/workspace/destinations/${row.id}/retention`),
        apiGet<{ space: { freeBytes: number; totalBytes: number } | null }>(`/api/backups/workspace/destinations/${row.id}/space`).catch(() => ({ space: null })),
      ])
      setRetentionDialog({ dest: row, preview, space: spaceReply.space, revision })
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
        expectedRevision: retentionDialog.revision,
        expectedPlanDigest: retentionDialog.preview.planDigest,
      },
    )
    pushToast({
      title: translate(locale, 'xwhmServer.backupDestinations.retentionApplied'),
      description: translate(locale, 'xwhmServer.backupDestinations.deletedcountDeletedOutcome', { deletedCount: formatCount(res.deleted.length, locale), outcome: res.outcome }),
      tone: res.outcome === 'verified' ? 'ok' : 'warn',
    })
    setRetentionDialog(null)
    await loadAll()
  }

  const handleCreateSshKey = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ profile: CredentialProfile }>('/api/backups/workspace/credentials', {
        ref: keyRef.trim(),
        label: keyLabel.trim(),
      })
      setCreatedKey(res.profile)
      setKeyRef('')
      setKeyLabel('')
      pushToast({ title: translate(locale, 'xwhmServer.backupDestinations.sshKeyCreated'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.backupDestinations.generateSshKeyPair') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleCreateS3Key = async () => {
    setSubmitting(true)
    try {
      await apiPost<{ profile: CredentialProfile }>('/api/backups/workspace/credentials', {
        ref: s3Ref.trim(),
        label: s3Label.trim(),
        kind: 's3',
        accessKeyId: s3KeyId.trim(),
        secretAccessKey: s3Secret.trim(),
      })
      setS3Ref('')
      setS3Label('')
      setS3KeyId('')
      setS3Secret('')
      pushToast({ title: translate(locale, 'xwhmServer.backupDestinations.s3KeySaved'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.backupDestinations.saveS3Key') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleCreateFtpLogin = async () => {
    setSubmitting(true)
    try {
      await apiPost<{ profile: CredentialProfile }>('/api/backups/workspace/credentials', {
        ref: ftpRef.trim(),
        label: ftpLabel.trim(),
        kind: 'ftp',
        password: ftpPassword,
      })
      setFtpRef('')
      setFtpLabel('')
      setFtpPassword('')
      pushToast({ title: translate(locale, 'xwhmServer.backupDestinations.ftpLoginSaved'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.backupDestinations.saveFtpLogin') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const kindProfiles = credentials.filter(p => p.kinds.includes(kind))

  const columns = useMemo<DataTableColumn<BackupDestinationRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmServer.common.destination'),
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
      header: translate(locale, 'xwhmServer.backupDestinations.protocol'),
      cell: row => <StatusBadge tone="info" label={kindLabel(row.kind, locale)} />,
      sortValue: row => row.kind,
      mobileRole: 'secondary',
    },
    {
      id: 'retention',
      header: translate(locale, 'xwhmServer.backupDestinations.retention'),
      cell: row => <span className="tabular-nums">{translate(locale, 'xwhmServer.backupDestinations.keptDays', { days: row.retentionDays })}</span>,
      sortValue: row => row.retentionDays,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={stateTone(row.state)} label={stateLabel(locale, row.state)} />,
      sortValue: row => row.state,
    },
  ], [locale, t])

  const rowActions: readonly RowAction<BackupDestinationRow>[] = [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          items={[
            {
              id: 'test',
              label: translate(locale, 'xwhmServer.backupDestinations.testConnection'),
              icon: <ShieldCheck className="size-4" />,
              onSelect: () => {
                void runLifecycleAction(row, 'test')
              },
            },
            {
              id: 'activate',
              label: row.enabled ? translate(locale, 'xwhmServer.backupDestinations.revokeActive') : translate(locale, 'xwhmServer.backupDestinations.activate'),
              onSelect: () => {
                void runLifecycleAction(row, row.enabled ? 'revoke' : 'activate')
              },
            },
            {
              id: 'retention',
              label: translate(locale, 'xwhmServer.backupDestinations.retentionSpace'),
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
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.backupDestinations.addDestination'),
          icon: <Plus className="size-4" />,
          disabled: loading || !data,
          onClick: openCreate,
        }}
        secondaryActions={[
          {
            id: 'credential-profiles',
            label: translate(locale, 'xwhmServer.backupDestinations.credentialProfiles'),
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

      {fetchJob.job && <JobProgress job={fetchJob.job} />}
      <RunningJobs kindPrefix="backup.fetch" except={fetchJob.job?.id} />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <Skeleton heightClass="h-64" />
      ) : (
        <DataTable
          rows={data?.destinations ?? []}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchMatcher={(row, q) =>
            row.name.toLowerCase().includes(q)
            || row.kind.toLowerCase().includes(q)
            || row.endpoint.toLowerCase().includes(q)
          }
          emptyTitle={translate(locale, 'xwhmServer.backupDestinations.noBackupDestinations')}
          emptyDescription={t('xwhmServer.backupDestinations.emptyDescription')}
          emptyAction={
            <Button variant="primary" leadingIcon={<Plus className="size-4" />} onClick={openCreate}>
              {translate(locale, 'xwhmServer.backupDestinations.addDestination')}
            </Button>
          }
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        title={editing ? translate(locale, 'xwhmServer.backupDestinations.editBackupDestination') : translate(locale, 'xwhmServer.backupDestinations.addBackupDestination')}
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
          <Field label={translate(locale, 'xwhmServer.common.name')} required>
            {({ id }) => <Input id={id} value={name} onChange={(e) => setName(e.target.value)} />}
          </Field>

          <Field label={translate(locale, 'xwhmServer.backupDestinations.protocol')} required>
            {({ id }) => (
              <Select
                id={id}
                value={kind}
                onValueChange={(val) => {
                  const next = val as DestinationKind
                  setKind(next)
                  setEndpoint(DEFAULT_ENDPOINT[next])
                  if (next === 'local') {
                    setPathPrefix('/mnt/backup')
                    setUsername('')
                  }
                  setCredentialRef(next === 'local' ? LOCAL_DISK_REF : '')
                }}
                options={DEST_KINDS.map(k => ({ value: k, label: kindLabel(k, locale) }))}
              />
            )}
          </Field>

          {kind !== 'local' && (
            <Field
              label={t('xwhmServer.backupDestinations.endpointLabel')}
              hint={kind === 'ftp'
                ? translate(locale, 'xwhmServer.backupDestinations.ftpsUsesImplicitTlsFtp')
                : undefined}
              required
            >
              {({ id, describedBy }) => <Input id={id} technicalLtr value={endpoint} aria-describedby={describedBy} onChange={(e) => setEndpoint(e.target.value)} />}
            </Field>
          )}

          {kind === 'local' ? (
            <FolderPathField
              label={translate(locale, 'xwhmServer.backupDestinations.folderSeparateDisk')}
              hint={translate(locale, 'xwhmServer.backupDestinations.existingAbsoluteFolderOwnedRoot')}
              value={pathPrefix}
              onChange={setPathPrefix}
              server
              required
            />
          ) : (
            <Field label={translate(locale, 'xwhmServer.backupDestinations.pathPrefix')} required>
              {({ id, describedBy }) => <Input id={id} technicalLtr value={pathPrefix} aria-describedby={describedBy} onChange={(e) => setPathPrefix(e.target.value)} />}
            </Field>
          )}

          {(kind === 's3' || kind === 'backblaze') && (
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmServer.backupDestinations.bucket')}>
                {({ id }) => <Input id={id} technicalLtr value={bucket} onChange={(e) => setBucket(e.target.value)} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.backupDestinations.region')}>
                {({ id }) => <Input id={id} technicalLtr value={region} onChange={(e) => setRegion(e.target.value)} />}
              </Field>
            </div>
          )}

          {kind !== 'local' && kind !== 's3' && kind !== 'backblaze' && (
            <Field label={translate(locale, 'xwhmServer.backupDestinations.username')} required>
              {({ id }) => <Input id={id} technicalLtr value={username} onChange={(e) => setUsername(e.target.value)} />}
            </Field>
          )}

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmServer.backupDestinations.retentionDays')} required>
              {({ id }) => (
                <Input id={id} type="number" min={1} max={3650} technicalLtr value={retentionDays} onChange={(e) => setRetentionDays(e.target.value)} />
              )}
            </Field>
            <Field
              label={translate(locale, 'xwhmServer.backupDestinations.credentialProfile')}
              hint={kindProfiles.length === 0
                ? translate(locale, 'xwhmServer.backupDestinations.noProfileFitsKindYet')
                : undefined}
              required
            >
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  value={credentialRef}
                  onValueChange={setCredentialRef}
                  ariaDescribedBy={describedBy}
                  disabled={kind === 'local'}
                  placeholder={translate(locale, 'xwhmServer.backupDestinations.chooseProfile')}
                  options={kindProfiles.map(p => ({ value: p.ref, label: `${p.label} (${p.ref})` }))}
                />
              )}
            </Field>
          </div>
        </div>
      </Drawer>

      <Dialog
        open={keyDialogOpen}
        onOpenChange={setKeyDialogOpen}
        title={translate(locale, 'xwhmServer.backupDestinations.backupCredentialProfiles')}
        description={translate(locale, 'xwhmServer.backupDestinations.secretsStayServerNeverShown')}
      >
        <div className="space-y-6">
          <section className="space-y-4" aria-labelledby="backup-ssh-key-heading">
            <h3 id="backup-ssh-key-heading" className="text-[14px] font-semibold text-text">
              {translate(locale, 'xwhmServer.backupDestinations.sshKeySftpRsync')}
            </h3>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmServer.backupDestinations.profileReference')}>
                {({ id }) => <Input id={id} technicalLtr value={keyRef} onChange={(e) => setKeyRef(e.target.value)} placeholder="sftp-primary" />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.common.label')}>
                {({ id }) => <Input id={id} value={keyLabel} onChange={(e) => setKeyLabel(e.target.value)} placeholder={translate(locale, 'xwhmServer.backupDestinations.primaryOffsite')} />}
              </Field>
            </div>
            <Button variant="primary" loading={submitting} disabled={!keyRef.trim() || !keyLabel.trim()} onClick={() => void handleCreateSshKey()}>
              {translate(locale, 'xwhmServer.backupDestinations.generateSshKeyPair')}
            </Button>

            {createdKey?.publicKey && (
              <div className="rounded-control bg-subtle border border-line p-3 space-y-1">
                <p className="text-[12px] font-semibold text-text">{createdKey.label}</p>
                <code dir="ltr" className="block text-[12px] font-mono wrap-anywhere text-text-2">
                  {createdKey.publicKey}
                </code>
              </div>
            )}
          </section>

          <section className="space-y-4" aria-labelledby="backup-ftp-login-heading">
            <h3 id="backup-ftp-login-heading" className="text-[14px] font-semibold text-text">
              {translate(locale, 'xwhmServer.backupDestinations.ftpLoginOverTlsOnly')}
            </h3>
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
              <Field label={translate(locale, 'xwhmServer.backupDestinations.profileReference')}>
                {({ id }) => <Input id={id} technicalLtr value={ftpRef} onChange={(e) => setFtpRef(e.target.value)} placeholder="ftp-offsite" />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.common.label')}>
                {({ id }) => <Input id={id} value={ftpLabel} onChange={(e) => setFtpLabel(e.target.value)} placeholder={translate(locale, 'xwhmServer.backupDestinations.offsiteFtp')} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.common.password')}>
                {({ id }) => <Input id={id} type="password" autoComplete="new-password" technicalLtr value={ftpPassword} onChange={(e) => setFtpPassword(e.target.value)} />}
              </Field>
            </div>
            <Button variant="primary" loading={submitting} disabled={!ftpRef.trim() || !ftpLabel.trim() || !ftpPassword} onClick={() => void handleCreateFtpLogin()}>
              {translate(locale, 'xwhmServer.backupDestinations.saveFtpLogin')}
            </Button>
          </section>

          <section className="space-y-4" aria-labelledby="backup-s3-key-heading">
            <h3 id="backup-s3-key-heading" className="text-[14px] font-semibold text-text">
              {translate(locale, 'xwhmServer.backupDestinations.s3KeyPair')}
            </h3>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmServer.backupDestinations.profileReference')}>
                {({ id }) => <Input id={id} technicalLtr value={s3Ref} onChange={(e) => setS3Ref(e.target.value)} placeholder="s3-offsite" />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.common.label')}>
                {({ id }) => <Input id={id} value={s3Label} onChange={(e) => setS3Label(e.target.value)} placeholder={translate(locale, 'xwhmServer.backupDestinations.offsiteS3')} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.backupDestinations.accessKeyId')}>
                {({ id }) => <Input id={id} autoComplete="off" technicalLtr value={s3KeyId} onChange={(e) => setS3KeyId(e.target.value)} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.backupDestinations.secretAccessKey')}>
                {({ id }) => <Input id={id} type="password" autoComplete="new-password" technicalLtr value={s3Secret} onChange={(e) => setS3Secret(e.target.value)} />}
              </Field>
            </div>
            <Button variant="primary" loading={submitting} disabled={!s3Ref.trim() || !s3Label.trim() || !s3KeyId.trim() || !s3Secret.trim()} onClick={() => void handleCreateS3Key()}>
              {translate(locale, 'xwhmServer.backupDestinations.saveS3Key')}
            </Button>
          </section>

          {credentials.length > 0 && (
            <Card flush>
              <CardHeader title={translate(locale, 'xwhmServer.backupDestinations.availableProfiles')} className="px-4 pt-4" />
              <CardBody className="px-4 pb-4 space-y-2">
                {credentials.map(prof => (
                  <div key={prof.ref} className="rounded-control border border-line p-3 space-y-1">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-mono text-[13px] font-semibold text-text">
                        <Bdi>{prof.ref}</Bdi>
                      </span>
                      <div className="flex items-center gap-2">
                        <StatusBadge tone="info" label={prof.kinds.join(', ')} />
                        {prof.ref !== 'local-disk' && (
                          <Button
                            variant="ghost"
                            size="sm"
                            aria-label={translate(locale, 'xwhmServer.backupDestinations.deleteProfileRef', { ref: prof.ref })}
                            onClick={() => {
                              setKeyDialogOpen(false)
                              setProfileDeleteTarget(prof)
                            }}
                          >
                            <Trash2 className="size-4" aria-hidden="true" />
                          </Button>
                        )}
                      </div>
                    </div>
                    {prof.publicKey && (
                      <code dir="ltr" className="block text-[12px] font-mono wrap-anywhere text-muted">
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
        title={retentionDialog ? `${retentionDialog.dest.name} — ${translate(locale, 'xwhmServer.backupDestinations.retentionSpaceTitle')}` : ''}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRetentionDialog(null)}>{t('common.close')}</Button>
            {retentionDialog?.preview && retentionDialog.preview.rows.some(r => r.action === 'delete') && (
              <Button variant="danger" onClick={() => void handleApplyRetention()}>
                {translate(locale, 'xwhmServer.backupDestinations.pruneExpiredArchives')}
              </Button>
            )}
          </>
        }
      >
        {retentionDialog && (
          <div className="space-y-4">
            {retentionDialog.space && (
              <div className="rounded-control bg-subtle border border-line p-3 flex items-center justify-between gap-2 text-[13px]">
                <span className="text-text-2">{translate(locale, 'xwhmServer.backupDestinations.remoteFreeSpace')}</span>
                <span className="font-semibold tabular-nums">
                  <Bdi>{`${formatBytes(retentionDialog.space.freeBytes, locale)} / ${formatBytes(retentionDialog.space.totalBytes, locale)}`}</Bdi>
                </span>
              </div>
            )}
            <div className="space-y-2 sm:max-h-72 sm:overflow-y-auto">
              {(retentionDialog.preview?.rows ?? []).length === 0 ? (
                <p className="text-[13px] text-muted">{translate(locale, 'xwhmServer.backupDestinations.noRemoteArchivesListed')}</p>
              ) : (
                retentionDialog.preview?.rows.map(item => (
                  <div key={item.name} className="rounded-control border border-line p-3 flex flex-wrap items-center gap-3">
                    <div className="min-w-0 grow basis-60">
                      <div className="font-mono text-[13px] text-text wrap-anywhere">
                        <Bdi>{item.name}</Bdi>
                      </div>
                      <div className="text-[12px] text-muted" data-ds-ts="true">
                        <Bdi>{formatTimestamp(item.createdAt, locale)}</Bdi> · {formatBytes(item.bytes, locale)}
                      </div>
                    </div>
                    <StatusBadge tone={item.action === 'delete' ? 'bad' : 'ok'} label={`${stateLabel(locale, item.action)} · ${stateLabel(locale, item.reason)}`} />
                    <Button
                      variant="secondary"
                      leadingIcon={<Download className="size-4" />}
                      aria-label={`${t('xwhmServer.backupDestinations.fetchArchive')}: ${item.name}`}
                      onClick={() => void fetchArchive(retentionDialog.dest, item.name)}
                    >
                      {t('xwhmServer.backupDestinations.fetchArchive')}
                    </Button>
                  </div>
                ))
              )}
            </div>
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xwhmServer.backupDestinations.deleteBackupDestination')}
        description={translate(locale, 'xwhmServer.backupDestinations.newBackupsNoLongerSent')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !data) return
          await apiDelete(`/api/backups/workspace/destinations/${deleteTarget.id}`, {
            expectedRevision: data.revision,
          })
          pushToast({ title: translate(locale, 'xwhmServer.backupDestinations.destinationDeleted'), tone: 'ok' })
          await loadAll()
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(profileDeleteTarget)}
        onOpenChange={(open) => {
          if (!open) setProfileDeleteTarget(null)
        }}
        title={translate(locale, 'xwhmServer.backupDestinations.deleteCredentialProfile')}
        description={translate(locale, 'xwhmServer.backupDestinations.profileSecretRemovedServerSsh')}
        targetLabel={profileDeleteTarget?.ref ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!profileDeleteTarget) return
          await apiDelete(`/api/backups/workspace/credentials/${encodeURIComponent(profileDeleteTarget.ref)}`, {})
          pushToast({ title: translate(locale, 'xwhmServer.backupDestinations.credentialProfileDeleted'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
