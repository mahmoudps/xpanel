import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Combobox,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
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
import { formatBytes } from '../../../lib/formatters.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface AccountRef {
  readonly username: string
  readonly primaryDomain: string
}

interface ArchiveRef {
  readonly file: string
  readonly bytes: number
  readonly integrity: 'unverified' | 'rejected'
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
  const [jobProgress, setJobProgress] = useState<{ status: 'running' | 'succeeded' | 'failed' | 'warning'; message: string } | null>(null)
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
    setJobProgress(null)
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
    setJobProgress(null)
    await inspection.inspect(async signal => {
      const inv = await apiPost<InventoryResponse>(
        `/api/backups/components/${encodeURIComponent(selectedUser)}/inventory`,
        { file: selectedArchive }, { signal },
      )
      if (!inspected(inv.archive, selectedArchive) || !Array.isArray(inv.components?.mail?.mailboxes)
        || !Array.isArray(inv.components?.databases?.databases) || !Array.isArray(inv.components?.dns?.zones)) {
        throw new Error(bi(locale, 'Incomplete archive inventory.', 'فهرس الأرشيف غير مكتمل.'))
      }
      return inv
    }, err => {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: bi(locale, 'Archive inspection failed', 'فشل فحص الأرشيف'), description: info.message, tone: 'bad' })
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
        ? bi(locale, `${formatCount(prev.counts.batch, locale)} messages in this batch`, `عدد الرسائل في هذه الدفعة ${formatCount(prev.counts.batch, locale)}`)
        : prev.counts?.batch === 0
          ? bi(locale, 'All messages are present. Clear the mailbox selection.', 'كل الرسائل موجودة. ألغِ تحديد صناديق البريد.')
          : prev.quota?.fits === false
            ? bi(locale, 'Not enough disk quota.', 'المساحة المخصصة للحساب لا تكفي.')
            : t('wizard.preflightWarning'),
    }
  }, [selectedUser, selectedArchive, inventory, selectedMailboxes, publish, locale, t])

  const handleRestore = async () => {
    if (submitting || !inventory || !canRestore || (selectedMailboxes.length && !preview)) return
    setRestoring(true)
    setJobProgress(null)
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
        ? bi(locale, `${formatCount(remaining, locale)} messages remain. Review the next mail batch.`, `تبقّى ${formatCount(remaining, locale)} من الرسائل. راجع دفعة البريد التالية.`)
        : bi(locale, 'The selected components were restored.', 'تمت استعادة المكوّنات المحددة.')
      setJobProgress({ status: remaining ? 'warning' : 'succeeded', message })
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
        ? bi(locale, 'Mail batch restored. Check databases and DNS before continuing.', 'تمت استعادة دفعة البريد. تحقق من قواعد البيانات ومناطق DNS قبل المتابعة.')
        : review ? t('states.unknownOutcomeBody') : info.message
      setJobProgress({ status: review ? 'warning' : 'failed', message })
      pushToast({ title: message, tone: review ? 'warn' : 'bad' })
      clearSelection()
      inspection.clear()
    } finally {
      setRestoring(false)
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'source',
      title: bi(locale, 'Select account & archive', 'اختيار الحساب والأرشيف'),
      description: bi(locale, 'Choose an active hosting account and inspect a retained backup archive.', 'اختر حساب استضافة نشطاً وافحص أرشيف نسخ احتياطي محفوظ.'),
      blockedReason: inventory || submitting ? undefined
        : bi(locale, 'Inspect the archive before continuing.', 'افحص الأرشيف قبل المتابعة.'),
      content: (
        <div className="ds-form">
          <Field label={t('auth.usernameLabel')} required>
            {({ id }) => (
              <Combobox
                id={id}
                value={selectedUser}
                onChange={setSelectedUser}
                disabled={submitting}
                options={accounts.map(a => ({ value: a.username, label: a.username, description: a.primaryDomain }))}
                placeholder={bi(locale, 'Select account', 'اختر حساباً')}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Backup archive', 'أرشيف النسخ الاحتياطي')} required>
            {({ id }) => (
              <Select
                id={id}
                value={selectedArchive}
                onValueChange={setSelectedArchive}
                disabled={submitting || archives.length === 0}
                placeholder={bi(locale, 'No archives found for account', 'لا توجد أرشيفات لهذا الحساب')}
                options={archives.map(a => ({
                  value: a.file,
                  label: `${a.file} (${formatBytes(a.bytes, locale)})`,
                }))}
              />
            )}
          </Field>

          <div className="flex flex-wrap items-center gap-3">
            <Button
              variant="secondary"
              loading={submitting}
              disabled={!selectedUser || !selectedArchive}
              onClick={() => void loadInventory()}
            >
              {bi(locale, 'Inspect archive contents', 'فحص محتويات الأرشيف')}
            </Button>
            {inventory && (
              <StatusBadge tone={inventory.archive.integrity === 'verified' ? 'ok' : 'info'}
                label={inventory.archive.integrity === 'verified'
                  ? bi(locale, 'Integrity verified', 'تم التحقق من السلامة')
                  : bi(locale, 'Inventory read. Integrity unverified.', 'تمت قراءة الفهرس. لم تُؤكَّد سلامة الأرشيف.')} />
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'components',
      title: bi(locale, 'Select components', 'اختيار المكونات'),
      description: bi(locale, 'Choose mailboxes, databases, and DNS zones to restore.', 'اختر صناديق البريد وقواعد البيانات ومناطق DNS للاستعادة.'),
      blockedReason: inventory && hasSelection ? undefined
        : bi(locale, 'Select at least one component.', 'حدّد مكوّنًا واحدًا على الأقل.'),
      content: !inventory ? (
        <ErrorState
          message={bi(locale, 'Inspect the archive in Step 1 before choosing components.', 'افحص الأرشيف في الخطوة الأولى قبل اختيار المكونات.')}
          onRetry={loadInventory}
        />
      ) : (
        <div className="space-y-4">
          <div className="space-y-2">
            <h3 className="text-[15px] font-semibold text-text">
              {bi(locale, 'Mailboxes', 'صناديق البريد')} ({formatCount(inventory.components.mail.mailboxes.length, locale)})
            </h3>
            {inventory.components.mail.mailboxes.map(box => (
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
                description={`${formatCount(box.messages, locale)} · ${formatBytes(box.bytes, locale)} (${box.current === 'exists' ? bi(locale, 'Present', 'موجود') : bi(locale, 'Create the mailbox first', 'أنشئ صندوق البريد أولًا')})`}
              />
            ))}
          </div>

          <div className="space-y-2 border-t border-line pt-4">
            <h3 className="text-[15px] font-semibold text-text">
              {bi(locale, 'Databases', 'قواعد البيانات')} ({formatCount(inventory.components.databases.databases.length, locale)})
            </h3>
            {inventory.components.databases.databases.map(db => (
              <Switch
                key={db.name}
                checked={selectedDbs.includes(db.name)}
                disabled={db.current !== 'present'}
                onCheckedChange={(checked) =>
                  setSelectedDbs(prev => (checked ? [...prev, db.name] : prev.filter(n => n !== db.name)))
                }
                label={db.name}
                description={db.current === 'present' ? formatBytes(db.bytes, locale) : bi(locale, 'Create the database first', 'أنشئ قاعدة البيانات أولًا')}
              />
            ))}
          </div>

          <div className="space-y-2 border-t border-line pt-4">
            <h3 className="text-[15px] font-semibold text-text">
              {bi(locale, 'DNS zones', 'مناطق DNS')} ({formatCount(inventory.components.dns.zones.length, locale)})
            </h3>
            {inventory.components.dns.state === 'unavailable' && (
              <p className="text-[13px] text-muted">
                {bi(
                  locale,
                  'Zones in an archive are a reference copy; zones come back with the account’s saved settings.',
                  'المناطق في الأرشيف نسخة مرجعية فقط؛ تُستعاد المناطق مع إعدادات الحساب المحفوظة.',
                )}
              </p>
            )}
            {inventory.components.dns.zones.map(zone => (
              <Switch
                key={zone.name}
                checked={selectedZones.includes(zone.name)}
                disabled={inventory.components.dns.state !== 'available' || zone.current !== 'exists'}
                onCheckedChange={(checked) =>
                  setSelectedZones(prev => (checked ? [...prev, zone.name] : prev.filter(n => n !== zone.name)))
                }
                label={zone.name}
                description={zone.current === 'exists' ? formatBytes(zone.bytes, locale) : bi(locale, 'Create the zone first', 'أنشئ المنطقة أولًا')}
              />
            ))}
          </div>
        </div>
      ),
    },
    {
      id: 'confirm',
      title: bi(locale, 'Review & restore', 'المراجعة والاستعادة'),
      description: bi(locale, 'Confirm the component restore plan before applying.', 'أكّد خطة استعادة المكونات قبل التنفيذ.'),
      content: (
        <div className="space-y-3 text-[14px] text-text-2">
          <p>
            {bi(locale, 'Target account:', 'الحساب المستهدف:')}{' '}
            <strong className="font-mono text-text"><Bdi>{selectedUser}</Bdi></strong>
          </p>
          <p>
            {bi(locale, 'Archive:', 'الأرشيف:')}{' '}
            <strong className="font-mono text-text"><Bdi>{selectedArchive}</Bdi></strong>
          </p>
          {selectedDbs.length + selectedZones.length > 0 && (
            <p className="text-warn">{bi(locale,
              'The selected databases and DNS zones will receive archived data. Check their names before continuing.',
              'ستُستعاد البيانات المؤرشفة إلى قواعد البيانات ومناطق DNS المحددة. راجع الأسماء قبل المتابعة.',
            )}</p>
          )}
          {[
            { title: bi(locale, 'Mailboxes', 'صناديق البريد'), names: selectedMailboxes },
            { title: bi(locale, 'Databases', 'قواعد البيانات'), names: selectedDbs },
            { title: bi(locale, 'DNS zones', 'مناطق DNS'), names: selectedZones },
          ].map(group => group.names.length > 0 && (
            <div key={group.title}>
              <h3 className="text-[14px] font-semibold text-text">{group.title}</h3>
              <ul className="mt-2 grid grid-cols-1 sm:grid-cols-2 gap-2">
                {group.names.map(name => <li key={name}><Bdi>{name}</Bdi></li>)}
              </ul>
            </div>
          ))}
          {!canRestore && selectedMailboxes.length > 0 && (
            <Button onClick={refresh} disabled={submitting}>{bi(locale, 'Refresh preview', 'تحديث المعاينة')}</Button>
          )}
          {preview && (
            <p>
              {bi(locale, 'Mail preview:', 'معاينة البريد:')}{' '}
              <span className="tabular-nums">
                {formatCount(preview.counts.batch, locale)} / {formatCount(preview.counts.messages, locale)}
              </span>
            </p>
          )}
        </div>
      ),
    },
  ], [locale, t, accounts, selectedUser, archives, selectedArchive, submitting, inventory, selectedMailboxes, selectedDbs, selectedZones, preview, refresh, canRestore, hasSelection])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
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
                  bi(locale, `Mailboxes selected: ${formatCount(selectedMailboxes.length, locale)}`, `صناديق البريد المختارة: ${formatCount(selectedMailboxes.length, locale)}`),
                  bi(locale, `Databases selected: ${formatCount(selectedDbs.length, locale)}`, `قواعد البيانات المختارة: ${formatCount(selectedDbs.length, locale)}`),
                  bi(locale, `DNS zones selected: ${formatCount(selectedZones.length, locale)}`, `مناطق DNS المختارة: ${formatCount(selectedZones.length, locale)}`),
                ]
              : []
          }
          summaryItems={[
            { label: t('auth.usernameLabel'), value: selectedUser ? <Bdi>{selectedUser}</Bdi> : '—' },
            { label: bi(locale, 'Archive', 'الأرشيف'), value: selectedArchive ? <Bdi>{selectedArchive}</Bdi> : '—' },
            { label: bi(locale, 'SHA-256', 'SHA-256'), value: inventory ? <Bdi>{inventory.archive.sha256.slice(0, 16)}</Bdi> : '—' },
          ]}
          jobProgress={jobProgress}
          submitting={submitting}
          submitLabel={bi(locale, 'Restore account components', 'استعادة مكونات الحساب')}
          onSubmit={handleRestore}
        />
      )}
    </div>
  )
}
