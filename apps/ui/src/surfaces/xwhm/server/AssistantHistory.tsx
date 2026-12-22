import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { AssistantSnapshot, HistoryItem, Proposal } from './assistant.ts'
import { formatTimestamp } from './shared.tsx'
import './messages.ts'

export interface Decision {
  runId: string
  proposalId: string
  approve: boolean
  expectedRevision: string
}

function Payload({ value }: { value: unknown }) {
  return (
    <pre dir="ltr" className="whitespace-pre-wrap wrap-anywhere rounded bg-subtle p-4 text-[13px] max-h-64 overflow-auto" tabIndex={0}>
      {JSON.stringify(value, null, 2)}
    </pre>
  )
}

export function ProposalView({ proposal, onDecision, canApprove = true }: {
  proposal: Proposal
  onDecision?: (approve: boolean) => void
  canApprove?: boolean
}) {
  const { t, locale } = useI18n()
  const tone = proposal.state === 'applied' ? 'ok' : proposal.state === 'failed' ? 'bad' :
    proposal.state === 'rejected' ? 'neutral' : 'warn'
  return (
    <div className="space-y-4 rounded-card border border-line p-4 wrap-anywhere">
      <div className="flex flex-wrap gap-2 items-center">
        <h3 className="font-semibold"><Bdi>{proposal.operation}</Bdi></h3>
        <StatusBadge tone={tone} label={t(`xwhmServer.serverAssistant.proposal.${proposal.state}`)} />
        <StatusBadge tone={proposal.risk === 'destructive' ? 'bad' : 'warn'} label={t(`xwhmServer.serverAssistant.risk.${proposal.risk}`)} />
      </div>
      <p dir="auto">{toAsciiDigits(proposal.reason)}</p>
      <Bdi className="block font-mono">{proposal.method} {proposal.path}</Bdi>
      <Payload value={proposal.arguments} />
      {proposal.decidedBy && <p className="text-muted"><Bdi>{proposal.decidedBy}</Bdi> · <Bdi>{formatTimestamp(proposal.decidedAt, locale)}</Bdi></p>}
      {proposal.state === 'unknown' && <p role="status">{t('xwhmServer.serverAssistant.unknown')}</p>}
      {proposal.result != null && <details><summary className="cursor-pointer">{t('xwhmServer.serverAssistant.result')}</summary><Payload value={proposal.result} /></details>}
      {proposal.recheck != null && <details><summary className="cursor-pointer">{t('xwhmServer.serverAssistant.recheck')}</summary><Payload value={proposal.recheck} /></details>}
      {onDecision && proposal.state === 'pending' && (
        <div className="flex flex-wrap items-center gap-4">
          <Button variant={proposal.risk === 'destructive' ? 'danger' : 'primary'} disabled={!canApprove} onClick={() => onDecision(true)}>
            {t('xwhmServer.serverAssistant.approve')}
          </Button>
          <Button onClick={() => onDecision(false)}>{t('xwhmServer.serverAssistant.reject')}</Button>
        </div>
      )}
    </div>
  )
}

export function PendingChanges({ snapshot, decide }: { snapshot: AssistantSnapshot; decide: (decision: Decision) => Promise<void> }) {
  const { t, locale } = useI18n()
  const [choice, setChoice] = useState<{ decision: Decision; proposal: Proposal } | null>(null)
  const running = snapshot.history.some(item => item.run.status === 'running')
  const pending = snapshot.history.flatMap(item => item.run.proposals.filter(p => p.state === 'pending').map(proposal => ({ item, proposal })))
  if (!pending.length) return <EmptyState title={t('xwhmServer.serverAssistant.noPending')} />
  return (
    <div className="space-y-6">
      {running && <p role="status">{t('xwhmServer.serverAssistant.blocked.running')}</p>}
      {!snapshot.settings.enabled && <p role="status">{t('xwhmServer.serverAssistant.enableApproval')}</p>}
      {pending.map(({ item, proposal }) => (
        <Card key={`${item.id}:${proposal.id}`}>
          <CardHeader title={t(`xwhmServer.serverAssistant.mode.${item.run.mode}`)}
            subtitle={<><Bdi>{item.actor}</Bdi> · <Bdi>{formatTimestamp(item.at, locale)}</Bdi> · <Bdi>{item.id}</Bdi></>} />
          <CardBody>
            <ProposalView proposal={proposal} canApprove={snapshot.settings.enabled} onDecision={running ? undefined : approve => {
              const decision = { runId: item.id, proposalId: proposal.id, approve, expectedRevision: snapshot.revision }
              // Only a destructive or security-sensitive change asks first; the rest act on the click.
              if (approve && (proposal.risk === 'destructive' || proposal.risk === 'sensitive')) setChoice({ proposal, decision })
              else void decide(decision)
            }} />
          </CardBody>
        </Card>
      ))}
      {choice && (
        <ConfirmDialog open onOpenChange={open => { if (!open) setChoice(null) }}
          title={t('xwhmServer.serverAssistant.approve')}
          description={t('xwhmServer.serverAssistant.confirmApply')}
          targetLabel={choice.proposal.operation}
          reversible={false}
          destructive={choice.proposal.risk === 'destructive'}
          onConfirm={() => decide(choice.decision)}
        />
      )}
    </div>
  )
}

