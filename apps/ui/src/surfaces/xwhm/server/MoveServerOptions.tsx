import { Square } from 'lucide-react'
import { useEffect, useRef, type ReactNode, type Ref } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, Dialog, Field, Input, IsolatedText, Select, Switch,
} from '../../../components/index.ts'
import { JobProgress, ProgressBar } from '../../../components/ProgressMeter.tsx'
import { isDomain, isUsername } from '../../../lib/form-rules.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { JobView } from '../../../lib/jobs.ts'
import {
  MOVE_LIMIT, SOURCE_PLAN, siteFor,
  type MoveCounts, type MoveOptions, type MoveReview, type SiteChoice, type Sites, type SourceAccount, type SourceFacts,
} from './move-server.ts'
import { formatCount } from './shared.tsx'
import './messages.ts'

function Fact({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return (
    <div className="grid min-w-0 content-start gap-2">
      <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{label}</dt>
      <dd className="font-medium tabular-nums wrap-anywhere">{children}</dd>
    </div>
  )
}

interface OptionsProps {
  /** Takes the focus of a reader who comes from the list. */
  readonly title?: Ref<HTMLSpanElement>
  readonly source: SourceFacts
  readonly plans: readonly { readonly id: string; readonly name: string }[]
  readonly options: MoveOptions
  readonly onOptions: (options: MoveOptions) => void
  /** How many accounts are chosen in the list, and which of them a request takes. */
  readonly chosen: number
  readonly accounts: readonly SourceAccount[]
  /** The only chosen account has a name that is in use here, so it needs another one. */
  readonly renaming: boolean
  /** The accounts that did not arrive yet, for one choice of all of them. */
  readonly left: number
  readonly onChooseLeft: () => void
  /** The last review: what holds the move back, or what to know about the one that started. */
  readonly review: MoveReview | null
  readonly error: string | null
  readonly busy: boolean
  readonly enabled: boolean
  readonly onStart: () => void
}

/** How the chosen accounts move, what they need, and the button that moves them. */
export function MoveOptionsCard({
  title, source, plans, options, onOptions, chosen, accounts, renaming, left, onChooseLeft, review, error, busy, enabled, onStart,
}: OptionsProps) {
  const { t, locale } = useI18n()
  const outcome = useRef<HTMLDivElement>(null)
  const name = useRef<HTMLInputElement>(null)
  const set = (patch: Partial<MoveOptions>) => onOptions({ ...options, ...patch })
  const known = accounts.filter(account => account.diskBytes !== null)
  const bytes = known.reduce((sum, account) => sum + account.diskBytes!, 0)
  const single = chosen === 1
  const target = options.target.trim()
  const tooMany = accounts.length > MOVE_LIMIT
  const ready = enabled && !busy && accounts.length > 0 && !tooMany && (!target || isUsername(target))
  const held = review !== null && (review.blocking.length > 0 || review.accounts.length === 0)
  useEffect(() => { if (renaming) name.current?.focus() }, [renaming])
  useEffect(() => { if (error || held) outcome.current?.focus() }, [error, held, review])

  return (
    <Card aria-busy={busy}>
      <CardHeader title={<span ref={title} tabIndex={-1}>{t('xwhmServer.moveServer.options')}</span>} />
      <CardBody className="grid items-start gap-6 @min-[50rem]/page:grid-cols-2 @min-[69rem]/page:grid-cols-1">
        <div className="grid gap-4">
          <Switch
            checked={options.importNow}
            onCheckedChange={importNow => set({ importNow })}
            disabled={busy}
            label={t('xwhmServer.moveServer.importNow')}
            description={t(options.importNow ? 'xwhmServer.moveServer.importNowOn' : 'xwhmServer.moveServer.importNowOff')}
          />
          {options.importNow && (
            <>
              <Field label={t('xwhmServer.moveServer.plan')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={options.plan}
                    onValueChange={plan => set({ plan })}
                    disabled={busy}
                    options={[
                      { value: SOURCE_PLAN, label: t('xwhmServer.moveServer.sourcePlan') },
                      ...plans.map(plan => ({ value: plan.id, label: plan.name })),
                    ]}
                  />
                )}
              </Field>
              <Switch
                checked={options.mailRouting}
                onCheckedChange={mailRouting => set({ mailRouting })}
                disabled={busy}
                label={t('xwhmServer.moveServer.mailRouting')}
                description={t(options.mailRouting ? 'xwhmServer.moveServer.mailRoutingOn' : 'xwhmServer.moveServer.mailRoutingOff')}
              />
              <Switch
                checked={options.cleanup}
                onCheckedChange={cleanup => set({ cleanup })}
                disabled={busy}
                label={t('xwhmServer.moveServer.cleanup')}
                description={t(options.cleanup ? 'xwhmServer.moveServer.cleanupOn' : 'xwhmServer.moveServer.cleanupOff')}
              />
            </>
          )}
          {single && (
            <Field required={renaming} label={t(renaming ? 'xwhmServer.moveServer.targetNeeded' : 'xwhmServer.moveServer.target')} problem={!target || isUsername(target) ? null : t('forms.username')}>
              {({ id, describedBy, invalid }) => (
                <Input
                  ref={name}
                  id={id}
                  technicalLtr
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  disabled={busy}
                  value={options.target}
                  onChange={event => set({ target: event.target.value })}
                />
              )}
            </Field>
          )}
        </div>

        <section className="grid gap-4 border-t border-line pt-4 @min-[50rem]/page:border-t-0 @min-[50rem]/page:pt-0 @min-[69rem]/page:border-t @min-[69rem]/page:pt-4" aria-label={t('xwhmServer.moveServer.summary')}>
          {chosen === 0 ? (
            <p className="text-text-2">{t(left > 0 ? 'xwhmServer.moveServer.chooseFirst' : 'xwhmServer.moveServer.nothingLeft')}</p>
          ) : (
            <dl className="grid grid-cols-2 gap-4">
              <Fact label={t('xwhmServer.moveServer.chosen')}><Bdi>{formatCount(chosen, locale)}</Bdi></Fact>
              <Fact label={t('xwhmServer.moveServer.size')}>
                <Bdi>{formatBytes(bytes, locale)}</Bdi>
                {known.length < accounts.length && (
                  <span className="block text-[13px] leading-(--ds-lh-13) font-normal text-muted">
                    {t('xwhmServer.moveServer.unknownSizes', { count: accounts.length - known.length })}
                  </span>
                )}
              </Fact>
              {held && review.accounts.length > 0 && (
                <Fact label={t('xwhmServer.moveServer.roomNeeded')}><Bdi>{formatBytes(review.stagingRequiredBytes, locale)}</Bdi></Fact>
              )}
              {source.stagingFreeBytes !== null && (
                <Fact label={t('xwhmServer.moveServer.freeHere')}><Bdi>{formatBytes(source.stagingFreeBytes, locale)}</Bdi></Fact>
              )}
            </dl>
          )}
          {chosen > accounts.length && !renaming && (
            <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmServer.moveServer.leftOut', { count: chosen - accounts.length })}</p>
          )}
          {tooMany && <p className="text-warn">{t('xwhmServer.moveServer.limit', { limit: formatCount(MOVE_LIMIT, locale) })}</p>}
          <div ref={outcome} tabIndex={-1} className="grid gap-2 empty:hidden">
            {error && <p role="alert" className="text-bad wrap-anywhere">{error}</p>}
            {held && review.blocking.map(code => (
              <p role="alert" key={code} className="text-bad">{t(`xwhmServer.moveServer.checks.${code}`)}</p>
            ))}
            {review?.warnings.map(code => <p key={code} className="text-warn">{t(`xwhmServer.moveServer.checks.${code}`)}</p>)}
            {Boolean(review?.skipped.length) && (
              <details open={review!.accounts.length === 0}>
                <summary className="cursor-pointer text-warn">{t('xwhmServer.moveServer.skipped', { count: review!.skipped.length })}</summary>
                <ul className="mt-2 grid list-none gap-2 p-0">
                  {review!.skipped.map(account => (
                    <li key={account.user} className="wrap-anywhere">
                      <Bdi className="font-mono">{account.user}</Bdi>
                      <span className="block text-[13px] leading-(--ds-lh-13) text-text-2">
                        {account.reason ?? t(`xwhmServer.moveServer.states.${account.state}`)}
                      </span>
                    </li>
                  ))}
                </ul>
              </details>
            )}
          </div>
          {chosen === 0 ? left > 0 && (
            <Button variant="primary" disabled={!enabled || busy} onClick={onChooseLeft}>
              {t('xwhmServer.moveServer.chooseLeft', { count: left })}
            </Button>
          ) : (
            <Button variant="primary" loading={busy} disabled={!ready} onClick={onStart}>
              {t(options.importNow ? 'xwhmServer.moveServer.move' : 'xwhmServer.moveServer.fetch', { count: renaming ? 1 : accounts.length })}
            </Button>
          )}
        </section>
      </CardBody>
    </Card>
  )
}

