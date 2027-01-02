import { ClipboardCheck, RotateCcw, Trash2 } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  DateCell,
  ErrorState,
  IsolatedText,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
  type StatusTone,
  type ToastInput,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { useJobRun, type JobView } from '../../../lib/jobs.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

export const INPLACE_PHASES = ['preflight', 'snapshot', 'stage', 'cutover', 'verify', 'cleanup'] as const
export type InplacePhase = (typeof INPLACE_PHASES)[number]
export type InplaceAction = 'verify' | 'rollback' | 'cleanup'

export interface InplaceRunSummary {
  readonly id: string
  readonly panel: string
  readonly panelVersion: string | null
  readonly createdAt: string
  readonly updatedAt: string
  readonly phase: InplacePhase
  readonly state: 'running' | 'failed' | 'verified' | 'rolled-back' | 'rollback-failed' | 'cleaned'
  readonly checks: { readonly passed: number; readonly failed: number; readonly notProbed: number }
  readonly accounts: number
}

export interface InplaceStep {
  readonly seq: number
  readonly phase: InplacePhase
  readonly name: string
  readonly state: 'started' | 'done' | 'failed' | 'undone'
  readonly startedAt: string | null
  readonly endedAt: string | null
  readonly detail: string | null
  readonly error: string | null
}

export interface InplaceCheck {
  readonly pass: 'before' | 'after' | 'final'
  readonly kind: string
  readonly subject: string
  readonly state: 'passed' | 'failed' | 'not-probed'
  readonly critical: boolean
  readonly before: string | null
  readonly after: string | null
  readonly detail: string | null
}

/** One item of an account as the old panel had it and as xPanel has it now. */
export interface InplaceMapping {
  readonly account: string
  readonly kind: string
  readonly subject: string
  readonly source: string | null
  readonly xpanel: string | null
  readonly state: 'same' | 'converted' | 'not-carried'
  readonly note: string | null
}

/** What a run went on without, or gave a default. */
export interface InplaceWarning {
  readonly code: string
  readonly message: string
  readonly subject: string | null
}

interface Gate {
  readonly possible: boolean
  readonly reason: string | null
}

export interface InplaceRunDetail {
  readonly run: InplaceRunSummary
  readonly warnings: readonly InplaceWarning[]
  readonly steps: readonly InplaceStep[]
  readonly checks: readonly InplaceCheck[]
  readonly mapping: readonly InplaceMapping[]
  readonly cleanup: Gate
  readonly rollback: Gate
}

/** What a cleanup removes, as its dry run lists it. */
export interface InplaceRemoval {
  readonly kind: string
  readonly path?: string
  readonly package?: string
  readonly unit?: string
  readonly database?: string
  readonly user?: string
}

/** A cleanup's dry run: the run as it stands and what the cleanup would remove. */
interface InplaceCleanupReview extends InplaceRunDetail {
  readonly removals: readonly InplaceRemoval[]
}

export interface MappingFilter {
  readonly account: string
  readonly kind: string
  readonly state: string
}

const RUNS = '/api/server/inplace/runs'

const PANELS: Record<string, string> = {
  cpanel: 'cPanel & WHM',
  directadmin: 'DirectAdmin',
  plesk: 'Plesk',
  hestia: 'HestiaCP',
  cyberpanel: 'CyberPanel',
  aapanel: 'aaPanel',
  cloudpanel: 'CloudPanel',
}

const PHASES: Record<InplacePhase, string> = {
  preflight: 'xwhmServer.inplaceMigrations.phases.preflight',
  snapshot: 'xwhmServer.inplaceMigrations.phases.snapshot',
  stage: 'xwhmServer.inplaceMigrations.phases.stage',
  cutover: 'xwhmServer.inplaceMigrations.phases.cutover',
  verify: 'xwhmServer.inplaceMigrations.phases.verify',
  cleanup: 'xwhmServer.inplaceMigrations.phases.cleanup',
}

