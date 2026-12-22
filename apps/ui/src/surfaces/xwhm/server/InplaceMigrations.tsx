import { ClipboardCheck, RotateCcw, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  IsolatedText,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
  type ToastInput,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import type { JobView } from '../../../lib/jobs.ts'
import { bi, extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'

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

interface Gate {
  readonly possible: boolean
  readonly reason: string | null
}

export interface InplaceRunDetail {
  readonly run: InplaceRunSummary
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
}

/** A cleanup's dry run: the run as it stands and what the cleanup would remove. */
interface InplaceCleanupReview extends InplaceRunDetail {
  readonly removals: readonly InplaceRemoval[]
}

interface InplaceJob {
  readonly id: string
  readonly status: string
  readonly kind: string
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
}

const PHASES: Record<InplacePhase, readonly [string, string]> = {
  preflight: ['Preflight', 'الفحص المسبق'],
  snapshot: ['Snapshot', 'اللقطة'],
  stage: ['Staging', 'التجهيز'],
  cutover: ['Cutover', 'التحويل'],
  verify: ['Verification', 'التحقق'],
  cleanup: ['Cleanup', 'التنظيف'],
}

// The kinds of the mapping report and of the checks; an unknown kind reads as its words.
const KINDS: Record<string, readonly [string, string]> = {
  account: ['Account', 'الحساب'],
  owner: ['Owner', 'المالك'],
  shell: ['Shell access', 'الوصول إلى سطر الأوامر'],
  limit: ['Limit', 'حد'],
  feature: ['Feature', 'ميزة'],
  domain: ['Domain', 'نطاق'],
  mailbox: ['Mailbox', 'صندوق بريد'],
  quota: ['Mailbox quota', 'حصة صندوق البريد'],
  forwarder: ['Forwarder', 'إعادة توجيه'],
  autoresponder: ['Autoresponder', 'رد تلقائي'],
  database: ['Database', 'قاعدة بيانات'],
  'database-user': ['Database user', 'مستخدم قاعدة بيانات'],
  grant: ['Database grant', 'صلاحية قاعدة بيانات'],
  ftp: ['FTP account', 'حساب FTP'],
  cron: ['Scheduled job', 'مهمة مجدولة'],
  zone: ['DNS zone', 'منطقة DNS'],
  certificate: ['Certificate', 'شهادة'],
  portal: ['Panel portal', 'بوابة اللوحة'],
  site: ['Site', 'موقع'],
  tls: ['HTTPS certificate', 'شهادة HTTPS'],
  dns: ['DNS', 'DNS'],
  smtp: ['SMTP', 'SMTP'],
  imap: ['IMAP', 'IMAP'],
  cleanup: ['Cleanup', 'التنظيف'],
}

export function panelLabel(locale: LocaleCode, panel: string): string {
  return panel === 'generic' ? bi(locale, 'No control panel', 'بلا لوحة تحكم') : PANELS[panel] ?? panel
}

const pair = (locale: LocaleCode, words: readonly [string, string]) => bi(locale, words[0], words[1])
const phaseLabel = (locale: LocaleCode, phase: InplacePhase) => pair(locale, PHASES[phase])
const kindLabel = (locale: LocaleCode, kind: string) => (KINDS[kind] ? pair(locale, KINDS[kind]) : stateLabel(locale, kind))

function passLabel(locale: LocaleCode, pass: InplaceCheck['pass']): string {
  if (pass === 'before') return bi(locale, 'Before the cutover', 'قبل التحويل')
  if (pass === 'after') return bi(locale, 'After the cutover', 'بعد التحويل')
  return bi(locale, 'After the cleanup', 'بعد التنظيف')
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
  return { tone: 'neutral', label: bi(locale, 'Not reached', 'لم تبدأ') }
}

export function checksSummary(locale: LocaleCode, checks: InplaceRunSummary['checks']): string {
  const [p, f, n] = [checks.passed, checks.failed, checks.notProbed].map(v => formatCount(v, locale))
  return bi(locale, `${p} passed, ${f} failed, ${n} not probed`, `نجح ${p}، فشل ${f}، لم يُفحص ${n}`)
}

export function filterMapping(rows: readonly InplaceMapping[], filter: MappingFilter): readonly InplaceMapping[] {
  return rows.filter(row =>
    (!filter.account || row.account === filter.account)
    && (!filter.kind || row.kind === filter.kind)
    && (!filter.state || row.state === filter.state))
}

const removalTarget = (item: InplaceRemoval) => item.path ?? item.package ?? item.unit ?? item.database ?? ''

/** The toast a finished verification, rollback or cleanup job ends with. */
export function jobOutcome(locale: LocaleCode, action: InplaceAction, job: Pick<JobView, 'status' | 'error'>): ToastInput {
  const ok = job.status === 'succeeded'
  const titles: Record<InplaceAction, readonly [string, string, string, string]> = {
    verify: ['The checks ran again', 'أُعيد تشغيل الفحوص', 'The checks did not all pass', 'لم تنجح كل الفحوص'],
    rollback: ['The previous panel is back', 'عادت اللوحة السابقة', 'The rollback did not finish', 'لم يكتمل التراجع'],
    cleanup: ['The old panel was removed', 'أُزيلت اللوحة القديمة', 'The cleanup did not finish', 'لم يكتمل التنظيف'],
  }
  const [en, ar, failedEn, failedAr] = titles[action]
  return ok
    ? { title: bi(locale, en, ar), tone: 'ok' }
    : { title: bi(locale, failedEn, failedAr), description: job.error ?? undefined, tone: 'bad' }
}

function runningNote(locale: LocaleCode, action: InplaceAction): string {
  if (action === 'verify') return bi(locale, 'The checks are running again. This view updates as they end.', 'تعمل الفحوص من جديد. يتحدّث هذا العرض عند انتهائها.')
  if (action === 'rollback') return bi(locale, 'The rollback is running. xPanel stops when the previous panel comes back.', 'التراجع قيد التنفيذ. يتوقف xPanel عند عودة اللوحة السابقة.')
  return bi(locale, 'The cleanup is running. This view updates as each step ends.', 'التنظيف قيد التنفيذ. يتحدّث هذا العرض عند انتهاء كل خطوة.')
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
      header: bi(locale, 'Old panel', 'اللوحة القديمة'),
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
      header: bi(locale, 'Started', 'البدء'),
      cell: run => <Bdi>{formatTimestamp(run.createdAt, locale)}</Bdi>,
      sortValue: run => run.createdAt,
      mobileRole: 'secondary',
    },
    { id: 'phase', header: bi(locale, 'Phase', 'المرحلة'), cell: run => phaseLabel(locale, run.phase) },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      cell: run => <StatusBadge tone={runTone(run.state)} label={stateLabel(locale, run.state)} />,
      mobileRole: 'metric',
    },
    { id: 'checks', header: bi(locale, 'Checks', 'الفحوص'), cell: run => checksSummary(locale, run.checks) },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: run => (
        <Button size="sm" variant={run.id === selectedId ? 'primary' : 'secondary'} onClick={() => onOpen(run.id)}>
          {bi(locale, 'Open', 'فتح')}
        </Button>
      ),
    },
  ]
  return (
    <DataTable
      rows={runs}
      columns={columns}
      getRowId={run => run.id}
      getRowLabel={run => panelLabel(locale, run.panel)}
      searchable={runs.length > 10}
      emptyTitle={bi(locale, 'No in-place migration', 'لا يوجد ترحيل على هذا الخادم')}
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
      header: bi(locale, 'Item', 'العنصر'),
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
      header: bi(locale, 'Old panel', 'اللوحة القديمة'),
      cell: ({ row }) => row.source === null ? '—' : <Bdi className="font-mono wrap-anywhere">{row.source}</Bdi>,
    },
    {
      id: 'xpanel',
      header: 'xPanel',
      cell: ({ row }) => row.xpanel === null ? '—' : <Bdi className="font-mono wrap-anywhere">{row.xpanel}</Bdi>,
    },
    {
      id: 'result',
      header: bi(locale, 'Result', 'النتيجة'),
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
  const any = (en: string, ar: string) => ({ value: '', label: bi(locale, en, ar) })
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
            ariaLabel={bi(locale, 'Account', 'الحساب')}
            value={filter.account}
            onValueChange={account => setFilter(f => ({ ...f, account }))}
            options={[any('All accounts', 'كل الحسابات'), ...accounts.map(a => ({ value: a, label: a, technical: true }))]}
          />
          <Select
            ariaLabel={bi(locale, 'Kind', 'النوع')}
            value={filter.kind}
            onValueChange={kind => setFilter(f => ({ ...f, kind }))}
            options={[any('All kinds', 'كل الأنواع'), ...kinds.map(k => ({ value: k, label: kindLabel(locale, k) }))]}
          />
          <Select
            ariaLabel={bi(locale, 'Result', 'النتيجة')}
            value={filter.state}
            onValueChange={state => setFilter(f => ({ ...f, state }))}
            options={[any('All results', 'كل النتائج'), ...['same', 'converted', 'not-carried'].map(s => ({ value: s, label: stateLabel(locale, s) }))]}
          />
        </>
      }
      emptyTitle={bi(locale, 'No items match', 'لا توجد عناصر مطابقة')}
    />
  )
}

