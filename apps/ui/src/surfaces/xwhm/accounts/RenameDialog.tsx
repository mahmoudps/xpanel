import { useId, useState, type ReactNode } from 'react'
import { Bdi, Button, ConfirmDialog, Dialog, ErrorState, Field, Input, Skeleton, Switch, useToast } from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorMessage, type AccountRecord } from './shared.tsx'
import './messages.ts'

interface AccountName {
  readonly username: string
  readonly home: string
}

/** What a new user name changes, what it leaves and what the customer changes. */
export interface RenamePlan {
  readonly from: AccountName
  readonly to: AccountName
  readonly changes: {
    readonly databases: readonly { readonly engine: string; readonly user: boolean; readonly from: string; readonly to: string }[]
    readonly files: readonly string[]
    readonly sites: number
    readonly mailboxes: number
    readonly fileLogins: number
    readonly tasks: number
    readonly backups: number
  }
  readonly keptDatabaseNames: readonly string[]
  readonly leftFiles: readonly { readonly path: string; readonly reason: 'unreadable' | 'serialized' | 'not_writable' | 'new_name' }[]
  readonly stays: readonly ('uid' | 'databaseNames' | 'databaseContents' | 'history' | 'remoteBackups' | 'mailAddresses')[]
  readonly customer: readonly ('signIn' | 'billing' | 'databaseNames' | 'homePath' | 'leftFiles')[]
  readonly expected: 'under_a_minute' | 'a_few_minutes' | 'many_minutes'
}

/** The last change of the account's user name. */
export interface RenameStatus {
  readonly last: {
    readonly from: string
    readonly to: string
    readonly phase: 'running' | 'returning' | 'done' | 'returned' | 'attention'
    readonly startedAt: string
    readonly error: string | null
  } | null
  readonly canUndo: boolean
}

const LEFT = {
  unreadable: 'xwhmAccounts.renameDialog.leftUnreadable',
  serialized: 'xwhmAccounts.renameDialog.leftSerialized',
  not_writable: 'xwhmAccounts.renameDialog.leftNotWritable',
  new_name: 'xwhmAccounts.renameDialog.leftNewName',
} as const
const STAYS = {
  uid: 'xwhmAccounts.renameDialog.staysUid',
  databaseNames: 'xwhmAccounts.renameDialog.staysDatabaseNames',
  databaseContents: 'xwhmAccounts.renameDialog.staysDatabaseContents',
  history: 'xwhmAccounts.renameDialog.staysHistory',
  remoteBackups: 'xwhmAccounts.renameDialog.staysRemoteBackups',
  mailAddresses: 'xwhmAccounts.renameDialog.staysMailAddresses',
} as const
const CUSTOMER = {
  signIn: 'xwhmAccounts.renameDialog.customerSignIn',
  billing: 'xwhmAccounts.renameDialog.customerBilling',
  databaseNames: 'xwhmAccounts.renameDialog.customerDatabaseNames',
  homePath: 'xwhmAccounts.renameDialog.customerHomePath',
  leftFiles: 'xwhmAccounts.renameDialog.customerLeftFiles',
} as const
const EXPECTED = {
  under_a_minute: 'xwhmAccounts.renameDialog.expectedMinute',
  a_few_minutes: 'xwhmAccounts.renameDialog.expectedMinutes',
  many_minutes: 'xwhmAccounts.renameDialog.expectedMany',
} as const
const PHASE = {
  running: 'xwhmAccounts.renameDialog.lastRunning',
  returning: 'xwhmAccounts.renameDialog.lastReturning',
  done: 'xwhmAccounts.renameDialog.lastDone',
  returned: 'xwhmAccounts.renameDialog.lastReturned',
  attention: 'xwhmAccounts.renameDialog.lastAttention',
} as const

/** Left to right in both languages, so the arrow always points at the new name. */
const FromTo = ({ from, to }: { readonly from: string; readonly to: string }) =>
  <Bdi className="font-mono wrap-anywhere">{`${from} → ${to}`}</Bdi>

function Fact({ label, wide, children }: { readonly label: string; readonly wide?: boolean; readonly children: ReactNode }) {
  return (
    <div className={`grid content-start gap-2${wide ? ' col-span-full' : ''}`}>
      <dt className="text-[13px] leading-(--ds-lh-13) text-text-2">{label}</dt>
      <dd className="wrap-anywhere">{children}</dd>
    </div>
  )
}