// The kinds of the mapping report and of the checks; an unknown kind reads as its words.
const KINDS: Record<string, string> = {
  account: 'xwhmServer.inplaceMigrations.kinds.account',
  owner: 'xwhmServer.inplaceMigrations.kinds.owner',
  shell: 'xwhmServer.inplaceMigrations.kinds.shell',
  limit: 'xwhmServer.inplaceMigrations.kinds.limit',
  feature: 'xwhmServer.inplaceMigrations.kinds.feature',
  domain: 'xwhmServer.inplaceMigrations.kinds.domain',
  mailbox: 'xwhmServer.inplaceMigrations.kinds.mailbox',
  quota: 'xwhmServer.inplaceMigrations.kinds.quota',
  forwarder: 'xwhmServer.inplaceMigrations.kinds.forwarder',
  autoresponder: 'xwhmServer.inplaceMigrations.kinds.autoresponder',
  database: 'xwhmServer.inplaceMigrations.kinds.database',
  'database-user': 'xwhmServer.inplaceMigrations.kinds.databaseUser',
  'remote-access': 'xwhmServer.inplaceMigrations.kinds.remoteAccess',
  grant: 'xwhmServer.inplaceMigrations.kinds.grant',
  ftp: 'xwhmServer.inplaceMigrations.kinds.ftp',
  cron: 'xwhmServer.inplaceMigrations.kinds.cron',
  zone: 'xwhmServer.inplaceMigrations.kinds.zone',
  certificate: 'xwhmServer.inplaceMigrations.kinds.certificate',
  portal: 'xwhmServer.inplaceMigrations.kinds.portal',
  site: 'xwhmServer.inplaceMigrations.kinds.site',
  tls: 'xwhmServer.inplaceMigrations.kinds.tls',
  dns: 'xwhmServer.inplaceMigrations.kinds.dns',
  smtp: 'xwhmServer.inplaceMigrations.kinds.smtp',
  submission: 'xwhmServer.inplaceMigrations.kinds.submission',
  imap: 'xwhmServer.inplaceMigrations.kinds.imap',
  cleanup: 'xwhmServer.inplaceMigrations.kinds.cleanup',
  login: 'xwhmServer.inplaceMigrations.kinds.login',
  'mail-accepted': 'xwhmServer.inplaceMigrations.kinds.mailAccepted',
  service: 'xwhmServer.inplaceMigrations.kinds.service',
}

export function panelLabel(locale: LocaleCode, panel: string): string {
  return panel === 'generic' ? translate(locale, 'xwhmServer.inplaceMigrations.noControlPanel') : PANELS[panel] ?? panel
}

const phaseLabel = (locale: LocaleCode, phase: InplacePhase) => translate(locale, PHASES[phase])
const kindLabel = (locale: LocaleCode, kind: string) => (KINDS[kind] ? translate(locale, KINDS[kind]) : stateLabel(locale, kind))

function passLabel(locale: LocaleCode, pass: InplaceCheck['pass']): string {
  if (pass === 'before') return translate(locale, 'xwhmServer.inplaceMigrations.beforeCutover')
  if (pass === 'after') return translate(locale, 'xwhmServer.inplaceMigrations.afterCutover')
  return translate(locale, 'xwhmServer.inplaceMigrations.afterCleanup')
}

function runTone(state: InplaceRunSummary['state']): StatusTone {
  if (state === 'verified' || state === 'cleaned') return 'ok'
  if (state === 'running') return 'info'
  if (state === 'rolled-back') return 'neutral'
  return 'bad'
}

const STEP_TONES: Record<InplaceStep['state'], StatusTone> = { done: 'ok', started: 'info', failed: 'bad', undone: 'neutral' }
const CHECK_TONES: Record<InplaceCheck['state'], StatusTone> = { passed: 'ok', failed: 'bad', 'not-probed': 'warn' }

const MAPPING_TONES: Record<InplaceMapping['state'], StatusTone> = { same: 'ok', converted: 'info', 'not-carried': 'warn' }

/** Where each phase of a run stands. */
export function phaseStatus(locale: LocaleCode, phase: InplacePhase, detail: InplaceRunDetail): { tone: StatusTone; label: string } {
  const at = INPLACE_PHASES.indexOf(detail.run.phase)
  const index = INPLACE_PHASES.indexOf(phase)
  if (detail.steps.some(step => step.phase === phase && step.state === 'failed')) {
    return { tone: 'bad', label: stateLabel(locale, 'failed') }
  }
  if (index < at) return { tone: 'ok', label: stateLabel(locale, 'done') }
  if (index === at) return { tone: runTone(detail.run.state), label: stateLabel(locale, detail.run.state) }
  return { tone: 'neutral', label: translate(locale, 'xwhmServer.inplaceMigrations.notReached') }
}

export function checksSummary(locale: LocaleCode, checks: InplaceRunSummary['checks']): string {
  return translate(locale, 'xwhmServer.inplaceMigrations.checksSummary', {
    passed: formatCount(checks.passed, locale),
    failed: formatCount(checks.failed, locale),
    notProbed: formatCount(checks.notProbed, locale),
  })
}

export function filterMapping(rows: readonly InplaceMapping[], filter: MappingFilter): readonly InplaceMapping[] {
  return rows.filter(row =>
    (!filter.account || row.account === filter.account)
    && (!filter.kind || row.kind === filter.kind)
    && (!filter.state || row.state === filter.state))
}

