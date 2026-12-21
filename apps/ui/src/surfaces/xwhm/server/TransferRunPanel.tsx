import { RotateCcw, Square } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiPatch } from '../../../lib/api-client.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { formatBytes, formatDuration, formatPercent } from '../../../lib/formatters.ts'
import { bi, extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'
import type { TransferAccountProgress, TransferRevertImpact, TransferSessionEntry, TransferVerification } from './TransferSessionWizard.tsx'

// Final states of a run; a session in one of them can be removed.
export const TRANSFER_FINAL_STATES = ['completed', 'failed', 'cancelled']

/** The copied share of a package and, from the speed so far, the seconds left. */
export function copyProgress(
  progress: { readonly bytes?: number; readonly copied?: number; readonly phaseStartedAt?: string } | null,
  now = Date.now(),
): { share: number; secondsLeft: number | null } | null {
  if (!progress?.bytes || progress.copied === undefined) return null
  const share = Math.min(progress.copied / progress.bytes, 1)
  const elapsed = progress.phaseStartedAt ? (now - Date.parse(progress.phaseStartedAt)) / 1000 : NaN
  const secondsLeft = progress.copied > 0 && elapsed > 0
    ? Math.round((elapsed * (progress.bytes - progress.copied)) / progress.copied)
    : null
  return { share, secondsLeft }
}

export function sessionStateTone(state: string): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' {
  if (state === 'completed') return 'ok'
  if (state === 'failed') return 'bad'
  if (state === 'applying') return 'warn'
  if (state === 'cancelled') return 'neutral'
  return 'info'
}

function checkTone(state: string): 'ok' | 'warn' | 'bad' | 'neutral' {
  if (state === 'passed') return 'ok'
  if (state === 'failed') return 'bad'
  if (state === 'differs') return 'warn'
  return 'neutral'
}

function checkName(locale: LocaleCode, name: string): string {
  switch (name) {
    case 'files': return bi(locale, 'Files', 'الملفات')
    case 'databases': return bi(locale, 'Databases', 'قواعد البيانات')
    case 'mail': return bi(locale, 'Mail', 'البريد')
    case 'dns': return 'DNS'
    case 'web': return bi(locale, 'Website', 'الموقع')
    default: return name
  }
}

function Verification({ locale, verification }: { readonly locale: LocaleCode; readonly verification: TransferVerification }) {
  const web = verification.webCoverage
  return (
    <ul className="space-y-1 p-0 list-none text-[12px]">
      {web && web.total > 0 && (
        <li className="text-text-2">
          {bi(locale, 'Sites checked', 'المواقع المفحوصة')} <Bdi>{`${web.probed}/${web.total}`}</Bdi>
          {' · '}{bi(locale, 'Matched', 'المتطابقة')} <Bdi>{web.passed}</Bdi>
        </li>
      )}
      {verification.checks.map((c, i) => (
        <li key={c.name + i} className="flex flex-wrap items-center gap-2">
          <StatusBadge tone={checkTone(c.state)} label={`${checkName(locale, c.name)}: ${stateLabel(locale, c.state)}`} />
          <span className="text-text-2">{c.detail}</span>
        </li>
      ))}
    </ul>
  )
}

/** What happened to one account, earlier attempts included. */
function AccountLog({ locale, steps }: { readonly locale: LocaleCode; readonly steps: NonNullable<TransferAccountProgress['history']> }) {
  return (
    <details className="text-[12px]">
      <summary className="cursor-pointer text-accent">
        {bi(locale, 'Log', 'السجل')} <Bdi>{formatCount(steps.length, locale)}</Bdi>
      </summary>
      <ol className="mt-2 space-y-1 p-0 list-none">
        {steps.map((s, i) => (
          <li key={s.at + i}>
            <span className="text-muted"><Bdi>{formatTimestamp(s.at, locale)}</Bdi></span>
            {' · '}{stateLabel(locale, s.phase)}
            {s.error && <p className="text-bad">{s.error}</p>}
          </li>
        ))}
      </ol>
    </details>
  )
}

interface TransferRunPanelProps {
  readonly entry: TransferSessionEntry
  readonly locale: LocaleCode
  readonly onChanged: () => Promise<void>
}

