import { ClipboardCheck, Cpu, Globe, Languages, LayoutGrid, Moon, Rocket, Server, Sun } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Card } from '../components/Card.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { followRun, setupApi, SetupError, type Choices, type LogLine, type Overview, type Run, type RunKind } from './api.ts'
import { InstallScreen } from './InstallScreen.tsx'
import { NameStep } from './NameStep.tsx'
import { PairScreen } from './PairScreen.tsx'
import { ReviewStep } from './ReviewStep.tsx'
import { ServerStep } from './ServerStep.tsx'
import { ServicesStep } from './ServicesStep.tsx'
import { StepBar, type StepNode } from './StepBar.tsx'
import { SummaryCard } from './SummaryCard.tsx'

await loadNamespace('setup')

const STEPS = [
  { id: 'server', icon: Cpu },
  { id: 'name', icon: Globe },
  { id: 'services', icon: LayoutGrid },
  { id: 'review', icon: ClipboardCheck },
  { id: 'install', icon: Rocket },
] as const
const REVIEW = 3
const INSTALL = 4

const THEME_KEY = 'xpanel_ui_theme_mode'

function useTheme() {
  const [dark, setDark] = useState(() => {
    try {
      const saved = localStorage.getItem(THEME_KEY)
      if (saved) return saved === 'dark'
    } catch { /* storage refused */ }
    return matchMedia('(prefers-color-scheme: dark)').matches
  })
  useEffect(() => { document.documentElement.dataset.theme = dark ? 'dark' : 'light' }, [dark])
  return { dark, toggle: () => setDark(now => {
    try { localStorage.setItem(THEME_KEY, now ? 'light' : 'dark') } catch { /* storage refused */ }
    return !now
  }) }
}

