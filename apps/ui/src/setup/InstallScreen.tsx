import { BadgeCheck, Boxes, Check, Copy, ExternalLink, Eye, FileKey2, HardDriveDownload, PackageCheck, PartyPopper, RotateCcw, Settings2, ShieldCheck, ShieldAlert, TriangleAlert, Wrench, type LucideIcon } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Card } from '../components/Card.tsx'
import { formatDuration, formatNumber, formatPercent } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { setupApi, type Choices, type LogLine, type Run, type RunKind, type StageId, type StageState } from './api.ts'
import { refusalKey } from './refusals.ts'
import { StepBar, type NodeState } from './StepBar.tsx'
import { TermsCheck } from './TermsCheck.tsx'
import { Terminal } from './Terminal.tsx'

await loadNamespace('setup')

const ICONS: Record<StageId, LucideIcon> = { prepare: HardDriveDownload, packages: Boxes, programs: PackageCheck, services: Settings2, certificate: ShieldCheck }
const NODES: Record<StageState, NodeState> = { waiting: 'waiting', running: 'running', done: 'done', failed: 'failed', skipped: 'skipped' }

/** The install as it happens: how far it is, by what is finished, and the installer's own words. */
export function InstallScreen({ run, lines, choices, onChange, onAgain, onEdit }: {
  readonly run: Run
  readonly lines: readonly LogLine[]
  readonly choices: Choices
  readonly onChange: (choices: Choices) => void
  readonly onAgain: (kind: RunKind) => Promise<void>
  readonly onEdit: () => void
}) {
  const { t, locale } = useI18n()
  const running = run.state === 'running'
  const [now, setNow] = useState(() => Date.now())
  const [arrived, setArrived] = useState(() => Date.now())
  useEffect(() => { setArrived(Date.now()); setNow(Date.now()) }, [run])
  useEffect(() => {
    if (!running) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [running])
  const seconds = run.seconds + (running ? Math.max(0, Math.floor((now - arrived) / 1000)) : 0)
  const stage = run.stages.find(item => item.state === 'running' || item.state === 'failed')
  const outcome = running ? 'running' : run.state === 'succeeded' ? 'done' : run.certificateMissing ? 'certificate' : 'failed'
  const Icon = outcome === 'done' ? PartyPopper : outcome === 'running' ? (stage ? ICONS[stage.id] : Wrench) : outcome === 'certificate' ? ShieldAlert : TriangleAlert
  const tone = { running: 'bg-accent-soft text-accent', done: 'bg-ok-soft text-ok', certificate: 'bg-warn-soft text-warn', failed: 'bg-bad-soft text-bad' }[outcome]
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const again = (kind: RunKind) => {
    setBusy(true)
    setRefusal(null)
    void onAgain(kind).catch((error: unknown) => setRefusal(refusalKey(error))).finally(() => setBusy(false))
  }
  const whm = `https://${choices.hostname}:2087/login`

  return (
    <div className="space-y-6">
      <Card>
        <div className="flex flex-wrap items-start gap-x-6 gap-y-4">
          <span className={`inline-flex size-14 shrink-0 items-center justify-center rounded-card ${tone}`}><Icon className="size-7" aria-hidden="true" /></span>
          <div className="min-w-0 grow basis-64" role="status">
            <h2 className="text-[26px] leading-(--ds-lh-26) font-bold text-balance">
              {running && stage ? t(`setup.stages.${stage.id}.now`) : t(`setup.install.${outcome === 'done' ? 'finished' : outcome}`)}
            </h2>
            <p className="mt-1 text-[14px] leading-(--ds-lh-14) text-pretty text-text-2 wrap-anywhere">
              {outcome === 'failed' && run.error ? <bdi>{run.error}</bdi>
                : running && stage?.id === 'packages' && run.packages ? t('setup.install.packages', { done: formatNumber(run.packages.done, locale), total: formatNumber(run.packages.total, locale), count: run.packages.total })
                : t(`setup.install.${outcome}Text`)}
            </p>
          </div>
          <dl className="flex shrink-0 gap-6 text-end">
            <div><dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t('setup.install.elapsed')}</dt><dd className="mt-1 text-[20px] leading-(--ds-lh-20) font-semibold tabular-nums"><bdi>{formatDuration(seconds, locale)}</bdi></dd></div>
            <div><dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t('setup.install.done')}</dt><dd className="mt-1 text-[32px] leading-(--ds-lh-32) font-bold tabular-nums"><bdi>{formatPercent(run.percent, locale)}</bdi></dd></div>
          </dl>
        </div>
        <progress
          aria-label={t('setup.install.done')}
          aria-valuetext={formatPercent(run.percent, locale)}
          max={100}
          value={run.percent}
          data-busy={running}
          data-tone={outcome === 'done' ? 'ok' : outcome === 'failed' ? 'bad' : undefined}
          className="setup-bar mt-6"
        />
        <div className="mt-6">
          <StepBar label={t('setup.install.stages')} nodes={run.stages.map(item => ({
            id: item.id,
            icon: ICONS[item.id],
            label: t(`setup.stages.${item.id}.name`),
            note: item.state === 'skipped' ? t('setup.stages.skipped') : item.seconds === null ? undefined : formatDuration(item.seconds, locale),
            state: item.state === 'failed' && run.certificateMissing ? 'warned' : NODES[item.state],
          }))} />
        </div>
        {running && <p className="mt-6 border-t border-line pt-4 text-[13px] leading-(--ds-lh-13) text-muted">{t('setup.install.leave')}</p>}
        {outcome === 'failed' && (
          <div className="mt-6 flex flex-wrap justify-end gap-3 border-t border-line pt-4">
            <Button onClick={onEdit}>{t('setup.install.change')}</Button>
            <Button variant="primary" loading={busy} onClick={() => again('install')} leadingIcon={<RotateCcw className="size-4" />}>{t('setup.install.again')}</Button>
          </div>
        )}
      </Card>

      {(outcome === 'done' || outcome === 'certificate') && (
        <Card>
          <div className="grid gap-6 lg:grid-cols-2">
            <section aria-labelledby="setup-open" className="min-w-0 space-y-4">
              <h3 id="setup-open" className="flex items-center gap-2 text-[16px] leading-(--ds-lh-16) font-semibold">{outcome === 'done' ? <BadgeCheck className="size-5 text-ok" aria-hidden="true" /> : <ShieldAlert className="size-5 text-warn" aria-hidden="true" />}{t(outcome === 'done' ? 'setup.finish.open' : 'setup.finish.certificate')}</h3>
              {outcome === 'done' && choices.certificate ? (
                <>
                  <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('setup.finish.openText')}</p>
                  <a className="ds-btn ds-btn--primary ds-btn--lg" href={whm}>{t('setup.finish.openButton')}<ExternalLink className="size-4 shrink-0" aria-hidden="true" /></a>
                  <p className="text-[13px] leading-(--ds-lh-13) text-muted wrap-anywhere"><Bdi>{whm}</Bdi></p>
                </>
              ) : (
                <>
                  <p className="text-[14px] leading-(--ds-lh-14) text-text-2 wrap-anywhere">{outcome === 'certificate' && run.error ? <bdi>{run.error}</bdi> : t('setup.finish.certificateText')}</p>
                  {!choices.certificate && <TermsCheck choices={choices} onChange={onChange} />}
                  <Button variant="primary" loading={busy} disabled={!choices.acceptTerms} onClick={() => again('certificate')} leadingIcon={<ShieldCheck className="size-4" />}>{t('setup.finish.certificateButton')}</Button>
                </>
              )}
            </section>
            <section aria-labelledby="setup-password" className="min-w-0 space-y-4 lg:border-s lg:border-line lg:ps-6">
              <h3 id="setup-password" className="flex items-center gap-2 text-[16px] leading-(--ds-lh-16) font-semibold"><FileKey2 className="size-5 text-accent" aria-hidden="true" />{t('setup.finish.account')}</h3>
              <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('setup.finish.passwordText')}</p>
              <FirstPassword />
            </section>
          </div>
        </Card>
      )}

      {refusal && <p role="alert" className="rounded-control border border-bad-line bg-bad-soft p-4 text-[14px] leading-(--ds-lh-14) text-bad">{t(refusal)}</p>}

      <Terminal lines={lines} className={running || outcome === 'failed' ? 'h-[26rem]' : 'h-80'} />
    </div>
  )
}