const removalTarget = (item: InplaceRemoval) => item.path ?? item.package ?? item.unit ?? item.database ?? item.user ?? ''

/** The toast a finished verification, rollback or cleanup job ends with. */
export function jobOutcome(locale: LocaleCode, action: InplaceAction, job: Pick<JobView, 'status' | 'error'>): ToastInput {
  const ok = job.status === 'succeeded'
  const titles: Record<InplaceAction, readonly [string, string]> = {
    verify: ['xwhmServer.inplaceMigrations.titles.verify.checksRanAgain', 'xwhmServer.inplaceMigrations.titles.verify.checksDidNotAllPass'],
    rollback: ['xwhmServer.inplaceMigrations.titles.rollback.previousPanelBack', 'xwhmServer.inplaceMigrations.titles.rollback.rollbackDidNotFinish'],
    cleanup: ['xwhmServer.inplaceMigrations.titles.cleanup.oldPanelRemoved', 'xwhmServer.inplaceMigrations.titles.cleanup.cleanupDidNotFinish'],
  }
  const [done, failed] = titles[action]
  return ok
    ? { title: translate(locale, done), tone: 'ok' }
    : { title: translate(locale, failed), description: job.error ?? undefined, tone: 'bad' }
}

function runningNote(locale: LocaleCode, action: InplaceAction): string {
  if (action === 'verify') return translate(locale, 'xwhmServer.inplaceMigrations.checksRunningAgainViewUpdates')
  if (action === 'rollback') return translate(locale, 'xwhmServer.inplaceMigrations.rollbackRunningXpanelStopsWhen')
  return translate(locale, 'xwhmServer.inplaceMigrations.cleanupRunningViewUpdatesEach')
}