interface RunningProps {
  readonly counts: MoveCounts
  /** How many of the moving accounts are at work now; the others wait for their turn. */
  readonly atWork: number
  /** The jobs of those at work, each with the account it moves. An account has none between its fetch and its import. */
  readonly jobs: readonly { readonly job: JobView; readonly account: string }[]
  readonly stopping: boolean
  readonly onStop: () => void
}

/** The move that runs. It runs on the server and needs no open page. */
export function MoveRunningCard({ counts, atWork, jobs, stopping, onStop }: RunningProps) {
  const { t, locale } = useI18n()
  const started = counts.moved + counts.moving + counts.failed
  const waiting = counts.moving - atWork
  const share = t('xwhmServer.moveServer.movedOf', { moved: formatCount(counts.moved, locale), started: formatCount(started, locale) })
  return (
    <Card>
      <CardHeader
        title={t('xwhmServer.moveServer.running')}
        subtitle={t('xwhmServer.moveServer.goesOn')}
        actions={waiting > 0 && (
          <Button leadingIcon={<Square className="size-4" />} loading={stopping} disabled={stopping} onClick={onStop}>{t('xwhmServer.moveServer.stop')}</Button>
        )}
      />
      <CardBody className="grid gap-4">
        <ProgressBar percent={(counts.moved / started) * 100} label={t('xwhmServer.moveServer.running')} valueText={share} />
        <p role="status" className="flex flex-wrap gap-x-6 gap-y-1 text-[14px] leading-(--ds-lh-14) tabular-nums text-text-2">
          <span className="font-medium text-text">{share}</span>
          <span>{t('xwhmServer.moveServer.atWork')} <Bdi>{formatCount(atWork, locale)}</Bdi></span>
          <span>{t('xwhmServer.moveServer.waiting')} <Bdi>{formatCount(waiting, locale)}</Bdi></span>
          {counts.failed > 0 && <span className="text-bad">{t('xwhmServer.moveServer.failedNow')} <Bdi>{formatCount(counts.failed, locale)}</Bdi></span>}
        </p>
        {jobs.length > 0 && (
          <div className={`grid items-start gap-4 ${jobs.length > 1 ? '@min-[50rem]/page:grid-cols-2' : ''}`}>
            {jobs.map(({ job, account }) => <JobProgress key={account} job={job} title={account} />)}
          </div>
        )}
      </CardBody>
    </Card>
  )
}

