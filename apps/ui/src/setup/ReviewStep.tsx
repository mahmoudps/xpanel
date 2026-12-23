import { CheckCircle2, ChevronDown, ClipboardCheck, FlaskConical, Pencil, Rocket, SquareTerminal, XCircle } from 'lucide-react'
import { useEffect, useState, type ReactNode } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { CodeBlock } from '../components/CodeBlock.tsx'
import { StatusBadge } from '../components/StatusBadge.tsx'
import { formatBytes, formatDuration } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { setupApi, SetupError, type Choices, type LogLine, type Run, type RunKind, type Survey } from './api.ts'
import { SERVICES } from './ServicesStep.tsx'
import { StepCard } from './StepCard.tsx'
import { Terminal } from './Terminal.tsx'

await loadNamespace('setup')

/** Everything chosen, read-only, with a way back to each part; a trial run that changes nothing is optional. */
export function ReviewStep({ survey, choices, plan, lines, onEdit, onStart, onBack }: {
  readonly survey: Survey
  readonly choices: Choices
  readonly plan: Run | null
  readonly lines: readonly LogLine[]
  readonly onEdit: (step: number) => void
  readonly onStart: (kind: RunKind) => Promise<void>
  readonly onBack: () => void
}) {
  const { t, locale } = useI18n()
  const [command, setCommand] = useState<string | null>(null)
  const [refusal, setRefusal] = useState<string | null>(null)
  const [starting, setStarting] = useState<RunKind | null>(null)
  useEffect(() => {
    let current = true
    setRefusal(null)
    setupApi.review(choices).then(
      answer => { if (current) setCommand(answer.command) },
      (error: unknown) => { if (current) { setCommand(null); setRefusal(error instanceof SetupError && error.message ? error.message : t('setup.review.unread')) } },
    )
    return () => { current = false }
  }, [choices, t])
  const start = (kind: RunKind) => {
    if (starting) return
    setStarting(kind)
    setRefusal(null)
    onStart(kind).catch((error: unknown) => setRefusal(error instanceof SetupError && error.message ? error.message : t('setup.review.unread'))).finally(() => setStarting(null))
  }
  const trying = plan?.state === 'running'

  const parts: readonly { readonly id: string; readonly step: number; readonly rows: readonly (readonly [string, ReactNode])[] }[] = [
    { id: 'server', step: 0, rows: [
      ['system', <Bdi key="s">{survey.system}</Bdi>],
      ['address', <Bdi key="a">{survey.addresses[0] ?? '—'}</Bdi>],
      ['disk', <Bdi key="d">{formatBytes(survey.diskFreeBytes, locale)}</Bdi>],
    ] },
    { id: 'name', step: 1, rows: [
      ['xpanel', <Bdi key="x" className="font-mono">{`https://${choices.hostname}:2083`}</Bdi>],
      ['xwhm', <Bdi key="w" className="font-mono">{`https://whm.${choices.hostname}:2087`}</Bdi>],
      ['xmail', <Bdi key="m" className="font-mono">{`https://mail.${choices.hostname}:2096`}</Bdi>],
      ['certificate', choices.certificate ? <span key="c">{t('setup.summary.certificateNow')} · <Bdi>{choices.email}</Bdi></span> : t('setup.summary.certificateLater')],
    ] },
    { id: 'services', step: 2, rows: [
      ...SERVICES.map(({ id }) => [id, choices[id] && !survey.unavailable.includes(id)
        ? <StatusBadge key={id} tone="ok" label={t('setup.review.installed')} />
        : <StatusBadge key={id} label={t('setup.review.left')} />] as const),
      ['php', <Bdi key="p">{choices.php}</Bdi>],
    ] },
  ]

  return (
    <StepCard
      icon={ClipboardCheck}
      title={t('setup.review.title')}
      text={t('setup.review.text')}
      onBack={onBack}
      onNext={trying ? undefined : () => start('install')}
      nextLabel={t('setup.review.install')}
      nextIcon={<Rocket className="size-4" />}
      busy={starting === 'install'}
      aside={<Button loading={starting === 'plan' || trying} onClick={() => start('plan')} leadingIcon={<FlaskConical className="size-4" />}>{t(trying ? 'setup.review.trying' : 'setup.review.try')}</Button>}
    >
      <div className="space-y-6">
        {parts.map(part => (
          <section key={part.id} aria-labelledby={`setup-review-${part.id}`} className="rounded-control border border-line">
            <header className="flex items-center gap-3 border-b border-line bg-subtle px-4 py-1">
              <h3 id={`setup-review-${part.id}`} className="text-[14px] leading-(--ds-lh-14) font-semibold">{t(`setup.steps.${part.id}`)}</h3>
              <Button className="ms-auto" size="sm" variant="ghost" onClick={() => onEdit(part.step)} leadingIcon={<Pencil className="size-4" />} aria-label={`${t('common.edit')} — ${t(`setup.steps.${part.id}`)}`}>{t('common.edit')}</Button>
            </header>
            <dl className="grid gap-4 p-4 sm:grid-cols-2 lg:grid-cols-3">
              {part.rows.map(([id, value]) => (
                <div key={id} className="min-w-0 space-y-2 wrap-anywhere">
                  <dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t(part.id === 'services' && id !== 'php' ? `setup.services.${id}.name` : `setup.summary.${id}`)}</dt>
                  <dd className="text-[14px] leading-(--ds-lh-14) font-medium">{value}</dd>
                </div>
              ))}
            </dl>
          </section>
        ))}

        {refusal && <p role="alert" className="rounded-control border border-bad-line bg-bad-soft p-4 text-[14px] leading-(--ds-lh-14) text-bad"><bdi>{refusal}</bdi></p>}

        {plan && (
          <section className="space-y-4" aria-labelledby="setup-trial">
            <div role="status" className={`flex items-start gap-3 rounded-control border p-4 ${plan.state === 'failed' ? 'border-bad-line bg-bad-soft' : plan.state === 'succeeded' ? 'border-ok-line bg-ok-soft' : 'border-info-line bg-info-soft'}`}>
              {plan.state === 'failed' ? <XCircle className="mt-0.5 size-5 shrink-0 text-bad" aria-hidden="true" /> : plan.state === 'succeeded' ? <CheckCircle2 className="mt-0.5 size-5 shrink-0 text-ok" aria-hidden="true" /> : <FlaskConical className="mt-0.5 size-5 shrink-0 text-info" aria-hidden="true" />}
              <div className="min-w-0 wrap-anywhere">
                <h3 id="setup-trial" className="text-[14px] leading-(--ds-lh-14) font-semibold">{t(`setup.review.trial.${plan.state}`)}</h3>
                <p className="mt-1 text-[13px] leading-(--ds-lh-13) text-text-2">{plan.state === 'failed' && plan.error ? <bdi>{plan.error}</bdi> : t(`setup.review.trial.${plan.state}Text`, { time: formatDuration(plan.seconds, locale) })}</p>
              </div>
            </div>
            <Terminal lines={lines} className="h-72" />
          </section>
        )}

        {command && (
          <details className="group rounded-control border border-line">
            <summary className="flex min-h-11 cursor-pointer list-none items-center gap-3 px-4 text-[14px] leading-(--ds-lh-14) font-medium"><SquareTerminal className="size-4 shrink-0 text-accent" aria-hidden="true" />{t('setup.review.command')}<ChevronDown className="ms-auto size-4 shrink-0 text-muted transition-transform group-open:rotate-180" aria-hidden="true" /></summary>
            <div className="border-t border-line p-4"><CodeBlock title={t('setup.review.commandText')} language="bash" code={command} /></div>
          </details>
        )}
      </div>
    </StepCard>
  )
}
