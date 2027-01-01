import { Download, FileKey2, KeyRound, RefreshCw, SearchCheck } from 'lucide-react'
import { useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  CodeBlock,
  ConfirmDialog,
  DataTable,
  Dialog,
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
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import { isFinished, useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  Fact,
  RECOVERY_KEY_PATH,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type RecoveryKeyState,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

interface Sheet {
  readonly key: string
  readonly checkCode: string
  readonly fingerprint: string
  readonly resticVersion: string
}

interface Counts {
  readonly accounts: number
  readonly domains: number
  readonly databases: number
  readonly mailAndFtpUsers: number
  readonly zones: number
}

interface RestoreRow {
  readonly state: 'waiting' | 'whole' | 'partial' | 'no_archive' | 'failed'
  readonly error: string | null
  readonly files: number
  readonly filesMissing: number
  readonly databases: number
  readonly databasesMissing: readonly string[]
  readonly messages: number
  readonly messagesMissing: number
}

interface Note {
  readonly code: string
  readonly account?: string
  readonly from?: string
  readonly to?: string
  readonly version?: string
}

interface ServerRestore {
  readonly plan: {
    readonly destinationId: string
    readonly destination: string
    readonly madeAt: string | null
    readonly release: string | null
    readonly accounts: readonly { readonly username: string; readonly archive: string | null; readonly bytes: number }[]
    readonly counts: Counts
    readonly php: readonly string[]
    /** Accounts whose archive is stored without encryption at a destination elsewhere. */
    readonly unproven: readonly string[]
    readonly address: readonly [string, string] | null
    readonly bytes: number
    readonly freeBytes: number | null
    readonly problems: readonly string[]
  }
  readonly startedAt: string | null
  readonly finishedAt: string | null
  readonly notes: readonly Note[]
  readonly accounts: Readonly<Record<string, RestoreRow>>
  readonly counts: Counts | null
  readonly digest: string
  readonly canContinue: boolean
}

type PlannedRow = ServerRestore['plan']['accounts'][number] & { readonly row: RestoreRow | undefined }

const RESTORE_PATH = '/api/server/host-tools/server-restore'

const text = (locale: LocaleCode, key: string, values?: Record<string, string | number>) =>
  translate(locale, `xwhmServer.recovery.${key}`, values)

const PROBLEMS: Readonly<Record<string, string>> = {
  server_files_missing: 'problemServerFiles',
  accounts_here: 'problemAccountsHere',
  room: 'problemRoom',
  postgresql_missing: 'problemPostgresql',
}

const ROW_STATES = {
  waiting: ['neutral', 'rowWaiting'],
  whole: ['ok', 'rowWhole'],
  partial: ['warn', 'rowPartial'],
  no_archive: ['warn', 'rowNoArchive'],
  failed: ['bad', 'rowFailed'],
} as const

const NOTES: Readonly<Record<string, string>> = {
  apply: 'noteApply',
  schedule_off: 'noteScheduleOff',
  address: 'noteAddress',
  php: 'notePhp',
}

function sheetText(locale: LocaleCode, sheet: Sheet, server: string): string {
  return [
    text(locale, 'sheetFileTitle', { server }),
    '',
    `${text(locale, 'recoveryKey')}:`,
    sheet.key,
    '',
    `${text(locale, 'checkCode')}: ${sheet.checkCode}`,
    `${text(locale, 'fingerprint')}: ${sheet.fingerprint}`,
    `restic ${sheet.resticVersion}`,
    '',
    text(locale, 'sheetFileUse'),
    '',
  ].join('\n')
}

/** The recovery sheet that opens the encrypted backups, and the return of a whole lost server. */
export default function RecoveryPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload } = useLiveResource(async signal => {
    const [key, restore, lifecycle] = await Promise.all([
      apiGet<RecoveryKeyState>(RECOVERY_KEY_PATH, { signal }),
      apiGet<{ restore: ServerRestore | null }>(RESTORE_PATH, { signal }),
      apiGet<{ destinations: readonly { id: string; name: string; state: string }[] }>('/api/backups/workspace/destination-lifecycle', { signal }),
    ])
    return { key, restore: restore.restore, destinations: lifecycle.destinations.filter(d => d.state === 'active' || d.state === 'verified') }
  })
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const run = useJobRun()
  const running = run.job !== null && !isFinished(run.job.status)

  const [busy, setBusy] = useState(false)
  const [sheet, setSheet] = useState<Sheet | null>(null)
  const [code, setCode] = useState('')
  const [importing, setImporting] = useState(false)
  const [importedKey, setImportedKey] = useState('')
  const [destination, setDestination] = useState('')
  const [confirming, setConfirming] = useState(false)

  const fail = (title: string, err: unknown) => {
    const info = extractErrorInfo(err, locale)
    pushToast({ title, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
  }

  const act = async (title: string, work: () => Promise<void>) => {
    setBusy(true)
    try {
      await work()
    } catch (err) {
      fail(title, err)
    } finally {
      setBusy(false)
      await reload()
    }
  }

  const showSheet = () => act(text(locale, 'sheetNotShown'), async () => {
    setCode('')
    setSheet(await apiPost<Sheet>(`${RECOVERY_KEY_PATH}/sheet`, {}))
  })

  const confirmSheet = () => act(text(locale, 'sheetNotConfirmed'), async () => {
    await apiPost(`${RECOVERY_KEY_PATH}/confirm`, { checkCode: code.trim() })
    setSheet(null)
    pushToast({ title: text(locale, 'sheetConfirmed'), tone: 'ok' })
  })

  const importKey = () => act(text(locale, 'keyNotImported'), async () => {
    await apiPost(`${RECOVERY_KEY_PATH}/import`, { recoveryKey: importedKey.trim() })
    setImporting(false)
    setImportedKey('')
    pushToast({ title: text(locale, 'keyImported'), tone: 'ok' })
  })

  const destinations = data?.destinations ?? []
  const restore = data?.restore ?? null
  const chosen = destination || restore?.plan.destinationId || destinations[0]?.id || ''

  const check = () => act(text(locale, 'checkFailed'), async () => {
    await run.follow(apiPost<JobStarted>(`${RESTORE_PATH}/check`, { destination: chosen }))
  })

  const start = async (plan: string) => {
    setConfirming(false)
    await act(text(locale, 'restoreFailed'), async () => {
      await run.follow(apiPost<JobStarted>(RESTORE_PATH, { plan }))
      pushToast({ title: text(locale, 'restoreFinished'), tone: 'ok' })
    })
  }

  const saved = Boolean(data?.key.savedAt)
  const blocked = (restore?.plan.problems.length ?? 0) > 0
  const count = (key: keyof Counts, label: string) => ({
    label,
    value: restore?.counts
      ? text(locale, 'countOf', { here: formatCount(restore.counts[key], locale), there: formatCount(restore.plan.counts[key], locale) })
      : formatCount(restore?.plan.counts[key], locale),
  })
  const facts = restore === null ? [] : [
    { label: text(locale, 'snapshotOf'), value: restore.plan.madeAt ? <Bdi>{formatTimestamp(restore.plan.madeAt, locale)}</Bdi> : t('common.unknown') },
    { label: text(locale, 'archivesSize'), value: <Bdi>{formatBytes(restore.plan.bytes, locale)}</Bdi> },
    { label: text(locale, 'freeHere'), value: restore.plan.freeBytes === null ? t('common.unknown') : <Bdi>{formatBytes(restore.plan.freeBytes, locale)}</Bdi> },
    count('accounts', translate(locale, 'xwhmServer.common.accounts')),
    count('domains', translate(locale, 'xwhmServer.common.domains')),
    count('databases', translate(locale, 'xwhmServer.common.databases')),
    count('mailAndFtpUsers', text(locale, 'mailAndFtp')),
    count('zones', translate(locale, 'xwhmServer.common.dnsZones')),
  ]

  const columns: DataTableColumn<PlannedRow>[] = [
    {
      id: 'account',
      header: translate(locale, 'xwhmServer.common.account'),
      mobileRole: 'primary',
      sortValue: r => r.username,
      cell: r => <span className="font-medium"><Bdi>{r.username}</Bdi></span>,
    },
    {
      id: 'archive',
      header: translate(locale, 'xwhmServer.common.size'),
      mobileRole: 'metric',
      sortValue: r => r.bytes,
      cell: r => r.archive ? <span className="tabular-nums"><Bdi>{formatBytes(r.bytes, locale)}</Bdi></span> : text(locale, 'noArchive'),
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmServer.common.state'),
      mobileRole: 'secondary',
      cell: r => {
        const [tone, label] = ROW_STATES[r.row?.state ?? 'waiting']
        const missing = r.row?.state === 'partial'
          ? text(locale, 'missing', { files: r.row.filesMissing, databases: r.row.databasesMissing.length, messages: r.row.messagesMissing })
          : r.row?.error
        return (
          <div className="space-y-1">
            <StatusBadge tone={tone} label={text(locale, label)} />
            {missing && <p className="text-[12px] text-text-2">{missing}</p>}
          </div>
        )
      },
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          { id: 'import', label: text(locale, 'importKey'), icon: <KeyRound className="size-4" />, onSelect: () => setImporting(true), disabled: !data || data.key.fingerprint !== null },
          { id: 'refresh', label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onSelect: () => void reload() },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void reload()} />
      ) : loading || !data ? (
        <Skeleton heightClass="h-56" />
      ) : (
        <>
          <Card>
            <CardHeader
              title={text(locale, 'sheetTitle')}
              subtitle={text(locale, 'sheetSubtitle')}
              actions={<StatusBadge tone={saved ? 'ok' : 'warn'} label={text(locale, saved ? 'sheetSaved' : 'sheetNotSaved')} />}
            />
            <CardBody>
              <div className="grid gap-4">
                {data.key.fingerprint && (
                  <dl className="grid gap-4 sm:grid-cols-3">
                    <Fact label={text(locale, 'fingerprint')} value={<span className="font-mono"><Bdi>{data.key.fingerprint}</Bdi></span>} />
                    <Fact label={translate(locale, 'xwhmServer.common.created')} value={formatTimestamp(data.key.createdAt, locale)} />
                    <Fact label={text(locale, 'savedOn')} value={saved ? formatTimestamp(data.key.savedAt, locale) : text(locale, 'notYet')} />
                  </dl>
                )}
                {!saved && <p className="text-text-2">{text(locale, 'sheetWhy')}</p>}
                <div className="flex flex-wrap gap-2">
                  <Button variant={saved ? 'secondary' : 'primary'} loading={busy && !running} leadingIcon={<FileKey2 className="size-4" />} onClick={() => void showSheet()}>
                    {text(locale, data.key.fingerprint ? 'showSheet' : 'makeSheet')}
                  </Button>
                  {!data.key.fingerprint && (
                    <Button variant="secondary" leadingIcon={<KeyRound className="size-4" />} onClick={() => setImporting(true)}>
                      {text(locale, 'importKey')}
                    </Button>
                  )}
                </div>
              </div>
            </CardBody>
          </Card>

          <Card>
            <CardHeader title={text(locale, 'restoreTitle')} subtitle={text(locale, 'restoreSubtitle')} />
            <CardBody>
              <div className="grid gap-6">
                {!saved ? (
                  <p className="text-text-2">{text(locale, 'restoreNeedsKey')}</p>
                ) : destinations.length === 0 ? (
                  <p className="text-text-2">
                    {text(locale, 'restoreNeedsDestination')}{' '}
                    <Link className="text-accent underline underline-offset-2" to="/whm/backups/destinations">{text(locale, 'openDestinations')}</Link>
                  </p>
                ) : !restore?.canContinue && (
                  <div className="grid items-end gap-4 sm:grid-cols-[minmax(0,24rem)_auto] sm:justify-start">
                    <Field label={translate(locale, 'xwhmServer.common.destination')}>
                      {({ id, describedBy }) => (
                        <Select id={id} aria-describedby={describedBy} value={chosen} onValueChange={setDestination} options={destinations.map(d => ({ value: d.id, label: d.name }))} />
                      )}
                    </Field>
                    <Button variant={restore ? 'secondary' : 'primary'} disabled={running} loading={busy && !running} leadingIcon={<SearchCheck className="size-4" />} onClick={() => void check()}>
                      {text(locale, restore ? 'checkAgain' : 'check')}
                    </Button>
                  </div>
                )}

                {run.job && running && <JobProgress job={run.job} />}
                <RunningJobs kindPrefix="restore.server" except={run.job?.id} />

                {restore && (
                  <>
                    <dl className="grid grid-cols-2 gap-4 lg:grid-cols-4">
                      {facts.map(f => <Fact key={f.label} label={f.label} value={f.value} />)}
                    </dl>
                    {!restore.finishedAt && (restore.plan.address || restore.plan.php.length > 0 || restore.plan.unproven.length > 0) && (
                      <div className="grid gap-2">
                        {restore.plan.address && (
                          <p>{text(locale, 'addressChanges', { from: restore.plan.address[0], to: restore.plan.address[1] })}</p>
                        )}
                        {restore.plan.php.length > 0 && (
                          <p>{text(locale, 'phpInstalled', { versions: restore.plan.php.join(', ') })}</p>
                        )}
                        {restore.plan.unproven.length > 0 && (
                          <p className="text-warn">{text(locale, 'storedPlain', { names: restore.plan.unproven.join(', ') })}</p>
                        )}
                      </div>
                    )}
                    {blocked && !restore.startedAt && (
                      <ul className="grid list-disc gap-1 ps-5 text-bad">
                        {restore.plan.problems.map(p => <li key={p}>{PROBLEMS[p] ? text(locale, PROBLEMS[p]) : p}</li>)}
                      </ul>
                    )}
                    {restore.notes.length > 0 && (
                      <div role="region" aria-label={text(locale, 'restoreTitle')} tabIndex={0} className="sm:max-h-60 sm:overflow-y-auto">
                        <ul className="grid list-disc gap-1 ps-5">
                          {restore.notes.map((n, i) => (
                            <li key={i} className="wrap-anywhere">
                              {text(locale, NOTES[n.code] ?? 'noteAccountAddress', { account: n.account ?? '', from: n.from ?? '', to: n.to ?? '', version: n.version ?? '' })}
                            </li>
                          ))}
                        </ul>
                      </div>
                    )}
                    <DataTable
                      rows={restore.plan.accounts.map(a => ({ ...a, row: restore.accounts[a.username] }))}
                      columns={columns}
                      getRowId={r => r.username}
                      getRowLabel={r => r.username}
                      searchable={restore.plan.accounts.length > 10}
                      emptyTitle={text(locale, 'noAccounts')}
                    />
                    {!restore.finishedAt && !blocked && (
                      <div>
                        <Button variant="primary" disabled={running || busy} onClick={() => setConfirming(true)}>
                          {text(locale, restore.canContinue ? 'continueRestore' : 'restoreServer')}
                        </Button>
                      </div>
                    )}
                  </>
                )}
              </div>
            </CardBody>
          </Card>
        </>
      )}

      {sheet && (
        <Dialog
          open
          onOpenChange={open => { if (!open) setSheet(null) }}
          title={text(locale, 'sheetTitle')}
          description={text(locale, 'sheetKeep')}
          busy={busy}
          footer={(
            <>
              <Button variant="secondary" onClick={() => setSheet(null)}>{t('common.close')}</Button>
              {!saved && (
                <Button variant="primary" loading={busy} disabled={code.trim() === ''} onClick={() => void confirmSheet()}>
                  {text(locale, 'confirmSaved')}
                </Button>
              )}
            </>
          )}
        >
          <div className="grid gap-4">
            <CodeBlock title={text(locale, 'recoveryKey')} code={sheet.key} wrap />
            <dl className="grid gap-4 sm:grid-cols-2">
              <Fact label={text(locale, 'checkCode')} value={<span className="font-mono"><Bdi>{sheet.checkCode}</Bdi></span>} />
              <Fact label={text(locale, 'fingerprint')} value={<span className="font-mono"><Bdi>{sheet.fingerprint}</Bdi></span>} />
            </dl>
            <div>
              <Button
                variant="secondary"
                leadingIcon={<Download className="size-4" />}
                onClick={() => downloadTextFile(sheetText(locale, sheet, window.location.hostname), `xpanel-recovery-${sheet.fingerprint}.txt`)}
              >
                {text(locale, 'downloadSheet')}
              </Button>
            </div>
            {!saved && (
              <Field label={text(locale, 'typeCheckCode')} hint={text(locale, 'typeCheckCodeHint')}>
                {({ id, describedBy }) => (
                  <Input id={id} aria-describedby={describedBy} dir="ltr" autoComplete="off" value={code} onChange={e => setCode(e.target.value)} />
                )}
              </Field>
            )}
          </div>
        </Dialog>
      )}

      <Dialog
        open={importing}
        onOpenChange={open => { setImporting(open); if (!open) setImportedKey('') }}
        title={text(locale, 'importKey')}
        description={text(locale, 'importHint')}
        busy={busy}
        footer={(
          <>
            <Button variant="secondary" onClick={() => { setImporting(false); setImportedKey('') }}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} disabled={importedKey.trim() === ''} onClick={() => void importKey()}>{text(locale, 'importKey')}</Button>
          </>
        )}
      >
        <Field label={text(locale, 'recoveryKey')}>
          {({ id, describedBy }) => (
            <textarea id={id} aria-describedby={describedBy} dir="ltr" rows={6} spellCheck={false} autoComplete="off" className="ds-input font-mono" value={importedKey} onChange={e => setImportedKey(e.target.value)} />
          )}
        </Field>
      </Dialog>

      {restore && (
        <ConfirmDialog
          open={confirming}
          onOpenChange={setConfirming}
          title={text(locale, 'restoreServer')}
          description={text(locale, 'restoreEffect')}
          targetLabel={restore.plan.destination}
          reversible
          confirmLabel={text(locale, 'restoreServer')}
          onConfirm={() => start(restore.digest)}
        />
      )}
    </div>
  )
}