export function RunDetails({ item }: { item: HistoryItem }) {
  const { t, locale } = useI18n()
  const { run } = item
  const tone = run.status === 'failed' ? 'bad' : run.status === 'stopped' ? 'warn' : run.status === 'running' ? 'info' : 'ok'
  return (
    <Card>
      <CardHeader title={t(`xwhmServer.serverAssistant.mode.${run.mode}`)} actions={<StatusBadge tone={tone} label={t(`xwhmServer.serverAssistant.status.${run.status}`)} />}
        subtitle={<><Bdi>{item.actor}</Bdi> · <Bdi>{formatTimestamp(item.at, locale)}</Bdi> · <Bdi>{item.id}</Bdi></>} />
      <CardBody className="space-y-6 wrap-anywhere">
        <div className="flex flex-wrap gap-4 text-[13px] text-text-2">
          <Bdi>{run.provider} / {run.model}</Bdi>
          <span>{run.specialties.map(area => t(`xwhmServer.serverAssistant.area.${area}`)).join(' · ')}</span>
          <span>{t('xwhmServer.serverAssistant.steps', { count: formatNumber(run.steps, locale) })}</span>
          <span>{t('xwhmServer.serverAssistant.usage', { input: formatNumber(run.usage.input, locale), output: formatNumber(run.usage.output, locale) })}</span>
        </div>
        {run.stopReason && <p role="status" dir="auto">{toAsciiDigits(run.stopReason)}</p>}
        {run.findings.map((finding, index) => (
          <section key={index} className="space-y-2 border-s-2 border-accent ps-4">
            <div className="flex flex-wrap gap-2 items-center">
              <StatusBadge tone={['high', 'critical'].includes(finding.severity) ? 'bad' : 'warn'} label={t(`xwhmServer.serverAssistant.severity.${finding.severity}`)} />
              <h3 dir="auto" className="font-semibold">{toAsciiDigits(finding.title)}</h3>
              <span dir="auto">{toAsciiDigits(finding.area)}</span>
            </div>
            <p dir="auto">{toAsciiDigits(finding.detail)}</p>
            <p className="font-medium">{t('xwhmServer.serverAssistant.recommendation')}</p>
            <p dir="auto">{toAsciiDigits(finding.recommendation)}</p>
            {finding.evidence.length > 0 && <p>{t('xwhmServer.serverAssistant.evidence')} <Bdi>{finding.evidence.join(', ')}</Bdi></p>}
          </section>
        ))}
        {run.events.length > 0 && <ol className="space-y-4">
          {run.events.map(({ kind, text, at, call }, index) => (
            <li key={index} className="space-y-2">
              <div className="flex flex-wrap items-center gap-2 text-[13px] text-muted">
                <strong>{t(`xwhmServer.serverAssistant.event.${kind}`)}</strong><Bdi>{formatTimestamp(at, locale)}</Bdi>
              </div>
              {text && <p className="whitespace-pre-wrap" dir="auto">{toAsciiDigits(text)}</p>}
              {call && (
                <details>
                  <summary className="cursor-pointer">
                    <Bdi>{call.id} · {call.operation ?? call.tool}</Bdi> · {t(`xwhmServer.serverAssistant.outcome.${call.outcome}`)} <Bdi>{call.status}</Bdi>
                  </summary>
                  <Payload value={call.arguments} />
                  <p dir="auto" className="whitespace-pre-wrap">{toAsciiDigits(call.output)}</p>
                </details>
              )}
            </li>
          ))}
        </ol>}
        {run.proposals.map(proposal => <ProposalView key={proposal.id} proposal={proposal} />)}
      </CardBody>
    </Card>
  )
}

export function AssistantHistory({ history, initialId }: { history: HistoryItem[]; initialId: string }) {
  const { t, locale } = useI18n()
  const [selected, setSelected] = useState(initialId)
  const item = history.find(entry => entry.id === selected) ?? history[0]
  if (!item) return <EmptyState title={t('xwhmServer.serverAssistant.noHistory')} description={t('xwhmServer.serverAssistant.firstTask')} />
  return (
    <div className="space-y-4">
      <Field label={t('xwhmServer.serverAssistant.pickRun')}>
        {({ id }) => <Select id={id} value={item.id} onValueChange={setSelected} options={history.map(entry => ({
          value: entry.id,
          label: [formatTimestamp(entry.at, locale), t(`xwhmServer.serverAssistant.mode.${entry.run.mode}`), t(`xwhmServer.serverAssistant.status.${entry.run.status}`)].join(' · '),
        }))} />}
      </Field>
      <RunDetails item={item} />
    </div>
  )
}