/** One run as it moves: each account's phase, what was copied and checked, with stop, retry and revert. */
export function TransferRunPanel({ entry, locale, onChanged }: TransferRunPanelProps) {
  const { pushToast } = useToast()
  const { session, summary } = entry
  const [busy, setBusy] = useState(false)
  const [revertPreview, setRevertPreview] = useState<TransferRevertImpact | null>(null)
  const errorTitle = bi(locale, 'The action was not done', 'لم يُنفَّذ الإجراء')

  const act = async (body: Record<string, unknown>, done: string) => {
    setBusy(true)
    try {
      await apiPatch(`/api/transfers/sessions/${session.id}`, body)
      pushToast({ title: done, tone: 'ok' })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: errorTitle, description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setBusy(false)
      await onChanged()
    }
  }

  // A revert is confirmed against the preview of what it drops, observed now.
  const previewRevert = async (account: string) => {
    setBusy(true)
    try {
      const res = await apiPatch<{ preview: TransferRevertImpact }>(`/api/transfers/sessions/${session.id}`, { action: 'revert-preview', account })
      setRevertPreview(res.preview)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: errorTitle, description: info.message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  const describeImpact = (impact: TransferRevertImpact): string => {
    const unknown = bi(locale, 'unknown', 'غير معروف')
    const mail = impact.mail === 'unknown' ? unknown : formatCount(impact.mail.reduce((n, m) => n + m.messages, 0), locale)
    const files = impact.files === 'unknown' ? unknown : formatCount(impact.files, locale)
    const zones = impact.zones === 'unknown' ? unknown : `${formatCount(impact.zones.changed, locale)} / ${formatCount(impact.zones.total, locale)}`
    const edge = impact.edgeNotCarriedBack === 'unknown' ? unknown : impact.edgeNotCarriedBack.join(', ') || '—'
    return bi(
      locale,
      `The source resumes service with its prior zones. The destination copy moves to Account trash. New data stays there. Changes since cutover include mail messages ${mail}; other files ${files}; databases on the copy ${formatCount(impact.databases.onCopy, locale)} (changes unknown); zones changed ${zones}; edge settings saved ${edge}.`,
      `يعود المصدر لخدمة الحساب بمناطقه كما كانت عند التحويل، وتنتقل نسخة الوجهة إلى سلة الحسابات. تبقى التغييرات الجديدة هناك. تشمل التغييرات منذ التحويل رسائل البريد ${mail}؛ ملفات أخرى ${files}؛ قواعد البيانات على النسخة ${formatCount(impact.databases.onCopy, locale)} (تغييراتها غير معروفة)؛ مناطق تغيّرت ${zones}؛ إعدادات الحافة المحفوظة ${edge}.`,
    )
  }

  const rows = useMemo(() => {
    const progress = session.progress ?? {}
    const results = session.results ?? {}
    return [...new Set([...Object.keys(progress), ...Object.keys(results)])].sort().map(source => ({
      source,
      progress: progress[source] ?? null,
      result: results[source] ?? null,
    }))
  }, [session.progress, session.results])

  const counts = useMemo(() => {
    const phases = rows.map(r => r.progress?.phase ?? 'pending')
    return {
      done: phases.filter(p => p === 'done').length,
      failed: phases.filter(p => p === 'failed').length,
      total: rows.length,
    }
  }, [rows])
  const left = counts.total - counts.done
  // What the run did about PHP versions this server lacked; a retry repeats a line, shown once.
  const phpNotes = useMemo(
    () => [...new Set((session.log ?? []).filter(e => e.event === 'php').map(e => e.detail))],
    [session.log],
  )
  const recovery = rows.some(row => row.result?.recoveryRequired && (row.progress?.phase === 'done' || row.progress?.phase === 'failed'))
  const canRetry = !recovery && (session.state === 'failed' || session.state === 'cancelled') && left > 0 && entry.digest !== null

  const columns: DataTableColumn<(typeof rows)[number]>[] = [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (
        <div>
          <div className="font-mono font-medium"><Bdi>{row.source}</Bdi></div>
          {row.progress && row.progress.targetUsername !== row.source && (
            <div className="text-[12px] text-muted font-mono"><Bdi>{`→ ${row.progress.targetUsername}`}</Bdi></div>
          )}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'phase',
      header: bi(locale, 'Phase', 'المرحلة'),
      cell: row => {
        const phase = row.progress?.phase ?? 'pending'
        const tone = row.progress?.error || row.result?.rollbackFailed ? 'bad' : row.result?.rolledBack ? 'warn' : phase === 'done' ? 'ok' : 'info'
        const size = row.progress?.bytes !== undefined ? formatBytes(row.progress.bytes, locale) : null
        const since = row.progress?.phaseStartedAt && phase !== 'done' && phase !== 'failed'
          ? formatTimestamp(row.progress.phaseStartedAt, locale)
          : null
        const copy = phase === 'copying' ? copyProgress(row.progress) : null
        return (
          <div className="space-y-1">
            <StatusBadge tone={tone} label={stateLabel(locale, phase)} />
            {(size || since) && (
              <p className="text-[12px] text-muted">
                {size && <Bdi>{size}</Bdi>}
                {size && since && ' · '}
                {since && <>{bi(locale, 'Since', 'منذ')} <Bdi>{since}</Bdi></>}
              </p>
            )}
            {copy && (
              <p className="text-[12px] text-muted">
                <Bdi>{formatPercent(copy.share * 100, locale)}</Bdi>
                {copy.secondsLeft !== null && (
                  <> · {bi(locale, 'About', 'حوالي')} <Bdi>{formatDuration(copy.secondsLeft, locale)}</Bdi> {bi(locale, 'left', 'متبقية')}</>
                )}
              </p>
            )}
            {row.result?.recoveryRequired && (phase === 'done' || phase === 'failed') ? (
              <p className="text-[12px] text-bad">
                {phase === 'done'
                  ? bi(locale, 'Reversal incomplete. Check both servers.', 'لم يكتمل التراجع. افحص الخادمين.')
                  : row.result.sourceRevertConfirmed
                    ? bi(locale, 'The source confirmed reversal. Review the retained copy.', 'أكّد المصدر التراجع. راجع النسخة المحفوظة في الوجهة.')
                    : bi(locale, 'Source reversal unconfirmed. The destination copy was kept.', 'لم يتأكد التراجع في المصدر. احتفظنا بنسخة الوجهة.')}
              </p>
            ) : row.progress?.error && <p className="text-[12px] text-bad">{row.progress.error}</p>}
            {(row.result?.rolledBack || row.result?.rollbackFailed) && (
              <p className="text-[12px] text-muted">
                {row.result.rollbackFailed
                  ? bi(locale, 'Rollback failed: check the account by hand', 'فشل التراجع: افحص الحساب يدوياً')
                  : bi(locale, 'Rolled back', 'تم التراجع')}
              </p>
            )}
            {row.result?.live && !row.result.recoveryRequired && (
              <p className="text-[12px] text-muted">
                {row.result.live.revertedAt
                  ? <>{bi(locale, 'Cutover reverted', 'تم التراجع عن التحويل')} <Bdi>{formatTimestamp(row.result.live.revertedAt, locale)}</Bdi></>
                  : <>{bi(locale, 'Cut over', 'تم التحويل')} <Bdi>{formatTimestamp(row.result.live.cutoverAt, locale)}</Bdi></>}
              </p>
            )}
            {row.result?.live && !row.result.recoveryRequired && !row.result.live.revertedAt && (
              <Button size="sm" variant="secondary" disabled={busy} onClick={() => void previewRevert(row.source)}>
                {bi(locale, 'Revert cutover', 'التراجع عن التحويل')}
              </Button>
            )}
            {row.progress?.history && row.progress.history.length > 0 && (
              <AccountLog locale={locale} steps={row.progress.history} />
            )}
          </div>
        )
      },
      mobileRole: 'metric',
    },
    {
      id: 'copied',
      header: bi(locale, 'Copied', 'المنسوخ'),
      cell: row => row.result?.domains ? (
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-[12px]">
          <dt className="text-muted">{bi(locale, 'Domains', 'النطاقات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.domains.length, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Databases', 'قواعد البيانات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databases?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Database users', 'مستخدمو قواعد البيانات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databaseUsers ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Mailboxes', 'صناديق البريد')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.mailboxes ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'DNS zones', 'مناطق DNS')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.zones?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Cron jobs', 'مهام Cron')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.cronJobs ?? 0, locale)}</dd>
        </dl>
      ) : '—',
      mobileRole: 'secondary',
    },
    {
      id: 'checks',
      header: bi(locale, 'Checked here', 'التحقق هنا'),
      cell: row => row.result?.verification
        ? <Verification locale={locale} verification={row.result.verification} />
        : '—',
    },
    {
      id: 'dropped',
      header: bi(locale, 'Not copied', 'لم يُنسخ'),
      cell: row => row.result?.droppedDomains?.length ? (
        <ul className="space-y-1 text-[12px] font-mono">
          {row.result.droppedDomains.map(d => <li key={d}><Bdi>{d}</Bdi></li>)}
        </ul>
      ) : '—',
      mobileRole: 'secondary',
    },
  ]

  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Transfer progress', 'تقدّم النقل')}
        subtitle={<Bdi>{summary.source || session.id}</Bdi>}
        actions={
          <div className="inline-flex flex-wrap items-center gap-2">
            <StatusBadge tone={sessionStateTone(session.state)} label={stateLabel(locale, session.state)} />
            {session.state === 'applying' && (
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Square className="size-4" />}
                disabled={busy}
                onClick={() => void act({ action: 'stop', expectedRevision: entry.revision }, bi(locale, 'Stop requested', 'طُلب الإيقاف'))}
              >
                {bi(locale, 'Stop after the current account', 'إيقاف بعد الحساب الحالي')}
              </Button>
            )}
            {canRetry && (
              <Button
                variant="primary"
                size="sm"
                leadingIcon={<RotateCcw className="size-4" />}
                loading={busy}
                disabled={busy}
                onClick={() => void act(
                  { action: 'retry', expectedRevision: entry.revision, digest: entry.digest },
                  bi(locale, 'Retry started', 'بدأت إعادة المحاولة'),
                )}
              >
                {bi(locale, `Retry the accounts not moved (${left})`, `إعادة محاولة الحسابات غير المنقولة (${formatCount(left, locale)})`)}
              </Button>
            )}
          </div>
        }
      />
      <CardBody className="space-y-4">
        <p role="status" className="text-sm text-text-2 tabular-nums">
          {bi(
            locale,
            `Accounts moved: ${counts.done} of ${counts.total}${counts.failed ? `; failed: ${counts.failed}` : ''}.`,
            `الحسابات المنقولة: ${formatCount(counts.done, locale)} من ${formatCount(counts.total, locale)}${counts.failed ? `؛ الفاشلة: ${formatCount(counts.failed, locale)}` : ''}.`,
          )}
          {session.state === 'applying' && ` ${bi(locale, 'This view updates as each account moves.', 'يتحدّث هذا العرض مع نقل كل حساب.')}`}
        </p>
        {phpNotes.length > 0 && (
          <ul className="space-y-1 p-0 list-none text-sm text-text-2">
            {phpNotes.map(note => <li key={note}>{note}</li>)}
          </ul>
        )}
        {recovery ? (
          <ErrorState message={bi(locale,
            'Retry is blocked. DNS or mail may still point to the destination. Check both servers for new messages and data before starting a new transfer.',
            'إعادة المحاولة غير متاحة. قد تظل سجلات DNS أو حركة البريد موجّهة إلى الوجهة. افحص الرسائل والبيانات الجديدة على الخادمين قبل بدء نقل جديد.',
          )} />
        ) : session.error && TRANSFER_FINAL_STATES.includes(session.state) && <ErrorState message={session.error} />}
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={r => r.source}
          getRowLabel={r => r.source}
          searchable={rows.length > 10}
          emptyTitle={bi(locale, 'Nothing has run yet', 'لم يُشغَّل شيء بعد')}
          emptyDescription={bi(
            locale,
            'Run a reviewed session to copy its accounts. Each account shows its phase and what was copied.',
            'شغّل جلسة تمت مراجعتها لنسخ حساباتها. يظهر لكل حساب مرحلته وما نُسخ منه.',
          )}
        />
      </CardBody>
      <ConfirmDialog
        open={revertPreview !== null}
        onOpenChange={(open) => { if (!open) setRevertPreview(null) }}
        title={bi(locale, 'Revert cutover', 'التراجع عن التحويل')}
        description={revertPreview ? describeImpact(revertPreview) : ''}
        targetLabel={revertPreview?.destination}
        confirmLabel={bi(locale, 'Revert', 'تراجع')}
        destructive
        onConfirm={async () => {
          if (!revertPreview) return
          await act(
            { action: 'revert', account: revertPreview.account, confirmation: revertPreview.digest },
            bi(locale, 'Cutover reverted', 'تم التراجع عن التحويل'),
          )
        }}
      />
    </Card>
  )
}