/** The user and the first password, shown only when asked for: the page may be open on a shared screen. */
function FirstPassword() {
  const { t } = useI18n()
  const [password, setPassword] = useState<string | null>(null)
  const [state, setState] = useState<'idle' | 'asking' | 'copied' | 'refused'>('idle')
  const show = () => {
    setState('asking')
    setupApi.password().then(answer => { setPassword(answer.password); setState('idle') }, () => setState('refused'))
  }
  return (
    <div className="space-y-4">
      <dl className="grid gap-4 rounded-control border border-line bg-subtle p-4 sm:grid-cols-[auto_minmax(0,1fr)] sm:gap-x-8">
        <div className="space-y-2"><dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t('setup.finish.user')}</dt><dd className="font-mono text-[14px] leading-(--ds-lh-14) font-medium"><Bdi>root</Bdi></dd></div>
        <div className="min-w-0 space-y-2"><dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t('setup.finish.password')}</dt><dd className="font-mono text-[14px] leading-(--ds-lh-14) font-medium wrap-anywhere"><Bdi>{password ?? '••••••••••••'}</Bdi></dd></div>
      </dl>
      <div className="flex flex-wrap gap-3">
        {password === null
          ? <Button loading={state === 'asking'} onClick={show} leadingIcon={<Eye className="size-4" />}>{t('setup.finish.show')}</Button>
          : <Button onClick={() => { void navigator.clipboard.writeText(password).then(() => setState('copied'), () => undefined) }} leadingIcon={state === 'copied' ? <Check className="size-4 text-ok" /> : <Copy className="size-4" />}>{t(state === 'copied' ? 'setup.log.copied' : 'setup.finish.copy')}</Button>}
      </div>
      {state === 'refused' && <p role="alert" className="text-[14px] leading-(--ds-lh-14) text-warn">{t('setup.finish.refused')} <Bdi className="font-mono">/root/xpanel-root-password</Bdi></p>}
    </div>
  )
}