function ChecksTable({ locale, checks }: { readonly locale: LocaleCode; readonly checks: readonly InplaceCheck[] }) {
  const rows = checks.map((check, index) => ({ check, key: `${index}` }))
  const value = (text: string | null) => text === null ? '—' : <Bdi className="font-mono wrap-anywhere">{text}</Bdi>
  const columns: DataTableColumn<{ check: InplaceCheck; key: string }>[] = [
    {
      id: 'check',
      header: bi(locale, 'Check', 'الفحص'),
      cell: ({ check }) => (
        <div className="grid gap-1 min-w-0">
          <Bdi className="font-medium font-mono wrap-anywhere">{check.subject}</Bdi>
          <span className="text-[12px] text-muted">{kindLabel(locale, check.kind)}</span>
        </div>
      ),
      mobileRole: 'primary',
    },
    { id: 'pass', header: bi(locale, 'Pass', 'الجولة'), cell: ({ check }) => passLabel(locale, check.pass) },
    {
      id: 'result',
      header: bi(locale, 'Result', 'النتيجة'),
      cell: ({ check }) => (
        <div className="flex flex-wrap gap-2">
          <StatusBadge tone={CHECK_TONES[check.state]} label={stateLabel(locale, check.state)} />
          {check.critical && <StatusBadge tone="warn" label={bi(locale, 'Critical', 'حرج')} />}
        </div>
      ),
      sortValue: ({ check }) => check.state,
      mobileRole: 'secondary',
    },
    { id: 'before', header: bi(locale, 'Before', 'قبل'), cell: ({ check }) => value(check.before) },
    { id: 'after', header: bi(locale, 'After', 'بعد'), cell: ({ check }) => value(check.after) },
    { id: 'detail', header: bi(locale, 'Detail', 'التفاصيل'), cell: ({ check }) => check.detail ?? '—' },
  ]
  return (
    <DataTable
      rows={rows}
      columns={columns}
      getRowId={entry => entry.key}
      getRowLabel={entry => entry.check.subject}
      searchable={rows.length > 10}
      searchMatcher={({ check }, q) => [check.subject, check.kind, check.detail ?? ''].some(text => text.toLowerCase().includes(q))}
      emptyTitle={bi(locale, 'No checks yet', 'لا توجد فحوص بعد')}
    />
  )
}