export function InplaceRunsTable({ locale, runs, selectedId, onOpen }: {
  readonly locale: LocaleCode
  readonly runs: readonly InplaceRunSummary[]
  readonly selectedId: string | null
  readonly onOpen: (id: string) => void
}) {
  const columns: DataTableColumn<InplaceRunSummary>[] = [
    {
      id: 'panel',
      header: translate(locale, 'xwhmServer.inplaceMigrations.oldPanel'),
      cell: run => (
        <div className="grid gap-1">
          <Bdi className="font-medium">{panelLabel(locale, run.panel)}</Bdi>
          {run.panelVersion && <Bdi className="text-[12px] text-muted font-mono">{run.panelVersion}</Bdi>}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'started',
      header: translate(locale, 'xwhmServer.inplaceMigrations.started'),
      cell: run => <DateCell>{formatTimestamp(run.createdAt, locale)}</DateCell>,
      sortValue: run => run.createdAt,
      mobileRole: 'secondary',
    },
    { id: 'phase', header: translate(locale, 'xwhmServer.common.phase'), className: 'sm:whitespace-nowrap', cell: run => phaseLabel(locale, run.phase) },
    {
      id: 'state',
      header: translate(locale, 'xwhmServer.common.state'),
      cell: run => <StatusBadge tone={runTone(run.state)} label={stateLabel(locale, run.state)} />,
      mobileRole: 'metric',
    },
    { id: 'checks', header: translate(locale, 'xwhmServer.inplaceMigrations.checks'), className: 'sm:min-w-32', cell: run => checksSummary(locale, run.checks) },
  ]

  const rowActions: readonly RowAction<InplaceRunSummary>[] = [
    {
      id: 'open',
      action: run => (
        <Button size="sm" variant={run.id === selectedId ? 'primary' : 'secondary'} onClick={() => onOpen(run.id)}>
          {translate(locale, 'xwhmServer.common.open')}
        </Button>
      ),
    },
  ]
  return (
    <DataTable
      rows={runs}
      columns={columns}
      rowActions={rowActions}
      getRowId={run => run.id}
      getRowLabel={run => panelLabel(locale, run.panel)}
      searchable={runs.length > 10}
      emptyTitle={translate(locale, 'xwhmServer.inplaceMigrations.noInplaceMigration')}
    />
  )
}

function MappingReport({ locale, rows }: { readonly locale: LocaleCode; readonly rows: readonly InplaceMapping[] }) {
  const [filter, setFilter] = useState<MappingFilter>({ account: '', kind: '', state: '' })
  const accounts = useMemo(() => [...new Set(rows.map(row => row.account))].sort(), [rows])
  const kinds = useMemo(() => [...new Set(rows.map(row => row.kind))].sort(), [rows])
  const shown = useMemo(() => filterMapping(rows, filter).map((row, index) => ({ row, key: `${index}` })), [rows, filter])
  const columns: DataTableColumn<{ row: InplaceMapping; key: string }>[] = [
    {
      id: 'item',
      header: translate(locale, 'xwhmServer.inplaceMigrations.item'),
      cell: ({ row }) => (
        <div className="grid gap-1 min-w-0">
          <Bdi className="font-medium font-mono wrap-anywhere">{row.subject}</Bdi>
          <span className="text-[12px] text-muted">
            {kindLabel(locale, row.kind)} · <Bdi>{row.account}</Bdi>
          </span>
        </div>
      ),
      sortValue: ({ row }) => `${row.account} ${row.kind} ${row.subject}`,
      mobileRole: 'primary',
    },
    {
      id: 'source',
      header: translate(locale, 'xwhmServer.inplaceMigrations.oldPanel'),
      className: 'sm:min-w-32',
      cell: ({ row }) => row.source === null ? '—' : <Bdi className="font-mono wrap-anywhere">{row.source}</Bdi>,
    },
    {
      id: 'xpanel',
      header: 'xPanel',
      className: 'sm:min-w-32',
      cell: ({ row }) => row.xpanel === null ? '—' : <Bdi className="font-mono wrap-anywhere">{row.xpanel}</Bdi>,
    },
    {
      id: 'result',
      header: translate(locale, 'xwhmServer.common.result'),
      cell: ({ row }) => (
        <div className="grid gap-1 justify-items-start">
          <StatusBadge tone={MAPPING_TONES[row.state]} label={stateLabel(locale, row.state)} />
          {row.note && <span className="text-[12px] text-text-2 wrap-anywhere">{row.note}</span>}
        </div>
      ),
      sortValue: ({ row }) => row.state,
      mobileRole: 'secondary',
    },
  ]
  const any = (key: string) => ({ value: '', label: translate(locale, key) })
  return (
    <DataTable
      rows={shown}
      columns={columns}
      getRowId={entry => entry.key}
      getRowLabel={entry => entry.row.subject}
      searchMatcher={({ row }, q) => [row.subject, row.source ?? '', row.xpanel ?? '', row.note ?? ''].some(text => text.toLowerCase().includes(q))}
      toolbarExtra={
        <>
          <Select
            ariaLabel={translate(locale, 'xwhmServer.common.account')}
            value={filter.account}
            onValueChange={account => setFilter(f => ({ ...f, account }))}
            options={[any('xwhmServer.inplaceMigrations.allAccounts'), ...accounts.map(a => ({ value: a, label: a, technical: true }))]}
          />
          <Select
            ariaLabel={translate(locale, 'xwhmServer.inplaceMigrations.kind')}
            value={filter.kind}
            onValueChange={kind => setFilter(f => ({ ...f, kind }))}
            options={[any('xwhmServer.inplaceMigrations.allKinds'), ...kinds.map(k => ({ value: k, label: kindLabel(locale, k) }))]}
          />
          <Select
            ariaLabel={translate(locale, 'xwhmServer.common.result')}
            value={filter.state}
            onValueChange={state => setFilter(f => ({ ...f, state }))}
            options={[any('xwhmServer.inplaceMigrations.allResults'), ...['same', 'converted', 'not-carried'].map(s => ({ value: s, label: stateLabel(locale, s) }))]}
          />
        </>
      }
      emptyTitle={translate(locale, 'xwhmServer.inplaceMigrations.noItemsMatch')}
    />
  )
}

function ChecksTable({ locale, checks }: { readonly locale: LocaleCode; readonly checks: readonly InplaceCheck[] }) {
  const rows = checks.map((check, index) => ({ check, key: `${index}` }))
  const value = (text: string | null) => text === null ? '—' : <Bdi className="font-mono wrap-anywhere">{text}</Bdi>
  const columns: DataTableColumn<{ check: InplaceCheck; key: string }>[] = [
    {
      id: 'check',
      header: translate(locale, 'xwhmServer.inplaceMigrations.check'),
      className: 'sm:min-w-40',
      cell: ({ check }) => (
        <div className="grid gap-1 min-w-0">
          <Bdi className="font-medium font-mono wrap-anywhere">{check.subject}</Bdi>
          <span className="text-[12px] text-muted">{kindLabel(locale, check.kind)}</span>
        </div>
      ),
      mobileRole: 'primary',
    },
    { id: 'pass', header: translate(locale, 'xwhmServer.inplaceMigrations.pass'), className: 'sm:min-w-32', cell: ({ check }) => passLabel(locale, check.pass) },
    {
      id: 'result',
      header: translate(locale, 'xwhmServer.common.result'),
      cell: ({ check }) => (
        <div className="flex flex-wrap gap-2">
          <StatusBadge tone={CHECK_TONES[check.state]} label={stateLabel(locale, check.state)} />
          {check.critical && <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.inplaceMigrations.critical')} />}
        </div>
      ),
      sortValue: ({ check }) => check.state,
      mobileRole: 'secondary',
    },
    { id: 'before', header: translate(locale, 'xwhmServer.inplaceMigrations.before'), className: 'sm:min-w-32', cell: ({ check }) => value(check.before) },
    { id: 'after', header: translate(locale, 'xwhmServer.inplaceMigrations.after'), className: 'sm:min-w-32', cell: ({ check }) => value(check.after) },
    { id: 'detail', header: translate(locale, 'xwhmServer.inplaceMigrations.detail'), className: 'sm:min-w-40', cell: ({ check }) => check.detail ?? '—' },
  ]
  return (
    <DataTable
      rows={rows}
      columns={columns}
      getRowId={entry => entry.key}
      getRowLabel={entry => entry.check.subject}
      searchable={rows.length > 10}
      searchMatcher={({ check }, q) => [check.subject, check.kind, check.detail ?? ''].some(text => text.toLowerCase().includes(q))}
      emptyTitle={translate(locale, 'xwhmServer.inplaceMigrations.noChecksYet')}
    />
  )
}

function WarningsTable({ locale, warnings }: { readonly locale: LocaleCode; readonly warnings: readonly InplaceWarning[] }) {
  const rows = warnings.map((warning, index) => ({ warning, key: `${index}` }))
  const columns: DataTableColumn<{ warning: InplaceWarning; key: string }>[] = [
    {
      id: 'warning',
      header: translate(locale, 'xwhmServer.inplaceMigrations.warning'),
      cell: ({ warning }) => <span dir="auto" className="wrap-anywhere">{warning.message}</span>,
      mobileRole: 'primary',
    },
  ]
  return (
    <DataTable
      rows={rows}
      columns={columns}
      getRowId={entry => entry.key}
      getRowLabel={entry => entry.warning.message}
      searchable={rows.length > 10}
      searchMatcher={({ warning }, q) => warning.message.toLowerCase().includes(q)}
      emptyTitle={translate(locale, 'xwhmServer.inplaceMigrations.noWarnings')}
    />
  )
}

function StepsTable({ locale, steps }: { readonly locale: LocaleCode; readonly steps: readonly InplaceStep[] }) {
  const columns: DataTableColumn<InplaceStep>[] = [
    { id: 'seq', header: '#', numeric: true, cell: step => step.seq, sortValue: step => step.seq },
    {
      id: 'step',
      header: translate(locale, 'xwhmServer.inplaceMigrations.step'),
      cell: step => (
        <div className="grid gap-1 min-w-0">
          <span className="font-medium wrap-anywhere">{step.name}</span>
          <span className="text-[12px] text-muted">{phaseLabel(locale, step.phase)}</span>
          {step.detail && <span className="text-[12px] text-text-2 wrap-anywhere">{step.detail}</span>}
          {step.error && <span className="text-[12px] text-bad wrap-anywhere">{step.error}</span>}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmServer.common.state'),
      cell: step => <StatusBadge tone={STEP_TONES[step.state]} label={stateLabel(locale, step.state)} />,
      mobileRole: 'secondary',
    },
    { id: 'started', header: translate(locale, 'xwhmServer.inplaceMigrations.started'), cell: step => <DateCell>{formatTimestamp(step.startedAt, locale)}</DateCell> },
    { id: 'ended', header: translate(locale, 'xwhmServer.inplaceMigrations.ended'), cell: step => <DateCell>{formatTimestamp(step.endedAt, locale)}</DateCell> },
  ]
  return (
    <DataTable
      rows={steps}
      columns={columns}
      getRowId={step => `${step.seq}`}
      getRowLabel={step => step.name}
      searchable={steps.length > 10}
      searchMatcher={(step, q) => [step.name, step.detail ?? '', step.error ?? ''].some(text => text.toLowerCase().includes(q))}
      emptyTitle={translate(locale, 'xwhmServer.inplaceMigrations.noStepsYet')}
    />
  )
}

export interface InplaceRunViewProps {
  readonly locale: LocaleCode
  readonly detail: InplaceRunDetail
  /** The dry run's list once it was read; the cleanup is offered only then. */
  readonly removals: readonly InplaceRemoval[] | null
  /** The action whose job runs for this run. */
  readonly running: InplaceAction | null
  readonly busy: boolean
  readonly onVerify: () => void
  readonly onRollback: () => void
  readonly onReviewCleanup: () => void
  readonly onCleanup: () => void
  readonly onDismissRemovals: () => void
}

export function InplaceRunView(props: InplaceRunViewProps) {
  const { locale, detail, removals, running, busy } = props
  const { run } = detail
  const locked = busy || running !== null
  const title = run.panel === 'generic'
    ? translate(locale, 'xwhmServer.inplaceMigrations.migrationServerNoControlPanel')
    : translate(locale, 'xwhmServer.inplaceMigrations.migrationPanel', { panel: panelLabel(locale, run.panel) })
  const facts: readonly (readonly [string, ReactNode])[] = [
    [translate(locale, 'xwhmServer.inplaceMigrations.run'), <Bdi className="font-mono wrap-anywhere">{run.id}</Bdi>],
    [translate(locale, 'xwhmServer.inplaceMigrations.started'), <Bdi>{formatTimestamp(run.createdAt, locale)}</Bdi>],
    [translate(locale, 'xwhmServer.inplaceMigrations.lastChange'), <Bdi>{formatTimestamp(run.updatedAt, locale)}</Bdi>],
    [translate(locale, 'xwhmServer.common.accounts'), formatCount(run.accounts, locale)],
    [translate(locale, 'xwhmServer.inplaceMigrations.checks'), checksSummary(locale, run.checks)],
  ]
  const blocked = [
    !detail.rollback.possible && detail.rollback.reason ? translate(locale, 'xwhmServer.inplaceMigrations.rollbackReason', { reason: detail.rollback.reason }) : null,
    !detail.cleanup.possible && detail.cleanup.reason ? translate(locale, 'xwhmServer.inplaceMigrations.cleanupReason', { reason: detail.cleanup.reason }) : null,
  ].filter((line): line is string => line !== null)

  return (
    <Card>
      <CardHeader
        title={title}
        subtitle={<StatusBadge tone={runTone(run.state)} label={stateLabel(locale, run.state)} />}
        actions={
          <div className="inline-flex flex-wrap gap-2">
            <Button variant="secondary" leadingIcon={<ClipboardCheck className="size-4" aria-hidden="true" />} disabled={locked} onClick={props.onVerify}>
              {translate(locale, 'xwhmServer.inplaceMigrations.verifyAgain')}
            </Button>
            <Button variant="secondary" leadingIcon={<Trash2 className="size-4" aria-hidden="true" />} disabled={locked || !detail.cleanup.possible} onClick={props.onReviewCleanup}>
              {translate(locale, 'xwhmServer.inplaceMigrations.reviewCleanup')}
            </Button>
            <Button variant="ghost" leadingIcon={<RotateCcw className="size-4 rtl:-scale-x-100" aria-hidden="true" />} disabled={locked || !detail.rollback.possible} onClick={props.onRollback}>
              {translate(locale, 'xwhmServer.inplaceMigrations.rollBack')}
            </Button>
          </div>
        }
      />
      <CardBody className="space-y-6">
        {running && <p role="status" className="text-sm text-text-2">{runningNote(locale, running)}</p>}
        <dl className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-4">
          {facts.map(([label, value]) => (
            <div key={label} className="grid gap-2 min-w-0 content-start">
              <dt className="text-[12px] text-muted">{label}</dt>
              <dd className="text-sm text-text wrap-anywhere">{value}</dd>
            </div>
          ))}
        </dl>
        {blocked.length > 0 && (
          <ul className="grid gap-2 list-none p-0 text-sm text-text-2">
            {blocked.map(line => <li key={line} className="wrap-anywhere">{line}</li>)}
          </ul>
        )}
        <ol className="flex flex-wrap gap-4 list-none p-0" aria-label={translate(locale, 'xwhmServer.inplaceMigrations.phaseList')}>
          {INPLACE_PHASES.map(phase => {
            const status = phaseStatus(locale, phase, detail)
            return (
              <li key={phase} className="flex items-center gap-2">
                <span className="text-sm text-text">{phaseLabel(locale, phase)}</span>
                <StatusBadge tone={status.tone} label={status.label} />
              </li>
            )
          })}
        </ol>
        {removals && (
          <section className="grid gap-4 rounded-control border border-line p-4" aria-labelledby={`removals-${run.id}`}>
            <h3 id={`removals-${run.id}`} className="text-[16px] font-semibold text-text">
              {translate(locale, 'xwhmServer.inplaceMigrations.cleanupRemoves')}
            </h3>
            {removals.length === 0 ? (
              <p className="text-sm text-text-2">{translate(locale, 'xwhmServer.inplaceMigrations.nothingLeftRemove')}</p>
            ) : (
              <ul className="grid gap-2 list-none p-0 md:grid-cols-2">
                {removals.map((item, index) => (
                  <li key={index} className="grid gap-1 min-w-0">
                    <span className="text-[12px] text-muted">{kindLabel(locale, item.kind)}</span>
                    <Bdi className="font-mono text-sm wrap-anywhere">{removalTarget(item)}</Bdi>
                  </li>
                ))}
              </ul>
            )}
            <div className="flex flex-wrap gap-4">
              <Button variant="danger" leadingIcon={<Trash2 className="size-4" aria-hidden="true" />} disabled={locked} onClick={props.onCleanup}>
                {translate(locale, 'xwhmServer.inplaceMigrations.cleanUp')}
              </Button>
              <Button variant="ghost" disabled={locked} onClick={props.onDismissRemovals}>
                {translate(locale, 'xwhmServer.inplaceMigrations.keepOldPanelNow')}
              </Button>
            </div>
          </section>
        )}
        <Tabs
          defaultValue="mapping"
          items={[
            {
              value: 'mapping',
              label: translate(locale, 'xwhmServer.inplaceMigrations.accountMappingMappingcount', { mappingCount: formatCount(detail.mapping.length, locale) }),
              content: <MappingReport locale={locale} rows={detail.mapping} />,
            },
            {
              value: 'warnings',
              label: translate(locale, 'xwhmServer.inplaceMigrations.warningsWarningscount', { warningsCount: formatCount(detail.warnings.length, locale) }),
              content: <WarningsTable locale={locale} warnings={detail.warnings} />,
            },
            {
              value: 'checks',
              label: translate(locale, 'xwhmServer.inplaceMigrations.checksCheckscount', { checksCount: formatCount(detail.checks.length, locale) }),
              content: <ChecksTable locale={locale} checks={detail.checks} />,
            },
            {
              value: 'steps',
              label: translate(locale, 'xwhmServer.inplaceMigrations.stepsStepscount', { stepsCount: formatCount(detail.steps.length, locale) }),
              content: <StepsTable locale={locale} steps={detail.steps} />,
            },
          ]}
        />
      </CardBody>
    </Card>
  )
}

/** The one question a rollback or a cleanup asks. */
export function InplaceConfirm({ locale, kind, run, onOpenChange, onConfirm }: {
  readonly locale: LocaleCode
  readonly kind: 'rollback' | 'cleanup' | null
  readonly run: InplaceRunSummary
  readonly onOpenChange: (open: boolean) => void
  readonly onConfirm: () => Promise<void>
}) {
  const former = run.panel === 'generic' ? translate(locale, 'xwhmServer.inplaceMigrations.previousSetup') : panelLabel(locale, run.panel)
  const text = kind === 'cleanup'
    ? {
        title: translate(locale, 'xwhmServer.inplaceMigrations.cleanUpOldPanel'),
        description: translate(locale, 'xwhmServer.inplaceMigrations.formerQuarantineDeletedGoodFolders', { former }),
        confirmLabel: translate(locale, 'xwhmServer.inplaceMigrations.cleanUp'),
      }
    : {
        title: translate(locale, 'xwhmServer.inplaceMigrations.rollBackMigration'),
        description: translate(locale, 'xwhmServer.inplaceMigrations.xpanelStopsFormerComesBack', { former }),
        confirmLabel: translate(locale, 'xwhmServer.inplaceMigrations.rollBack'),
      }
  return (
    <ConfirmDialog
      reversible={false}
      open={kind !== null}
      onOpenChange={onOpenChange}
      title={text.title}
      description={text.description}
      targetLabel={[former, run.panelVersion].filter(Boolean).join(' ')}
      confirmLabel={text.confirmLabel}
      destructive
      onConfirm={onConfirm}
    />
  )
}

/** The in-place migrations of this server: each run's phases, checks and account mapping, and its
 *  verification, rollback and cleanup. */
export function InplaceMigrations({ locale }: { readonly locale: LocaleCode }) {
  const { pushToast } = useToast()
  const list = useLiveResource(signal => apiGet<{ readonly runs: readonly InplaceRunSummary[] }>(RUNS, { signal }))
  const runs = useMemo(() => list.data?.runs ?? [], [list.data])
  const [chosenId, setChosenId] = useState<string | null>(null)
  const runId = runs.find(run => run.id === chosenId)?.id ?? runs[0]?.id ?? null
  const detail = useLiveResource(
    signal => runId ? apiGet<InplaceRunDetail>(`${RUNS}/${encodeURIComponent(runId)}`, { signal }) : Promise.resolve(null),
    { deps: [runId] },
  )
  const actionJob = useJobRun()
  const [running, setRunning] = useState<{ readonly runId: string; readonly action: InplaceAction } | null>(null)
  const [removals, setRemovals] = useState<{ readonly runId: string; readonly items: readonly InplaceRemoval[] } | null>(null)
  const [confirm, setConfirm] = useState<'rollback' | 'cleanup' | null>(null)
  const [busy, setBusy] = useState(false)
  const reloadList = list.reload
  const reloadDetail = detail.reload

  // Resolves once the job started; its progress and its end come from the job itself. A rollback
  // stops xPanel: the meter keeps its last reading.
  const start = async (id: string, action: InplaceAction) => {
    const reply = await (action === 'cleanup'
      ? apiPost<{ readonly job: { readonly id: string } }>(`${RUNS}/${encodeURIComponent(id)}/cleanup`, { dryRun: false })
      : apiPost<{ readonly job: { readonly id: string } }>(`${RUNS}/${encodeURIComponent(id)}/${action}`, {}))
    if (action === 'cleanup') setRemovals(null)
    setRunning({ runId: id, action })
    const ended = (job: Pick<JobView, 'status' | 'error'>) => {
      setRunning(null)
      pushToast(jobOutcome(locale, action, job))
      void reloadList()
      void reloadDetail()
    }
    actionJob.follow(Promise.resolve(reply)).then(
      () => ended({ status: 'succeeded', error: null }),
      (err: unknown) => ended({ status: 'failed', error: err instanceof Error ? err.message : null }),
    )
  }

  const fail = (title: string, err: unknown) => {
    const info = extractErrorInfo(err, locale)
    pushToast({ title, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
  }

  const verify = async (id: string) => {
    setBusy(true)
    try {
      await start(id, 'verify')
    } catch (err) {
      fail(translate(locale, 'xwhmServer.inplaceMigrations.checksDidNotStart'), err)
    } finally {
      setBusy(false)
    }
  }

  const reviewCleanup = async (id: string) => {
    setBusy(true)
    try {
      const res = await apiPost<InplaceCleanupReview>(
        `${RUNS}/${encodeURIComponent(id)}/cleanup`,
        { dryRun: true },
      )
      setRemovals({ runId: id, items: res.removals })
    } catch (err) {
      fail(translate(locale, 'xwhmServer.inplaceMigrations.cleanupCouldNotListed'), err)
    } finally {
      setBusy(false)
    }
  }

  const listError = list.error ? extractErrorInfo(list.error, locale) : null
  const detailError = detail.error ? extractErrorInfo(detail.error, locale) : null
  const shown = detail.data && detail.data.run.id === runId ? detail.data : null

  return (
    <>
      <Card>
        <CardHeader
          title={translate(locale, 'xwhmServer.inplaceMigrations.inplaceMigrations')}
          subtitle={translate(locale, 'xwhmServer.inplaceMigrations.serverBecameXpanelServerWhere')}
        />
        <CardBody>
          {listError ? (
            <ErrorState message={listError.message} unknownOutcome={listError.unknownOutcome} onRetry={() => void reloadList()} />
          ) : list.loading && !list.data ? (
            <Skeleton heightClass="h-32" />
          ) : runs.length === 0 ? (
            <p className="text-sm text-text-2">
              <IsolatedText
                text={translate(locale, 'xwhmServer.inplaceMigrations.noInplaceMigrationHasRun')}
                tokens={['--migrate-in-place']}
              />
            </p>
          ) : (
            <InplaceRunsTable locale={locale} runs={runs} selectedId={runId} onOpen={setChosenId} />
          )}
        </CardBody>
      </Card>

      {runId && (detailError && !shown ? (
        <ErrorState message={detailError.message} unknownOutcome={detailError.unknownOutcome} onRetry={() => void reloadDetail()} />
      ) : !shown ? (
        <Skeleton heightClass="h-64" />
      ) : (
        <>
          {actionJob.job && <JobProgress job={actionJob.job} />}
          <RunningJobs kindPrefix="server.inplace." except={actionJob.job?.id} />
          <InplaceRunView
            locale={locale}
            detail={shown}
            removals={removals?.runId === shown.run.id ? removals.items : null}
            running={running?.runId === shown.run.id ? running.action : null}
            busy={busy}
            onVerify={() => void verify(shown.run.id)}
            onRollback={() => setConfirm('rollback')}
            onReviewCleanup={() => void reviewCleanup(shown.run.id)}
            onCleanup={() => setConfirm('cleanup')}
            onDismissRemovals={() => setRemovals(null)}
          />
          <InplaceConfirm
            locale={locale}
            kind={confirm}
            run={shown.run}
            onOpenChange={open => { if (!open) setConfirm(null) }}
            onConfirm={async () => { if (confirm) await start(shown.run.id, confirm) }}
          />
        </>
      ))}
    </>
  )
}