interface SitesProps {
  readonly open: boolean
  readonly onClose: () => void
  /** The chosen folders that name no domain. */
  readonly accounts: readonly SourceAccount[]
  readonly databasesRead: boolean
  readonly sites: Sites
  readonly onSites: (sites: Sites) => void
  readonly onStart: () => void
}

/** The domain and the databases of folders that no web server is seen to serve. */
export function MoveSitesDialog({ open, onClose, accounts, databasesRead, sites, onSites, onStart }: SitesProps) {
  const { t, locale } = useI18n()
  return (
    <Dialog
      open={open}
      onOpenChange={next => { if (!next) onClose() }}
      title={t('xwhmServer.moveServer.sites')}
      description={<IsolatedText text={t('xwhmServer.moveServer.sitesIntro')} tokens={['public_html']} />}
      footer={<>
        <Button onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" onClick={onStart}>{t('xwhmServer.moveServer.continue')}</Button>
      </>}
    >
      <div className="grid gap-6">
        {!databasesRead && <p className="text-warn">{t('xwhmServer.moveServer.checks.databases')}</p>}
        {accounts.map(account => {
          const site = siteFor(sites, account.user)
          const update = (patch: Partial<SiteChoice>) => onSites({ ...sites, [account.user]: { ...site, ...patch } })
          return (
            <div key={account.user} className="grid min-w-0 content-start gap-2">
              <Field
                required
                label={<>{t('xwhmServer.moveServer.siteDomain')} <Bdi>{account.user}</Bdi></>}
                problem={isDomain(site.domain.trim()) ? null : t('forms.domain')}
              >
                {({ id, describedBy, invalid }) => (
                  <Input id={id} technicalLtr aria-describedby={describedBy} aria-invalid={invalid || undefined} value={site.domain} onChange={event => update({ domain: event.target.value })} />
                )}
              </Field>
              {account.databases?.map(db => (
                <label key={db.name} className="flex min-h-11 items-center gap-2">
                  <input
                    type="checkbox"
                    checked={site.databases.includes(db.name)}
                    onChange={event => update({ databases: event.target.checked ? [...site.databases, db.name] : site.databases.filter(name => name !== db.name) })}
                  />
                  <span className="min-w-0 wrap-anywhere">
                    <Bdi>{db.name}</Bdi>{' '}
                    <span className="text-muted">{db.bytes === null ? t('xwhmServer.moveServer.unknown') : <Bdi>{formatBytes(db.bytes, locale)}</Bdi>}</span>
                  </span>
                </label>
              ))}
            </div>
          )
        })}
      </div>
    </Dialog>
  )
}