function StepsTable({ locale, steps }: { readonly locale: LocaleCode; readonly steps: readonly InplaceStep[] }) {
  const columns: DataTableColumn<InplaceStep>[] = [
    { id: 'seq', header: '#', numeric: true, cell: step => formatCount(step.seq, locale), sortValue: step => step.seq },
    {
      id: 'step',
      header: bi(locale, 'Step', 'الخطوة'),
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
      header: bi(locale, 'State', 'الحالة'),
      cell: step => <StatusBadge tone={STEP_TONES[step.state]} label={stateLabel(locale, step.state)} />,
      mobileRole: 'secondary',
    },
    { id: 'started', header: bi(locale, 'Started', 'البدء'), cell: step => <Bdi>{formatTimestamp(step.startedAt, locale)}</Bdi> },
    { id: 'ended', header: bi(locale, 'Ended', 'الانتهاء'), cell: step => <Bdi>{formatTimestamp(step.endedAt, locale)}</Bdi> },
  ]
  return (
    <DataTable
      rows={steps}
      columns={columns}
      getRowId={step => `${step.seq}`}
      getRowLabel={step => step.name}
      searchable={steps.length > 10}
      searchMatcher={(step, q) => [step.name, step.detail ?? '', step.error ?? ''].some(text => text.toLowerCase().includes(q))}
      emptyTitle={bi(locale, 'No steps yet', 'لا توجد خطوات بعد')}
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
    ? bi(locale, 'Migration of a server with no control panel', 'ترحيل خادم بلا لوحة تحكم')
    : bi(locale, `Migration from ${panelLabel(locale, run.panel)}`, `الترحيل من ${panelLabel(locale, run.panel)}`)
  const facts: readonly (readonly [string, ReactNode])[] = [
    [bi(locale, 'Run', 'التشغيل'), <Bdi className="font-mono wrap-anywhere">{run.id}</Bdi>],
    [bi(locale, 'Started', 'البدء'), <Bdi>{formatTimestamp(run.createdAt, locale)}</Bdi>],
    [bi(locale, 'Last change', 'آخر تغيير'), <Bdi>{formatTimestamp(run.updatedAt, locale)}</Bdi>],
    [bi(locale, 'Accounts', 'الحسابات'), formatCount(run.accounts, locale)],
    [bi(locale, 'Checks', 'الفحوص'), checksSummary(locale, run.checks)],
  ]
  const blocked = [
    !detail.rollback.possible && detail.rollback.reason ? bi(locale, `Rollback: ${detail.rollback.reason}`, `التراجع: ${detail.rollback.reason}`) : null,
    !detail.cleanup.possible && detail.cleanup.reason ? bi(locale, `Cleanup: ${detail.cleanup.reason}`, `التنظيف: ${detail.cleanup.reason}`) : null,
  ].filter((line): line is string => line !== null)

  return (
    <Card>
      <CardHeader
        title={title}
        subtitle={<StatusBadge tone={runTone(run.state)} label={stateLabel(locale, run.state)} />}
        actions={
          <div className="inline-flex flex-wrap gap-2">
            <Button variant="secondary" leadingIcon={<ClipboardCheck className="size-4" aria-hidden="true" />} disabled={locked} onClick={props.onVerify}>
              {bi(locale, 'Verify again', 'إعادة الفحص')}
            </Button>
            <Button variant="secondary" leadingIcon={<Trash2 className="size-4" aria-hidden="true" />} disabled={locked || !detail.cleanup.possible} onClick={props.onReviewCleanup}>
              {bi(locale, 'Review cleanup', 'مراجعة التنظيف')}
            </Button>
            <Button variant="ghost" leadingIcon={<RotateCcw className="size-4 rtl:-scale-x-100" aria-hidden="true" />} disabled={locked || !detail.rollback.possible} onClick={props.onRollback}>
              {bi(locale, 'Roll back', 'تراجع')}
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
        <ol className="flex flex-wrap gap-4 list-none p-0" aria-label={bi(locale, 'Phases', 'المراحل')}>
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
              {bi(locale, 'The cleanup removes', 'يزيل التنظيف')}
            </h3>
            {removals.length === 0 ? (
              <p className="text-sm text-text-2">{bi(locale, 'Nothing is left to remove.', 'لم يبقَ شيء لإزالته.')}</p>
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
                {bi(locale, 'Clean up', 'تنظيف')}
              </Button>
              <Button variant="ghost" disabled={locked} onClick={props.onDismissRemovals}>
                {bi(locale, 'Keep the old panel for now', 'الإبقاء على اللوحة القديمة الآن')}
              </Button>
            </div>
          </section>
        )}
        <Tabs
          defaultValue="mapping"
          items={[
            {
              value: 'mapping',
              label: bi(locale, `Account mapping (${formatCount(detail.mapping.length, locale)})`, `مطابقة الحسابات (${formatCount(detail.mapping.length, locale)})`),
              content: <MappingReport locale={locale} rows={detail.mapping} />,
            },
            {
              value: 'checks',
              label: bi(locale, `Checks (${formatCount(detail.checks.length, locale)})`, `الفحوص (${formatCount(detail.checks.length, locale)})`),
              content: <ChecksTable locale={locale} checks={detail.checks} />,
            },
            {
              value: 'steps',
              label: bi(locale, `Steps (${formatCount(detail.steps.length, locale)})`, `الخطوات (${formatCount(detail.steps.length, locale)})`),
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
  const former = run.panel === 'generic' ? bi(locale, 'the previous setup', 'الإعداد السابق') : panelLabel(locale, run.panel)
  const text = kind === 'cleanup'
    ? {
        title: bi(locale, 'Clean up the old panel', 'تنظيف اللوحة القديمة'),
        description: bi(
          locale,
          `${former} and its quarantine are deleted for good: the folders, packages, services and its own databases listed. The accounts' sites, mail and databases stay. After this the migration can no longer be rolled back.`,
          `يُحذف ${former} وحجره نهائيًا: المجلدات والحزم والخدمات وقواعد بياناته الخاصة المدرجة. تبقى مواقع الحسابات وبريدها وقواعد بياناتها. بعد ذلك لا يمكن التراجع عن الترحيل.`,
        ),
        confirmLabel: bi(locale, 'Clean up', 'تنظيف'),
      }
    : {
        title: bi(locale, 'Roll back this migration', 'التراجع عن هذا الترحيل'),
        description: bi(
          locale,
          `xPanel stops and ${former} comes back as it was before the cutover, with its services and settings. The sites, mail and databases stay where they are. You can migrate this server again later with a new run.`,
          `يتوقف xPanel ويعود ${former} كما كان قبل التحويل بخدماته وإعداداته. تبقى المواقع والبريد وقواعد البيانات في أماكنها. يمكنك ترحيل هذا الخادم لاحقًا بتشغيل جديد.`,
        ),
        confirmLabel: bi(locale, 'Roll back', 'تراجع'),
      }
  return (
    <ConfirmDialog
      reversible={false}
      open={kind !== null}
      onOpenChange={onOpenChange}
      title={text.title}
      description={text.description}
      targetLabel={run.id}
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
  const [job, setJob] = useState<{ readonly id: string; readonly runId: string; readonly action: InplaceAction } | null>(null)
  const [removals, setRemovals] = useState<{ readonly runId: string; readonly items: readonly InplaceRemoval[] } | null>(null)
  const [confirm, setConfirm] = useState<'rollback' | 'cleanup' | null>(null)
  const [busy, setBusy] = useState(false)
  const reloadList = list.reload
  const reloadDetail = detail.reload

  useEffect(() => {
    if (!job) return
    let done = false
    const timer = window.setInterval(() => {
      void (async () => {
        try {
          const res = await apiGet<{ readonly job: JobView }>(`/api/jobs/${encodeURIComponent(job.id)}`)
          if (done) return
          await reloadDetail()
          if (res.job.status === 'queued' || res.job.status === 'running') return
          done = true
          setJob(null)
          await reloadList()
          pushToast(jobOutcome(locale, job.action, res.job))
        } catch {
          // A rollback stops xPanel itself: the view keeps its last reading.
        }
      })()
    }, 3000)
    return () => {
      done = true
      window.clearInterval(timer)
    }
  }, [job, locale, pushToast, reloadDetail, reloadList])

  const start = async (id: string, action: InplaceAction) => {
    const res = action === 'cleanup'
      ? await apiPost<{ readonly job: InplaceJob }>(`${RUNS}/${encodeURIComponent(id)}/cleanup`, { dryRun: false })
      : await apiPost<{ readonly job: InplaceJob }>(`${RUNS}/${encodeURIComponent(id)}/${action}`, {})
    setJob({ id: res.job.id, runId: id, action })
    if (action === 'cleanup') setRemovals(null)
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
      fail(bi(locale, 'The checks did not start', 'لم تبدأ الفحوص'), err)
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
      fail(bi(locale, 'The cleanup could not be listed', 'تعذّر عرض ما يزيله التنظيف'), err)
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
          title={bi(locale, 'In-place migrations', 'الترحيل على الخادم نفسه')}
          subtitle={bi(
            locale,
            'This server became an xPanel server where it stands. Each run keeps its phases, checks and the mapping of every account.',
            'تحوّل هذا الخادم إلى خادم xPanel في مكانه. يحتفظ كل تشغيل بمراحله وفحوصه ومطابقة كل حساب.',
          )}
        />
        <CardBody>
          {listError ? (
            <ErrorState message={listError.message} unknownOutcome={listError.unknownOutcome} onRetry={() => void reloadList()} />
          ) : list.loading && !list.data ? (
            <Skeleton heightClass="h-32" />
          ) : runs.length === 0 ? (
            <p className="text-sm text-text-2">
              <IsolatedText
                text={bi(
                  locale,
                  'No in-place migration has run on this server. One starts from the installer with --migrate-in-place.',
                  'لم يُشغَّل أي ترحيل على هذا الخادم نفسه. يبدأ الترحيل من المثبّت بالخيار --migrate-in-place.',
                )}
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
          <InplaceRunView
            locale={locale}
            detail={shown}
            removals={removals?.runId === shown.run.id ? removals.items : null}
            running={job?.runId === shown.run.id ? job.action : null}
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
