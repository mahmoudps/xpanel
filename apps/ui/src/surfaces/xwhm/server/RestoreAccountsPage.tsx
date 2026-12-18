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
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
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
  readonly archive: { readonly file: string; readonly sha256: string; readonly bytes: number; readonly integrity: string }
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
      readonly zones: readonly { readonly name: string; readonly bytes: number }[]
    }
  }
}

interface PreviewResponse {
  readonly revision: string
  readonly counts: {
    readonly messages: number
    readonly present: number
    readonly batch: number
    readonly remaining: number
    readonly refused: number
  }
  readonly quota: { readonly fits: boolean }
  readonly writer: 'available' | 'unavailable'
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
  const selectedArchive = archiveChoice || archives[0]?.file || ''
  const [inventory, setInventory] = useState<InventoryResponse | null>(null)
  const [selectedMailboxes, setSelectedMailboxes] = useState<readonly string[]>([])
  const [selectedDbs, setSelectedDbs] = useState<readonly string[]>([])
  const [selectedZones, setSelectedZones] = useState<readonly string[]>([])
  const [preview, setPreview] = useState<PreviewResponse | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [jobProgress, setJobProgress] = useState<{ status: 'running' | 'succeeded' | 'failed'; message: string; percent?: number } | null>(null)

  const setSelectedUser = (username: string) => {
    setUserChoice(username)
    setSelectedArchive('')
    setInventory(null)
    setPreview(null)
  }

  const archivesError = archivesResource.error
  useEffect(() => {
    if (!archivesError || !selectedUser) return
    const info = extractErrorInfo(archivesError, locale)
    pushToast({ title: selectedUser, description: info.message, tone: 'warn' })
    // Toast once per failed read, not on every render.
  }, [archivesError])

  const loadInventory = async () => {
    if (!selectedUser || !selectedArchive) return
    setSubmitting(true)
    try {
      const inv = await apiPost<InventoryResponse>(
        `/api/backups/components/${encodeURIComponent(selectedUser)}/inventory`,
        { file: selectedArchive },
      )
      setInventory(inv)
      setSelectedMailboxes(inv.components.mail.mailboxes.map(m => m.address))
      setSelectedDbs(inv.components.databases.databases.map(d => d.name))
      setSelectedZones(inv.components.dns.state === 'available' ? inv.components.dns.zones.map(z => z.name) : [])
      setPreview(null)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: bi(locale, 'Archive inspection failed', 'فشل فحص الأرشيف'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const runPreflight = useCallback(async () => {
    if (!selectedUser || !selectedArchive) {
      return { ok: false, message: bi(locale, 'Select an account and archive', 'اختر حساباً وأرشيفاً') }
    }
    if (!inventory) {
      return { ok: true, message: bi(locale, 'Ready to inspect archive', 'جاهز لفحص الأرشيف') }
    }
    if (selectedMailboxes.length > 0) {
      const prev = await apiPost<PreviewResponse>(
        `/api/backups/components/${encodeURIComponent(selectedUser)}/preview`,
        { file: selectedArchive, mailboxes: selectedMailboxes },
      )
      setPreview(prev)
      return {
        ok: prev.quota.fits && prev.writer === 'available',
        message: prev.writer === 'available'
          ? bi(locale, `${formatCount(prev.counts.batch, locale)} messages queued`, `${formatCount(prev.counts.batch, locale)} رسالة جاهزة`)
          : bi(locale, 'Host mail writer unavailable', 'كاتب البريد على الخادم غير متاح'),
      }
    }
    return { ok: true, message: t('wizard.preflightPassed') }
  }, [selectedUser, selectedArchive, inventory, selectedMailboxes, locale, t])

  const handleRestore = async () => {
    if (!selectedUser || !selectedArchive || !inventory) return
    setSubmitting(true)
    setJobProgress({ status: 'running', message: bi(locale, 'Restoring selected components...', 'جارٍ استعادة المكونات المحددة...'), percent: 35 })
    try {
      if (selectedMailboxes.length > 0 && preview) {
        await apiPost(`/api/backups/components/${encodeURIComponent(selectedUser)}/restore`, {
          file: selectedArchive,
          mailboxes: selectedMailboxes,
          expectedRevision: preview.revision,
        })
      }
      if (selectedDbs.length > 0 || selectedZones.length > 0) {
        await apiPost(`/api/backups/components/${encodeURIComponent(selectedUser)}/parts`, {
          file: selectedArchive,
          expectedArchiveSha256: inventory.archive.sha256,
          databases: selectedDbs,
          zones: selectedZones,
        })
      }
      setJobProgress({ status: 'succeeded', message: bi(locale, 'Restore completed', 'اكتملت الاستعادة'), percent: 100 })
      pushToast({ title: bi(locale, 'Account restore submitted', 'تم إرسال طلب استعادة الحساب'), tone: 'ok' })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setJobProgress({ status: 'failed', message: info.message })
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'source',
      title: bi(locale, 'Select account & archive', 'اختيار الحساب والأرشيف'),
      description: bi(locale, 'Choose an active hosting account and inspect a retained backup archive.', 'اختر حساب استضافة نشطاً وافحص أرشيف نسخ احتياطي محفوظ.'),
      validate: () => Boolean(selectedUser && selectedArchive),
      content: (
        <div className="ds-form">
          <Field label={t('auth.usernameLabel')} required>
            {({ id }) => (
              <Combobox
                id={id}
                value={selectedUser}
                onChange={setSelectedUser}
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
                disabled={archives.length === 0}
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
              <StatusBadge tone="ok" label={bi(locale, 'Integrity verified', 'تم التحقق من السلامة')} />
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'components',
      title: bi(locale, 'Select components', 'اختيار المكونات'),
      description: bi(locale, 'Choose mailboxes, databases, and DNS zones to restore.', 'اختر صناديق البريد وقواعد البيانات ومناطق DNS للاستعادة.'),
      content: !inventory ? (
        <ErrorState
          message={bi(locale, 'Inspect the archive in Step 1 before choosing components.', 'افحص الأرشيف في الخطوة الأولى قبل اختيار المكونات.')}
          onRetry={() => void loadInventory()}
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
                checked={selectedMailboxes.includes(box.address)}
                onCheckedChange={(checked) =>
                  setSelectedMailboxes(prev =>
                    checked ? [...prev, box.address] : prev.filter(a => a !== box.address),
                  )
                }
                label={box.address}
                description={`${formatCount(box.messages, locale)} · ${formatBytes(box.bytes, locale)} (${box.current})`}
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
                onCheckedChange={(checked) =>
                  setSelectedDbs(prev => (checked ? [...prev, db.name] : prev.filter(n => n !== db.name)))
                }
                label={db.name}
                description={`${formatBytes(db.bytes, locale)} (${db.current})`}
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
                disabled={inventory.components.dns.state !== 'available'}
                onCheckedChange={(checked) =>
                  setSelectedZones(prev => (checked ? [...prev, zone.name] : prev.filter(n => n !== zone.name)))
                }
                label={zone.name}
                description={formatBytes(zone.bytes, locale)}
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
      validate: () => Boolean(inventory && (selectedMailboxes.length > 0 || selectedDbs.length > 0 || selectedZones.length > 0)),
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
  ], [locale, t, accounts, selectedUser, archives, selectedArchive, submitting, inventory, selectedMailboxes, selectedDbs, selectedZones, preview])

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

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAccounts()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <Wizard
          steps={steps}
          preflightKey={`${selectedUser}:${selectedArchive}:${selectedMailboxes.length}:${Boolean(inventory)}`}
          onPreflight={runPreflight}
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