export function SetupApp() {
  const { locale, offeredLocales, setLocale, t } = useI18n()
  const { dark, toggle } = useTheme()
  const [state, setState] = useState<'loading' | 'pair' | 'open' | 'gone'>('loading')
  const [overview, setOverview] = useState<Overview | null>(null)
  const [choices, setChoices] = useState<Choices | null>(null)
  const [step, setStep] = useState(0)
  const [reached, setReached] = useState(0)
  const [run, setRun] = useState<Run | null>(null)
  const [lines, setLines] = useState<readonly LogLine[]>([])
  const [linked, setLinked] = useState(true)
  const heading = useRef<HTMLDivElement>(null)

  const load = useCallback(async () => {
    try {
      const found = await setupApi.overview()
      setOverview(found)
      setChoices(found.choices ?? found.survey.suggested)
      setRun(found.run)
      if (found.run && found.run.kind !== 'plan') { setStep(INSTALL); setReached(INSTALL) }
      setState('open')
    } catch (error) {
      setState(error instanceof SetupError && error.status === 401 ? 'pair' : 'gone')
    }
  }, [])

  // The address in the terminal carries the code after `#`, which a browser never sends: it is used once and leaves the bar.
  const entered = useRef(false)
  useEffect(() => {
    if (entered.current) return
    entered.current = true
    const code = new URLSearchParams(location.hash.slice(1)).get('code')
    if (code) history.replaceState(null, '', location.pathname + location.search)
    void (code ? setupApi.pair(code).then(() => undefined, () => undefined) : Promise.resolve()).then(load)
  }, [load])

  const following = state === 'open'
  useEffect(() => {
    if (!following) return
    return followRun({
      onRun: setRun,
      onLines: fresh => setLines(held => fresh[0]?.n === 1 ? fresh : [...held, ...fresh.filter(line => line.n > (held.at(-1)?.n ?? 0))]),
      onLink: setLinked,
    })
  }, [following])

  const open = (next: number) => {
    setStep(next)
    setReached(held => Math.max(held, next))
    scrollTo({ top: 0 })
    requestAnimationFrame(() => heading.current?.focus({ preventScroll: true }))
  }
  const start = async (kind: RunKind) => {
    if (!choices) return
    const sent: Choices = kind === 'certificate' && !choices.certificate
      ? {
          ...choices,
          certificate: true,
          addresses: choices.addresses.length > 0 ? choices.addresses : (overview?.survey.suggested.addresses ?? []),
        }
      : choices
    setLines([])
    const started = await setupApi.start(kind, sent)
    if (sent !== choices) setChoices(sent)
    // The run's own news may be here before this answer, and is newer.
    setRun(held => held?.id === started.id ? held : started)
    if (kind !== 'plan') open(INSTALL)
  }

  const installing = run !== null && run.kind !== 'plan'
  const nodes: StepNode[] = STEPS.map((item, index) => ({
    id: item.id,
    icon: item.icon,
    label: t(`setup.steps.${item.id}`),
    state: index === INSTALL && installing
      ? run.state === 'running' ? 'running' : run.state === 'failed' ? (run.certificateMissing ? 'warned' : 'failed') : 'done'
      : index === step ? 'current' : index < Math.max(step, reached) && index !== INSTALL ? 'done' : 'waiting',
    onOpen: !installing && index <= reached && index !== step ? () => open(index) : undefined,
  }))

  const next = offeredLocales.find(item => item.tag !== locale)
  return (
    <div className="flex min-h-dvh flex-col bg-bg text-text">
      <header className="sticky top-0 z-20 border-b border-line bg-surface">
        <div className="mx-auto flex w-full max-w-6xl flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
          <span className="inline-flex size-10 shrink-0 items-center justify-center rounded-card bg-accent-fill text-on-accent"><Server className="size-5" aria-hidden="true" /></span>
          <span className="min-w-0">
            <span className="block font-mono text-[16px] leading-(--ds-lh-16) font-semibold"><bdi>xPanel</bdi></span>
            <span className="block text-[13px] leading-(--ds-lh-13) text-muted">{t('setup.product')}{overview && <> <bdi dir="ltr" className="tabular-nums">{overview.survey.release}</bdi></>}</span>
          </span>
          <span className="ms-auto flex items-center gap-1">
            {overview?.survey.addresses[0] && (
              <span className="me-2 hidden items-center gap-2 text-[13px] leading-(--ds-lh-13) text-text-2 sm:inline-flex" role="status">
                <span aria-hidden="true" className={`size-2 rounded-pill ${linked ? 'bg-ok' : 'bg-warn motion-safe:animate-pulse'}`} />
                <span>{t(linked ? 'setup.linked' : 'setup.linking')}</span>
                <Bdi>{overview.survey.addresses[0]}</Bdi>
              </span>
            )}
            {next && (
              <Button variant="ghost" size="sm" onClick={() => setLocale(next.tag as 'en' | 'ar')} aria-label={`${next.nativeName} — ${t('shell.switchLanguage')}`} leadingIcon={<Languages className="size-4" />}>
                <bdi lang={next.tag}>{next.nativeName}</bdi>
              </Button>
            )}
            <Button variant="ghost" size="sm" iconOnly onClick={toggle} aria-label={t('shell.switchTheme')} title={t('shell.switchTheme')}>
              {dark ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />}
            </Button>
          </span>
        </div>
      </header>

      <main className="mx-auto w-full max-w-6xl grow px-4 py-6 sm:py-8">
        <h1 className="sr-only">{t('setup.title')}</h1>
        {state === 'loading' && <p role="status" className="py-16 text-center text-text-2">{t('setup.measuring')}</p>}
        {state === 'pair' && <PairScreen onPaired={load} />}
        {state === 'gone' && (
          <Card className="mx-auto max-w-lg text-center">
            <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold">{t('setup.gone.title')}</h2>
            <p className="mt-2 text-[14px] leading-(--ds-lh-14) text-text-2">{t('setup.gone.text')}</p>
            <div className="mt-4 flex justify-center"><Button onClick={() => { setState('loading'); void load() }}>{t('common.retry')}</Button></div>
          </Card>
        )}
        {state === 'open' && overview && choices && (
          <div className="space-y-6">
            <Card><StepBar nodes={nodes} label={t('setup.progress')} /></Card>
            <div ref={heading} tabIndex={-1} className="setup-enter outline-none" key={installing ? 'install' : step}>
              {installing ? (
                <InstallScreen run={run} lines={lines} choices={choices} onChange={setChoices} onAgain={start} onEdit={() => { setRun(null); open(REVIEW) }} />
              ) : (
                <div className={step >= REVIEW ? undefined : 'grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_19rem]'}>
                  <div className="min-w-0">
                    {step === 0 && <ServerStep survey={overview.survey} onNext={() => open(1)} onMeasure={load} />}
                    {step === 1 && <NameStep survey={overview.survey} choices={choices} onChange={setChoices} onBack={() => open(0)} onNext={() => open(2)} />}
                    {step === 2 && <ServicesStep survey={overview.survey} choices={choices} onChange={setChoices} onBack={() => open(1)} onNext={() => open(REVIEW)} />}
                    {step >= REVIEW && <ReviewStep survey={overview.survey} choices={choices} plan={run?.kind === 'plan' ? run : null} lines={lines} onEdit={open} onStart={start} onBack={() => open(2)} />}
                  </div>
                  {step < REVIEW && <SummaryCard survey={overview.survey} choices={choices} reached={reached} />}
                </div>
              )}
            </div>
          </div>
        )}
      </main>
    </div>
  )
}
