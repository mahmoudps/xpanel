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
import { formatBytes } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { ProgressMeter } from '../../../components/ProgressMeter.tsx'
import { extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'
import type { TransferAccountProgress, TransferRevertImpact, TransferSessionEntry, TransferVerification } from './TransferSessionWizard.tsx'
import './messages.ts'

// Final states of a run; a session in one of them can be removed.
export const TRANSFER_FINAL_STATES = ['completed', 'failed', 'cancelled']

// An account between its first and its final phase; its meter shows above the table.
const moving = (progress: TransferAccountProgress | null): boolean =>
  Boolean(progress && !['pending', 'done', 'failed'].includes(progress.phase))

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
    case 'files': return translate(locale, 'xwhmServer.transferRunPanel.files')
    case 'databases': return translate(locale, 'xwhmServer.common.databases')
    case 'mail': return translate(locale, 'xwhmServer.transferRunPanel.mail')
    case 'dns': return 'DNS'
    case 'web': return translate(locale, 'xwhmServer.transferRunPanel.website')
    default: return name
  }
}

function Verification({ locale, verification }: { readonly locale: LocaleCode; readonly verification: TransferVerification }) {
  const web = verification.webCoverage
  return (
    <ul className="space-y-1 p-0 list-none text-[12px]">
      {web && web.total > 0 && (
        <li className="text-text-2">
          {translate(locale, 'xwhmServer.transferRunPanel.sitesChecked')} <Bdi>{`${web.probed}/${web.total}`}</Bdi>
          {' · '}{translate(locale, 'xwhmServer.transferRunPanel.matched')} <Bdi>{web.passed}</Bdi>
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
        {translate(locale, 'xwhmServer.transferRunPanel.log')} <Bdi>{formatCount(steps.length, locale)}</Bdi>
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
  const { t } = useI18n()
  const { session, summary } = entry
  const [busy, setBusy] = useState(false)
  const [revertPreview, setRevertPreview] = useState<TransferRevertImpact | null>(null)
  const errorTitle = translate(locale, 'xwhmServer.transferRunPanel.actionNotDone')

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
    const unknown = translate(locale, 'xwhmServer.transferRunPanel.unknown')
    const mail = impact.mail === 'unknown' ? unknown : formatCount(impact.mail.reduce((n, m) => n + m.messages, 0), locale)
    const files = impact.files === 'unknown' ? unknown : formatCount(impact.files, locale)
    const zones = impact.zones === 'unknown' ? unknown : `${formatCount(impact.zones.changed, locale)} / ${formatCount(impact.zones.total, locale)}`
    const edge = impact.edgeNotCarriedBack === 'unknown' ? unknown : impact.edgeNotCarriedBack.join(', ') || '—'
    return translate(locale, 'xwhmServer.transferRunPanel.sourceResumesServicePriorZones', { mail, files, onCopy: formatCount(impact.databases.onCopy, locale), zones, edge })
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
      header: translate(locale, 'xwhmServer.common.account'),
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
      header: translate(locale, 'xwhmServer.common.phase'),
      cell: row => {
        const phase = row.progress?.phase ?? 'pending'
        const tone = row.progress?.error || row.result?.rollbackFailed ? 'bad' : row.result?.rolledBack ? 'warn' : phase === 'done' ? 'ok' : 'info'
        const size = row.progress?.bytes !== undefined ? formatBytes(row.progress.bytes, locale) : null
        const since = row.progress?.phaseStartedAt && phase !== 'done' && phase !== 'failed'
          ? formatTimestamp(row.progress.phaseStartedAt, locale)
          : null
        return (
          <div className="space-y-1">
            <StatusBadge tone={tone} label={stateLabel(locale, phase)} />
            {(size || since) && (
              <p className="text-[12px] text-muted">
                {size && <Bdi>{size}</Bdi>}
                {size && since && ' · '}
                {since && <>{translate(locale, 'xwhmServer.transferRunPanel.since')} <Bdi>{since}</Bdi></>}
              </p>
            )}
            {row.result?.recoveryRequired && (phase === 'done' || phase === 'failed') ? (
              <p className="text-[12px] text-bad">
                {phase === 'done'
                  ? translate(locale, 'xwhmServer.transferRunPanel.reversalIncompleteCheckBothServers')
                  : row.result.sourceRevertConfirmed
                    ? translate(locale, 'xwhmServer.transferRunPanel.sourceConfirmedReversalReviewRetained')
                    : translate(locale, 'xwhmServer.transferRunPanel.sourceReversalUnconfirmedDestinationCopy')}
              </p>
            ) : row.progress?.error && <p className="text-[12px] text-bad">{row.progress.error}</p>}
            {(row.result?.rolledBack || row.result?.rollbackFailed) && (
              <p className="text-[12px] text-muted">
                {row.result.rollbackFailed
                  ? translate(locale, 'xwhmServer.transferRunPanel.rollbackFailedCheckAccountHand')
                  : translate(locale, 'xwhmServer.transferRunPanel.rolledBack')}
              </p>
            )}
            {row.result?.live && !row.result.recoveryRequired && (
              <p className="text-[12px] text-muted">
                {row.result.live.revertedAt
                  ? <>{translate(locale, 'xwhmServer.transferRunPanel.cutoverReverted')} <Bdi>{formatTimestamp(row.result.live.revertedAt, locale)}</Bdi></>
                  : <>{translate(locale, 'xwhmServer.transferRunPanel.cutOver')} <Bdi>{formatTimestamp(row.result.live.cutoverAt, locale)}</Bdi></>}
              </p>
            )}
            {row.result?.live && !row.result.recoveryRequired && !row.result.live.revertedAt && (
              <Button size="sm" variant="secondary" disabled={busy} onClick={() => void previewRevert(row.source)}>
                {translate(locale, 'xwhmServer.transferRunPanel.revertCutover')}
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
      header: translate(locale, 'xwhmServer.transferRunPanel.copied'),
      cell: row => row.result?.domains ? (
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-[12px]">
          <dt className="text-muted">{translate(locale, 'xwhmServer.common.domains')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.domains.length, locale)}</dd>
          <dt className="text-muted">{translate(locale, 'xwhmServer.common.databases')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databases?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{translate(locale, 'xwhmServer.transferRunPanel.databaseUsers')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databaseUsers ?? 0, locale)}</dd>
          <dt className="text-muted">{translate(locale, 'xwhmServer.common.mailboxes')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.mailboxes ?? 0, locale)}</dd>
          <dt className="text-muted">{translate(locale, 'xwhmServer.common.dnsZones')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.zones?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{translate(locale, 'xwhmServer.transferRunPanel.cronJobs')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.cronJobs ?? 0, locale)}</dd>
        </dl>
      ) : '—',
      mobileRole: 'secondary',
    },
    {
      id: 'checks',
      header: translate(locale, 'xwhmServer.transferRunPanel.checkedHere'),
      cell: row => row.result?.verification
        ? <Verification locale={locale} verification={row.result.verification} />
        : '—',
    },
    {
      id: 'dropped',
      header: translate(locale, 'xwhmServer.transferRunPanel.notCopied'),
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
        title={translate(locale, 'xwhmServer.transferRunPanel.transferProgress')}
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
                onClick={() => void act({ action: 'stop', expectedRevision: entry.revision }, translate(locale, 'xwhmServer.common.stopRequested'))}
              >
                {translate(locale, 'xwhmServer.transferRunPanel.stopAfterCurrentAccount')}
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
                  translate(locale, 'xwhmServer.transferRunPanel.retryStarted'),
                )}
              >
                {translate(locale, 'xwhmServer.transferRunPanel.retryAccountsNotMovedLeft', { left: formatCount(left, locale) })}
              </Button>
            )}
          </div>
        }
      />
      <CardBody className="space-y-4">
        <p role="status" className="text-sm text-text-2 tabular-nums">
          {translate(locale, counts.failed ? 'xwhmServer.transferRunPanel.accountsMovedFailed' : 'xwhmServer.transferRunPanel.accountsMoved', {
            done: formatCount(counts.done, locale),
            total: formatCount(counts.total, locale),
            failed: formatCount(counts.failed, locale),
          })}
          {session.state === 'applying' && ` ${translate(locale, 'xwhmServer.transferRunPanel.viewUpdatesEachAccountMoves')}`}
        </p>
        {phpNotes.length > 0 && (
          <ul className="space-y-1 p-0 list-none text-sm text-text-2">
            {phpNotes.map(note => <li key={note}>{note}</li>)}
          </ul>
        )}
        {recovery ? (
          <ErrorState message={translate(locale, 'xwhmServer.transferRunPanel.retryBlockedDnsMailMay')} />
        ) : session.error && TRANSFER_FINAL_STATES.includes(session.state) && <ErrorState message={session.error} />}
        {rows.filter(row => moving(row.progress)).map(row => (
          <ProgressMeter
            key={row.source}
            title={t('progress.kind.transfer_account', { account: `\u2068${row.source}\u2069` })}
            status="running"
            meter={row.progress?.meter ?? null}
          />
        ))}
        <DataTable
          rows={rows}
          columns={columns}
          getRowId={r => r.source}
          getRowLabel={r => r.source}
          searchable={rows.length > 10}
          emptyTitle={translate(locale, 'xwhmServer.transferRunPanel.nothingHasRunYet')}
          emptyDescription={translate(locale, 'xwhmServer.transferRunPanel.runReviewedSessionCopyAccounts')}
        />
      </CardBody>
      <ConfirmDialog
        reversible={false}
        open={revertPreview !== null}
        onOpenChange={(open) => { if (!open) setRevertPreview(null) }}
        title={translate(locale, 'xwhmServer.transferRunPanel.revertCutover')}
        description={revertPreview ? describeImpact(revertPreview) : ''}
        targetLabel={revertPreview?.destination ?? ''}
        confirmLabel={translate(locale, 'xwhmServer.transferRunPanel.revert')}
        destructive
        onConfirm={async () => {
          if (!revertPreview) return
          await act(
            { action: 'revert', account: revertPreview.account, confirmation: revertPreview.digest },
            translate(locale, 'xwhmServer.transferRunPanel.cutoverReverted'),
          )
        }}
      />
    </Card>
  )
}
