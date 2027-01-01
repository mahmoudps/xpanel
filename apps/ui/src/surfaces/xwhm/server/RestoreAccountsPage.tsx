import { Download, FileInput, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Combobox,
  CutNotice,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  ScrollRegion,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  Wizard,
  useToast,
  type WizardStep,
} from '../../../components/index.ts'
import { useWizardReview } from '../../../components/Wizard.tsx'
import {
  componentsReady, inspected, mailReady, partsVerified, restoreVerified, useArchiveInspection,
  type InspectedArchive, type MailPreview, type PartsReply, type PartsResult, type RestoreResult,
} from './restore-review.ts'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { isJobStarted, useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import {
  RECOVERY_KEY_PATH,
  encryptedArchive,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type RecoveryKeyState,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

interface AccountRef {
  readonly username: string
  readonly primaryDomain: string
}

interface ArchiveRef {
  readonly file: string
  readonly bytes: number
  readonly integrity: 'unverified' | 'rejected'
}

/** The archives of an account that was deleted for good. */
interface RemovedBackups {
  readonly folder: string
  readonly username: string
  readonly removedAt: string
  readonly archives: number
  readonly bytes: number
}

interface InventoryResponse {
  readonly archive: InspectedArchive
  readonly components: {
    readonly files: { readonly state: string; readonly files: number; readonly bytes: number }
    readonly mail: {
      readonly state: string
      readonly truncated: boolean
      readonly mailboxes: readonly { readonly address: string; readonly messages: number; readonly bytes: number; readonly current: string }[]
    }
    readonly databases: {
      readonly state: string
      readonly databases: readonly { readonly name: string; readonly bytes: number; readonly current: string }[]
    }
    readonly dns: {
      readonly state: 'available' | 'unavailable' | 'not-in-archive'
      readonly reason: string
      readonly zones: readonly { readonly name: string; readonly bytes: number; readonly current: string }[]
    }
  }
}

interface ChoicesProps<T> {
  readonly title: string
  readonly notice?: ReactNode
  readonly items: readonly T[]
  readonly nameOf: (item: T) => string
  readonly children: (item: T) => ReactNode
}

/** One kind of component with its switches. A long list has its own search and scrolls, so the next kind stays in sight. */
function Choices<T>({ title, notice, items, nameOf, children }: ChoicesProps<T>) {
  const { locale } = useI18n()
  const [query, setQuery] = useState('')
  const wanted = query.trim().toLowerCase()
  const found = items.filter(item => nameOf(item).toLowerCase().includes(wanted))
  return (
    <section className="space-y-4 border-t border-line pt-4 first:border-t-0 first:pt-0">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-[15px] font-semibold text-text">{title} ({formatCount(items.length, locale)})</h3>
        {notice}
      </div>
      <ScrollRegion label={title} count={found.length} query={query} onQuery={setQuery}>
        <div className="grid grid-cols-1 gap-x-8 gap-y-2 @min-[32rem]/wizard:grid-cols-2 @min-[84rem]/wizard:grid-cols-3">
          {found.map(children)}
        </div>
      </ScrollRegion>
    </section>
  )
}

export default function RestoreAccountsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAccounts } = useLiveResource((signal) =>
    apiGet<{ accounts: readonly AccountRef[] }>('/api/backups/files', { signal }),
  )
  const accounts = useMemo(() => data?.accounts ?? [], [data])
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const [userChoice, setUserChoice] = useState('')
  const selectedUser = userChoice || accounts[0]?.username || ''

  const archivesResource = useLiveResource(
    async (signal) => {
      if (!selectedUser) return null
      const res = await apiGet<{ archives: readonly ArchiveRef[] }>(
        `/api/backups/files/${encodeURIComponent(selectedUser)}`,
        { signal },
      )
      return { user: selectedUser, archives: res.archives }
    },
    { deps: [selectedUser] },
  )
  // A new account's first read is still running while the previous account's list is held.
  const archives = useMemo(
    () => (archivesResource.data?.user === selectedUser ? archivesResource.data.archives : []),
    [archivesResource.data, selectedUser],
  )
  const keyResource = useLiveResource(signal => apiGet<RecoveryKeyState>(RECOVERY_KEY_PATH, { signal }))
  const keySaved = Boolean(keyResource.data?.savedAt)
  const openJob = useJobRun()
  const [openPath, setOpenPath] = useState<string | null>(null)
  const removedResource = useLiveResource((signal) =>
    apiGet<{ removed: readonly RemovedBackups[] }>('/api/backups/workspace/removed', { signal }),
  )
  const removed = removedResource.data?.removed.filter(r => r.username === selectedUser) ?? []
  const [giving, setGiving] = useState('')
  const [archiveChoice, setSelectedArchive] = useState('')
  const selectedArchive = archiveChoice ? archives.find(a => a.file === archiveChoice)?.file ?? '' : archives[0]?.file ?? ''
  const inspection = useArchiveInspection<InventoryResponse>(selectedUser, selectedArchive)
  const inventory = inspection.data
  const [selectedMailboxes, setSelectedMailboxes] = useState<readonly string[]>([])
  const [selectedDbs, setSelectedDbs] = useState<readonly string[]>([])
  const [selectedZones, setSelectedZones] = useState<readonly string[]>([])
  const { review: preview, publish, preflightKey, refresh } = useWizardReview<MailPreview>(
    selectedUser, selectedArchive, inventory?.archive.sha256, selectedMailboxes,
  )
  const [restoring, setRestoring] = useState(false)
  const restoreJob = useJobRun()
  const submitting = restoring || inspection.pending
  const hasSelection = selectedMailboxes.length + selectedDbs.length + selectedZones.length > 0
  const canRestore = componentsReady(inventory?.archive, selectedArchive, preview, selectedMailboxes, selectedDbs, selectedZones)

  const setSelectedUser = (username: string) => {
    setUserChoice(username)
    setSelectedArchive('')
  }

  const clearSelection = () => {
    setSelectedMailboxes([])
    setSelectedDbs([])
    setSelectedZones([])
  }
  useEffect(() => {
    clearSelection()
    restoreJob.clear()
  }, [selectedUser, selectedArchive])

  const archivesError = archivesResource.error
  useEffect(() => {
    if (!archivesError || !selectedUser) return
    const info = extractErrorInfo(archivesError, locale)
    pushToast({ title: selectedUser, description: info.message, tone: 'warn' })
    // Toast once per failed read, not on every render.
  }, [archivesError])

  const loadInventory = async () => {
    if (!selectedUser || !selectedArchive || submitting) return
    clearSelection()
    await inspection.inspect(async signal => {
      const inv = await apiPost<InventoryResponse>(
        `/api/backups/components/${encodeURIComponent(selectedUser)}/inventory`,
        { file: selectedArchive }, { signal },
      )
      if (!inspected(inv.archive, selectedArchive) || !Array.isArray(inv.components?.mail?.mailboxes)
        || !Array.isArray(inv.components?.databases?.databases) || !Array.isArray(inv.components?.dns?.zones)) {
        throw new Error(translate(locale, 'xwhmServer.restoreAccounts.incompleteArchiveInventory'))
      }
      return inv
    }, err => {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.restoreAccounts.archiveInspectionFailed'), description: info.message, tone: 'bad' })
    })
  }

  const runPreflight = useCallback(async (signal: AbortSignal) => {
    if (!inventory || !selectedMailboxes.length) return { ok: false, message: t('wizard.preflightWarning') }
    const prev = await apiPost<MailPreview>(
      `/api/backups/components/${encodeURIComponent(selectedUser)}/preview`,
      { file: selectedArchive, mailboxes: selectedMailboxes }, { signal },
    )
    const ready = mailReady(prev, inventory.archive, selectedMailboxes)
    if (ready) publish(signal, prev)
    return {
      ok: ready,
      message: ready
        ? translate(locale, 'xwhmServer.restoreAccounts.batchMessagesBatch', { batch: formatCount(prev.counts.batch, locale) })
        : prev.counts?.batch === 0
          ? translate(locale, 'xwhmServer.restoreAccounts.allMessagesPresentClearMailbox')
          : prev.quota?.fits === false
            ? translate(locale, 'xwhmServer.common.notEnoughDiskQuota')
            : t('wizard.preflightWarning'),
    }
  }, [selectedUser, selectedArchive, inventory, selectedMailboxes, publish, locale, t])

  const handleRestore = async () => {
    if (submitting || !inventory || !canRestore || (selectedMailboxes.length && !preview)) return
    setRestoring(true)
    const path = `/api/backups/components/${encodeURIComponent(selectedUser)}`
    let mailRestored = false
    try {
      if (selectedMailboxes.length && preview) {
        const result = await restoreJob.follow<RestoreResult>(apiPost<JobStarted>(`${path}/restore`, {
          file: selectedArchive, mailboxes: selectedMailboxes, expectedRevision: preview.revision,
        }))
        if (!restoreVerified(result, preview)) throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
        mailRestored = true
      }
      if (selectedDbs.length || selectedZones.length) {
        const reply = await apiPost<PartsReply>(`${path}/parts`, {
          file: selectedArchive, expectedArchiveSha256: inventory.archive.sha256, databases: selectedDbs, zones: selectedZones,
        })
        // Zones are restored at once; the databases load as a job.
        const loaded = isJobStarted(reply) ? await restoreJob.follow<PartsResult>(Promise.resolve(reply)) : null
        const parts: PartsResult = {
          file: loaded?.file ?? reply.file ?? '',
          restored: { databases: loaded?.restored.databases ?? reply.restored.databases ?? [], zones: reply.restored.zones },
        }
        if (!partsVerified(parts, selectedArchive, selectedDbs, selectedZones)) {
          throw new ApiError(200, t('states.unknownOutcomeBody'), { verificationRequired: true })
        }
      }
      const remaining = mailRestored && preview ? preview.counts.remaining : 0
      const message = remaining
        ? translate(locale, 'xwhmServer.restoreAccounts.remainingMessagesRemainReviewNext', { remaining: formatCount(remaining, locale) })
        : translate(locale, 'xwhmServer.restoreAccounts.selectedComponentsRestored')
      pushToast({ title: message, tone: remaining ? 'warn' : 'ok' })
      // Never replay a database or DNS restore when reviewing another mail batch.
      setSelectedDbs([])
      setSelectedZones([])
      if (remaining) refresh()
      else setSelectedMailboxes([])
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      const review = mailRestored || info.unknownOutcome || (err instanceof ApiError && err.stateChanged)
      const message = mailRestored
        ? translate(locale, 'xwhmServer.restoreAccounts.mailBatchRestoredCheckDatabases')
        : review ? t('states.unknownOutcomeBody') : info.message
      pushToast({ title: message, tone: review ? 'warn' : 'bad' })
      clearSelection()
      inspection.clear()
    } finally {
      setRestoring(false)
    }
  }

  const giveArchives = async (folder: string) => {
    setGiving(folder)
    try {
      await apiPost<RemovedBackups>('/api/backups/workspace/removed', { folder })
      pushToast({ title: translate(locale, 'xwhmServer.restoreAccounts.archivesGiven'), tone: 'ok' })
      removedResource.reload()
      archivesResource.reload()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.restoreAccounts.archivesNotGiven'), description: info.message, tone: 'bad' })
    } finally {
      setGiving('')
    }
  }

  const openArchive = async (path: string) => {
    setOpenPath(null)
    try {
      await openJob.follow(apiPost<JobStarted>('/api/backups/archives', { path }))
      pushToast({ title: translate(locale, 'xwhmServer.restoreAccounts.archiveOpened'), tone: 'ok' })
      archivesResource.reload()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.restoreAccounts.archiveNotOpened'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'source',
      title: translate(locale, 'xwhmServer.restoreAccounts.selectAccountArchive'),
      description: translate(locale, 'xwhmServer.restoreAccounts.chooseActiveHostingAccountInspect'),
      blockedReason: inventory || submitting ? undefined
        : translate(locale, 'xwhmServer.restoreAccounts.inspectArchiveBeforeContinuing'),
      content: (
        <div className="ds-form">
          <div className="grid grid-cols-1 items-start gap-4 @min-[32rem]/wizard:grid-cols-2">
            <Field label={t('auth.usernameLabel')} required>
              {({ id }) => (
                <Combobox
                  id={id}
                  value={selectedUser}
                  onChange={setSelectedUser}
                  disabled={submitting}
                  options={accounts.map(a => ({ value: a.username, label: a.username, description: a.primaryDomain }))}
                  placeholder={translate(locale, 'xwhmServer.restoreAccounts.selectAccount')}
                />
              )}
            </Field>

            <Field label={translate(locale, 'xwhmServer.common.backupArchive')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={selectedArchive}
                  onValueChange={setSelectedArchive}
                  disabled={submitting || archives.length === 0}
                  placeholder={translate(locale, 'xwhmServer.restoreAccounts.noArchivesFoundAccount')}
                  options={archives.map(a => ({
                    value: a.file,
                    label: `${a.file} (${formatBytes(a.bytes, locale)})`,
                  }))}
                />
              )}
            </Field>
          </div>
          {removed.map(waiting => (
            <div key={waiting.folder} className="flex flex-wrap items-center gap-3 text-[13px] text-muted">
              <p className="min-w-0 flex-1 basis-64">
                {translate(locale, 'xwhmServer.restoreAccounts.removedAccountArchives', {
                  count: waiting.archives,
                  size: formatBytes(waiting.bytes, locale),
                  date: formatDateTime(waiting.removedAt, locale),
                })}
              </p>
              <Button
                variant="secondary"
                loading={giving === waiting.folder}
                disabled={submitting || giving !== ''}
                onClick={() => void giveArchives(waiting.folder)}
              >
                {translate(locale, 'xwhmServer.restoreAccounts.giveArchives')}
              </Button>
            </div>
          ))}
          <div className="flex flex-wrap items-center gap-3">
            <Button
              variant="secondary"
              loading={submitting}
              disabled={!selectedUser || !selectedArchive}
              onClick={() => void loadInventory()}
            >
              {translate(locale, 'xwhmServer.restoreAccounts.inspectArchiveContents')}
            </Button>
            {selectedArchive && (keySaved ? (
              <a className="ds-btn ds-btn--ghost" href={encryptedArchive(selectedUser, selectedArchive)} download>
                <Download className="size-4" aria-hidden="true" />
                <span>{translate(locale, 'xwhmServer.restoreAccounts.downloadEncrypted')}</span>
              </a>
            ) : keyResource.data && (
              <Link className="text-accent underline underline-offset-2" to="/whm/backups/recovery">
                {translate(locale, 'xwhmServer.restoreAccounts.downloadNeedsSheet')}
              </Link>
            ))}
            {inventory && (
              <StatusBadge tone={inventory.archive.integrity === 'verified' ? 'ok' : 'info'}
                label={inventory.archive.integrity === 'verified'
                  ? translate(locale, 'xwhmServer.restoreAccounts.integrityVerified')
                  : translate(locale, 'xwhmServer.restoreAccounts.inventoryReadIntegrityUnverified')} />
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'components',
      title: translate(locale, 'xwhmServer.restoreAccounts.selectComponents'),
      description: translate(locale, 'xwhmServer.restoreAccounts.chooseMailboxesDatabasesDnsZones'),
      blockedReason: inventory && hasSelection ? undefined
        : translate(locale, 'xwhmServer.restoreAccounts.selectLeastOneComponent'),
      content: !inventory ? (
        <ErrorState
          message={translate(locale, 'xwhmServer.restoreAccounts.inspectArchiveStep1Before')}
          onRetry={loadInventory}
        />
      ) : (
        <div className="space-y-6">
          <Choices
            title={translate(locale, 'xwhmServer.common.mailboxes')}
            notice={inventory.components.mail.truncated && <CutNotice shown={inventory.components.mail.mailboxes.length} />}
            items={inventory.components.mail.mailboxes}
            nameOf={box => box.address}
          >
            {box => (
              <Switch
                key={box.address}
                disabled={box.current !== 'exists'}
                checked={selectedMailboxes.includes(box.address)}
                onCheckedChange={(checked) =>
                  setSelectedMailboxes(prev =>
                    checked ? [...prev, box.address] : prev.filter(a => a !== box.address),
                  )
                }
                label={box.address}
                description={`${formatCount(box.messages, locale)} · ${formatBytes(box.bytes, locale)} (${box.current === 'exists' ? translate(locale, 'xwhmServer.restoreAccounts.present') : translate(locale, 'xwhmServer.restoreAccounts.createMailboxFirst')})`}
              />
            )}
          </Choices>

          <Choices
            title={translate(locale, 'xwhmServer.common.databases')}
            items={inventory.components.databases.databases}
            nameOf={db => db.name}
          >
            {db => (
              <Switch
                key={db.name}
                checked={selectedDbs.includes(db.name)}
                disabled={db.current !== 'present'}
                onCheckedChange={(checked) =>
                  setSelectedDbs(prev => (checked ? [...prev, db.name] : prev.filter(n => n !== db.name)))
                }
                label={db.name}
                description={db.current === 'present' ? formatBytes(db.bytes, locale) : translate(locale, 'xwhmServer.restoreAccounts.createDatabaseFirst')}
              />
            )}
          </Choices>

          <Choices
            title={translate(locale, 'xwhmServer.common.dnsZones')}
            notice={inventory.components.dns.state === 'unavailable' && (
              <p className="basis-full text-[13px] text-muted">
                {translate(locale, 'xwhmServer.restoreAccounts.zonesArchiveReferenceCopyZones')}
              </p>
            )}
            items={inventory.components.dns.zones}
            nameOf={zone => zone.name}
          >
            {zone => (
              <Switch
                key={zone.name}
                checked={selectedZones.includes(zone.name)}
                disabled={inventory.components.dns.state !== 'available' || zone.current !== 'exists'}
                onCheckedChange={(checked) =>
                  setSelectedZones(prev => (checked ? [...prev, zone.name] : prev.filter(n => n !== zone.name)))
                }
                label={zone.name}
                description={zone.current === 'exists' ? formatBytes(zone.bytes, locale) : translate(locale, 'xwhmServer.restoreAccounts.createZoneFirst')}
              />
            )}
          </Choices>
        </div>
      ),
    },
    {
      id: 'confirm',
      title: translate(locale, 'xwhmServer.restoreAccounts.reviewRestore'),
      description: translate(locale, 'xwhmServer.restoreAccounts.confirmComponentRestorePlanBefore'),
      content: (
        <div className="space-y-3 text-[14px] text-text-2">
          <p>
            {translate(locale, 'xwhmServer.restoreAccounts.targetAccount')}{' '}
            <strong className="font-mono text-text"><Bdi>{selectedUser}</Bdi></strong>
          </p>
          <p>
            {translate(locale, 'xwhmServer.restoreAccounts.archive')}{' '}
            <strong className="font-mono text-text"><Bdi>{selectedArchive}</Bdi></strong>
          </p>
          {selectedDbs.length + selectedZones.length > 0 && (
            <p className="text-warn">{translate(locale, 'xwhmServer.restoreAccounts.selectedDatabasesDnsZonesReceive')}</p>
          )}
          {[
            { title: translate(locale, 'xwhmServer.common.mailboxes'), names: selectedMailboxes },
            { title: translate(locale, 'xwhmServer.common.databases'), names: selectedDbs },
            { title: translate(locale, 'xwhmServer.common.dnsZones'), names: selectedZones },
          ].map(group => group.names.length > 0 && (
            <div key={group.title}>
              <h3 className="text-[14px] font-semibold text-text">{group.title}</h3>
              <ul className="mt-2 grid grid-cols-1 gap-2 @min-[32rem]/wizard:grid-cols-2">
                {group.names.map(name => <li key={name}><Bdi>{name}</Bdi></li>)}
              </ul>
            </div>
          ))}
          {!canRestore && selectedMailboxes.length > 0 && (
            <Button onClick={refresh} disabled={submitting}>{translate(locale, 'xwhmServer.common.refreshPreview')}</Button>
          )}
          {preview && (
            <p>
              {translate(locale, 'xwhmServer.restoreAccounts.mailPreview')}{' '}
              <span className="tabular-nums">
                {formatCount(preview.counts.batch, locale)} / {formatCount(preview.counts.messages, locale)}
              </span>
            </p>
          )}
        </div>
      ),
    },
  ], [locale, t, accounts, selectedUser, archives, selectedArchive, submitting, inventory, selectedMailboxes, selectedDbs, selectedZones, preview, refresh, canRestore, hasSelection, removedResource.data, giving, keySaved, keyResource.data])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'open-archive',
            label: translate(locale, 'xwhmServer.restoreAccounts.openArchive'),
            icon: <FileInput className="size-4" />,
            onSelect: () => setOpenPath(''),
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAccounts()
            },
          },
        ]}
      />
      {restoreJob.job && <JobProgress job={restoreJob.job} />}
      <RunningJobs kindPrefix="restore." except={restoreJob.job?.id} />
      {openJob.job && <JobProgress job={openJob.job} />}
      <Dialog
        open={openPath !== null}
        onOpenChange={open => setOpenPath(open ? '' : null)}
        title={translate(locale, 'xwhmServer.restoreAccounts.openArchive')}
        description={translate(locale, 'xwhmServer.restoreAccounts.openArchiveText')}
        footer={(
          <>
            <Button variant="secondary" onClick={() => setOpenPath(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" disabled={!openPath?.trim().startsWith('/')} onClick={() => void openArchive(openPath?.trim() ?? '')}>
              {translate(locale, 'xwhmServer.restoreAccounts.openArchive')}
            </Button>
          </>
        )}
      >
        <Field label={translate(locale, 'xwhmServer.restoreAccounts.archivePath')} hint={translate(locale, 'xwhmServer.restoreAccounts.archivePathHint')} required>
          {({ id, describedBy }) => (
            <Input id={id} aria-describedby={describedBy} dir="ltr" spellCheck={false} placeholder="/root/xpanel-backup-user-20261231T020000Z.tar.gz.age" value={openPath ?? ''} onChange={e => setOpenPath(e.target.value)} />
          )}
        </Field>
      </Dialog>

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAccounts()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <Wizard
          steps={steps}
          preflightKey={preflightKey}
          onPreflight={inventory && selectedMailboxes.length ? runPreflight : undefined}
          submitDisabled={!canRestore}
          dryRunPlan={
            inventory
              ? [
                  translate(locale, 'xwhmServer.restoreAccounts.mailboxesSelectedSelectedmailboxescount', { selectedMailboxesCount: formatCount(selectedMailboxes.length, locale) }),
                  translate(locale, 'xwhmServer.restoreAccounts.databasesSelectedSelecteddbscount', { selectedDbsCount: formatCount(selectedDbs.length, locale) }),
                  translate(locale, 'xwhmServer.restoreAccounts.dnsZonesSelectedSelectedzonescount', { selectedZonesCount: formatCount(selectedZones.length, locale) }),
                ]
              : []
          }
          summaryItems={[
            { label: t('auth.usernameLabel'), value: selectedUser ? <Bdi>{selectedUser}</Bdi> : '—' },
            { label: translate(locale, 'xwhmServer.common.archive'), value: selectedArchive ? <Bdi>{selectedArchive}</Bdi> : '—' },
            { label: 'SHA-256', value: inventory ? <Bdi>{inventory.archive.sha256.slice(0, 16)}…</Bdi> : '—' },
          ]}
          submitting={submitting}
          submitLabel={translate(locale, 'xwhmServer.restoreAccounts.restoreAccountComponents')}
          onSubmit={handleRestore}
        />
      )}
    </div>
  )
}