function Lines({ title, lines }: { readonly title: string; readonly lines: readonly { readonly key: string; readonly text: ReactNode }[] }) {
  const id = useId()
  return lines.length > 0 && (
    <section className="grid gap-2">
      <h3 id={id} className="font-semibold">{title}</h3>
      <div role="region" aria-labelledby={id} tabIndex={0} className="max-h-60 overflow-y-auto">
        <ul className="grid list-disc gap-2 ps-6 text-[14px] leading-(--ds-lh-14)">
          {lines.map(line => <li key={line.key} className="wrap-anywhere">{line.text}</li>)}
        </ul>
      </div>
    </section>
  )
}

export function RenamePlanView({ plan }: { readonly plan: RenamePlan }) {
  const { locale } = useI18n()
  const { changes } = plan
  const counts = [
    ['xwhmAccounts.renameDialog.sites', changes.sites],
    ['xwhmAccounts.renameDialog.mailboxes', changes.mailboxes],
    ['xwhmAccounts.renameDialog.fileLogins', changes.fileLogins],
    ['xwhmAccounts.renameDialog.tasks', changes.tasks],
    ['xwhmAccounts.renameDialog.backups', changes.backups],
  ] as const
  // A database and its user often share a name: one line tells both.
  const renamed = new Map(changes.databases.map(item => [item.from, item.to]))
  const path = (value: string) => ({ key: value, text: <Bdi className="font-mono">{value}</Bdi> })
  return (
    <div className="grid gap-6">
      <dl className="grid grid-cols-2 gap-4 sm:grid-cols-3">
        <Fact wide label={translate(locale, 'xwhmAccounts.renameDialog.home')}><FromTo from={plan.from.home} to={plan.to.home} /></Fact>
        <Fact label={translate(locale, 'xwhmAccounts.renameDialog.expected')}>{translate(locale, EXPECTED[plan.expected])}</Fact>
        {counts.map(([label, count]) => <Fact key={label} label={translate(locale, label)}>{formatNumber(count, locale)}</Fact>)}
      </dl>
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.databases')} lines={[...renamed].map(([from, to]) => ({
        key: from, text: <FromTo from={from} to={to} />,
      }))} />
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.kept')} lines={plan.keptDatabaseNames.map(path)} />
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.files')} lines={changes.files.map(path)} />
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.left')} lines={plan.leftFiles.map(file => ({
        key: file.path, text: <><Bdi className="font-mono">{file.path}</Bdi>: {translate(locale, LEFT[file.reason])}</>,
      }))} />
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.customer')} lines={plan.customer.map(key => ({ key, text: translate(locale, CUSTOMER[key]) }))} />
      <Lines title={translate(locale, 'xwhmAccounts.renameDialog.stays')} lines={plan.stays.map(key => ({ key, text: translate(locale, STAYS[key]) }))} />
    </div>
  )
}

export interface RenameDialogProps {
  readonly account: Pick<AccountRecord, 'id' | 'username'>
  readonly onClose: () => void
  readonly onChanged: () => Promise<void> | void
}

/** Gives an account another user name: the plan first, then the change, and the way back. */
export function RenameDialog({ account, onClose, onChanged }: RenameDialogProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const status = useLiveResource(
    signal => apiGet<RenameStatus>(`/api/accounts/${account.id}/rename`, { signal }),
    { topics: ['state', 'job'], deps: [account.id] },
  )
  const [username, setUsername] = useState('')
  const [keepDatabases, setKeepDatabases] = useState(false)
  const [plan, setPlan] = useState<RenamePlan | null>(null)
  const [confirming, setConfirming] = useState<'change' | 'undo' | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const run = useJobRun()
  const last = status.data?.last ?? null
  const working = run.job?.status === 'running' || run.job?.status === 'queued'
    || last?.phase === 'running' || last?.phase === 'returning'
  const halfway = last?.phase === 'attention'
  const wanted = username.trim().toLowerCase()

  const readPlan = async () => {
    setBusy(true)
    setError(null)
    try {
      setPlan(await apiPost<RenamePlan>(`/api/accounts/${account.id}/rename/plan`, { username: wanted, keepDatabases }))
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setBusy(false)
    }
  }

  /** Resolves once the job started; its end is told when it comes. */
  const start = async (request: Promise<JobStarted>, done: string) => {
    const reply = await request
    setError(null)
    setPlan(null)
    setUsername('')
    void run.follow(Promise.resolve(reply)).then(() => {
      pushToast({ tone: 'ok', title: done })
    }).catch((err: unknown) => {
      setError(extractErrorMessage(err, locale))
    }).finally(() => { void Promise.all([status.reload(), onChanged()]) })
  }

  const problem = error ?? (status.error && !status.data ? extractErrorMessage(status.error, locale) : null)
  return (
    <>
      <Dialog
        open
        onOpenChange={(open) => { if (!open) onClose() }}
        busy={busy}
        title={translate(locale, 'xwhmAccounts.renameDialog.title')}
        description={translate(locale, 'xwhmAccounts.renameDialog.intro')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.close')}</Button>
            {status.data?.canUndo && !working && !plan && (
              <Button variant={halfway ? 'primary' : 'secondary'} disabled={busy} onClick={() => setConfirming('undo')}>
                {halfway ? translate(locale, 'xwhmAccounts.renameDialog.finishUndo') : translate(locale, 'xwhmAccounts.renameDialog.undo')}
              </Button>
            )}
            {status.data && !working && !halfway && (plan ? (
              <Button variant="primary" onClick={() => setConfirming('change')}>{translate(locale, 'xwhmAccounts.renameDialog.change')}</Button>
            ) : (
              <Button variant="primary" loading={busy} disabled={!wanted} onClick={() => void readPlan()}>
                {translate(locale, 'xwhmAccounts.renameDialog.showPlan')}
              </Button>
            ))}
          </>
        }
      >
        <div className="ds-form">
          {problem && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}
          {!status.data && !problem && <Skeleton heightClass="h-24" />}
          {run.job && working && <JobProgress job={run.job} />}
          <RunningJobs kindPrefix="account.rename" except={run.job?.id} />
          {last && (
            <div className="grid gap-2 text-[14px] leading-(--ds-lh-14)">
              <p className="text-text-2">
                {translate(locale, 'xwhmAccounts.renameDialog.last')} <Bdi>{formatDateTime(last.startedAt, locale)}</Bdi>
              </p>
              <p><FromTo from={last.from} to={last.to} />: {translate(locale, PHASE[last.phase])}</p>
              {last.error && <p className="text-bad wrap-anywhere"><bdi>{last.error}</bdi></p>}
            </div>
          )}
          {status.data && !working && !halfway && (
            <>
              <Field label={translate(locale, 'xwhmAccounts.renameDialog.newName')} required
                hint={translate(locale, 'xwhmAccounts.createAccount.116LowercaseLettersDigits')}>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} technicalLtr
                    maxLength={16} autoComplete="off" disabled={busy} value={username} placeholder={account.username}
                    onChange={(event) => { setUsername(event.target.value); setPlan(null) }} />
                )}
              </Field>
              <Switch checked={keepDatabases} disabled={busy}
                onCheckedChange={(checked) => { setKeepDatabases(checked); setPlan(null) }}
                label={translate(locale, 'xwhmAccounts.renameDialog.keepNames')}
                description={translate(locale, 'xwhmAccounts.renameDialog.keepNamesHelp')} />
              {plan && <RenamePlanView plan={plan} />}
            </>
          )}
        </div>
      </Dialog>
      <ConfirmDialog
        open={confirming === 'change' && plan !== null}
        onOpenChange={(open) => { if (!open) setConfirming(null) }}
        title={translate(locale, 'xwhmAccounts.renameDialog.confirmTitle')}
        description={translate(locale, 'xwhmAccounts.renameDialog.confirmEffect')}
        targetLabel={plan ? `${plan.from.username} → ${plan.to.username}` : ''}
        reversible
        confirmLabel={translate(locale, 'xwhmAccounts.renameDialog.change')}
        onConfirm={() => start(
          apiPost<JobStarted>(`/api/accounts/${account.id}/rename`, { username: wanted, keepDatabases }),
          translate(locale, 'xwhmAccounts.renameDialog.done'),
        )}
      />
      <ConfirmDialog
        open={confirming === 'undo' && last !== null}
        onOpenChange={(open) => { if (!open) setConfirming(null) }}
        title={translate(locale, 'xwhmAccounts.renameDialog.undoTitle')}
        description={translate(locale, 'xwhmAccounts.renameDialog.undoEffect')}
        targetLabel={last ? `${last.to} → ${last.from}` : ''}
        reversible
        confirmLabel={translate(locale, 'xwhmAccounts.renameDialog.undo')}
        onConfirm={() => start(
          apiPost<JobStarted>(`/api/accounts/${account.id}/rename/undo`, {}),
          translate(locale, 'xwhmAccounts.renameDialog.undone'),
        )}
      />
    </>
  )
}
