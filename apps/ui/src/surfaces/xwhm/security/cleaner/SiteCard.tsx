import { Brush, Check, RotateCcw } from 'lucide-react'
import { useRef, useState, type ReactNode } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, CodeBlock, DateCell, EmptyState, ErrorState, Segmented, Skeleton } from '../../../../components/index.ts'
import { apiGet, apiPost } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from '../protection/firewall.ts'
import type { FileView, FoundFile, KeptOriginal, Outcome, SiteFiles } from './cleaner.ts'
import { useCleanerWords } from './words.ts'

/** One website: what was found in it, each file now and after its cleaning, and the originals that are kept. */
export function SiteCard({ site, change, locked }: {
  readonly site: SiteFiles
  readonly change: Change
  /** While the cleaner is at work, nothing else can be started. */
  readonly locked: boolean
}) {
  const { t, formatNum, formatTs } = useSecurityText()
  const words = useCleanerWords()
  const [chosen, setChosen] = useState<string | null>(null)
  const one = useRef<HTMLDivElement>(null)
  const { found, originals, honest } = site
  const certain = found.filter(file => file.certain).length
  const all = [
    ...found.map(file => ({ kind: 'found' as const, id: file.id, file })), ...originals.map(file => ({ kind: 'kept' as const, id: file.id, file })),
    ...honest.map(file => ({ kind: 'honest' as const, id: file.id, file })),
  ]
  const open = all.find(one => one.id === chosen) ?? all[0]
  const send = (path: string, body: object, done: string) =>
    change(() => apiPost(`/api/server/sec/cleaner/${path}`, { domain: site.domain, ...body }), done)
  const groups: readonly (readonly [string, readonly { readonly id: string; readonly path: string; readonly note: ReactNode }[]])[] = [
    [t('xwhmSecurity.cleaner.groupFound'), found.map(({ rules, ...file }) => ({ ...file, note: <>{words.reason(file.reason)}{rules.length > 0 && <>: <Bdi>{rules.join(', ')}</Bdi></>}</> }))],
    [t('xwhmSecurity.cleaner.groupKept'), originals.map(kept => ({ ...kept, note: <DateCell>{formatTs(kept.at)}</DateCell> }))],
    [t('xwhmSecurity.cleaner.groupHonest'), honest.map(file => ({ ...file, note: words.reason(file.reason) }))],
  ]
  const summary = found.length
    ? t('xwhmSecurity.cleaner.filesFound', { count: found.length })
    : site.checkedAt ? t('xwhmSecurity.cleaner.nothingFound') : t('xwhmSecurity.cleaner.notCheckedYet')

  return (
    <Card flush={open !== undefined}>
      <div className={open && 'ds-files__head'}>
        <CardHeader title={<Bdi>{site.domain}</Bdi>}
          subtitle={open && <>{summary} {t('xwhmSecurity.cleaner.originalsKept')}</>}
          actions={certain > 0 && (
            <Button variant="primary" disabled={locked} leadingIcon={<Brush className="size-4" aria-hidden="true" />}
              onClick={() => void send('clean', {}, t('xwhmSecurity.cleaner.cleaningStarted'))}>
              {t('xwhmSecurity.cleaner.cleanWebsite')}
            </Button>
          )} />
        {site.last && <LastOutcome last={site.last} />}
        {site.failed && <p className="border-b border-line py-3 text-[14px] leading-(--ds-lh-14) text-bad">{t('xwhmSecurity.cleaner.checkFailed')} <Bdi>{site.failed}</Bdi></p>}
      </div>
      {!open ? (
        <CardBody>
          <EmptyState icon={<Check className="size-5" />} title={summary}
            description={site.checkedAt ? t('xwhmSecurity.cleaner.filesRead', { count: site.files, at: formatTs(site.checkedAt) }) : t('xwhmSecurity.cleaner.notCheckedHint')} />
        </CardBody>
      ) : (
        <div className="ds-files">
          <nav className="ds-files__list" aria-label={t('xwhmSecurity.cleaner.files')}>
            {groups.filter(([, files]) => files.length > 0).map(([title, files]) => (
              <details key={title} open={files === groups.find(([, some]) => some.length > 0)?.[1] || files.some(file => file.id === open.id)}>
                <summary>{title} {formatNum(files.length)}</summary>
                {files.map(file => (
                  <button key={file.id} type="button" aria-pressed={file.id === open.id}
                    onClick={() => {
                      setChosen(file.id)
                      // On a phone the file lies below the whole list.
                      if (window.matchMedia('(max-width: 40rem)').matches) one.current?.scrollIntoView({ block: 'start' })
                    }}>
                    <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) font-semibold wrap-anywhere">{file.path || '/'}</Bdi>
                    <span>{file.note}</span>
                  </button>
                ))}
              </details>
            ))}
          </nav>
          <div ref={one} className="ds-files__one scroll-mt-20">
            {open.kind === 'found' ? <Found key={open.id} domain={site.domain} file={open.file} locked={locked} send={send} />
              : open.kind === 'kept' ? <Kept kept={open.file} locked={locked} send={send} />
              : <>
                  <p className="text-[14px] leading-(--ds-lh-14) text-text-2">
                    {t('xwhmSecurity.cleaner.calledHonest', { who: open.file.actor, at: formatTs(open.file.at) })}
                  </p>
                  <div>
                    <Button variant="secondary" disabled={locked} leadingIcon={<RotateCcw className="size-4" aria-hidden="true" />}
                      onClick={() => void send('keep', { id: open.id, honest: false }, t('xwhmSecurity.cleaner.backOnList'))}>
                      {t('xwhmSecurity.cleaner.takeBack')}
                    </Button>
                  </div>
                </>}
          </div>
        </div>
      )}
    </Card>
  )
}

function LastOutcome({ last }: { readonly last: Outcome }) {
  const { t, formatTs } = useSecurityText()
  const words = useCleanerWords()
  const done = last.program ? last.left.length === 0 : last.cleaned > 0
  const problem = (one: Outcome['left'][number]) => (
    <p key={one.path} className="text-text"><Bdi className="font-mono text-[13px] wrap-anywhere">{one.path}</Bdi>: {words.problem(one.reason)}</p>
  )
  return (
    <div className="space-y-2 border-b border-line py-3 text-[14px] leading-(--ds-lh-14) text-text-2" role="status">
      {done && (
        <p>
          {last.program ? t('xwhmSecurity.cleaner.lastUpdated', { name: last.program }) : t('xwhmSecurity.cleaner.lastCleaned', { count: last.cleaned })}{' · '}
          <DateCell>{formatTs(last.at)}</DateCell>
        </p>
      )}
      {last.left.slice(0, 3).map(problem)}
      {last.left.length > 3 && (
        <details className="space-y-2">
          <summary className="cursor-pointer">{t('xwhmSecurity.cleaner.moreFiles', { count: last.left.length - 3 })}</summary>
          {last.left.slice(3).map(problem)}
        </details>
      )}
    </div>
  )
}

type Send = (path: string, body: object, done: string) => Promise<boolean>

function Found({ domain, file, locked, send }: {
  readonly domain: string
  readonly file: FoundFile
  readonly locked: boolean
  readonly send: Send
}) {
  const { t, locale, formatNum, formatTs } = useSecurityText()
  const words = useCleanerWords()
  const [side, setSide] = useState<'now' | 'after'>('now')
  const query = new URLSearchParams({ domain, id: file.id })
  const { data, error, reload } = useLiveResource(signal => apiGet<FileView>(`/api/server/sec/cleaner/file?${query}`, { signal }), { everyMs: null })
  const lines = side === 'after' ? data?.after : data?.now
  return <>
    <div className="flex flex-wrap items-center gap-2">
      {data?.after && (
        <Segmented label={t('xwhmSecurity.cleaner.fileSide')} value={side} onChange={setSide} options={[
          { value: 'now', label: t('xwhmSecurity.cleaner.now') }, { value: 'after', label: t('xwhmSecurity.cleaner.afterCleaning') },
        ]} />
      )}
      <div className="ms-auto flex flex-wrap gap-2">
        <Button variant="secondary" size="sm" disabled={locked}
          onClick={() => void send('keep', { id: file.id, honest: true }, t('xwhmSecurity.cleaner.keptAsHonest'))}>
          {t('xwhmSecurity.cleaner.notHarmful')}
        </Button>
        <Button variant="secondary" size="sm" disabled={locked || data?.problem !== undefined}
          onClick={() => void send('clean', { ids: [file.id] }, t('xwhmSecurity.cleaner.cleaningStarted'))}>
          {file.way === 'taken' ? t('xwhmSecurity.cleaner.removeFile') : t('xwhmSecurity.cleaner.cleanFile')}
        </Button>
      </div>
    </div>
    {error && !data ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} />
      : !data ? <Skeleton heightClass="h-40" />
      : lines ? <CodeBlock
          title={t('xwhmSecurity.cleaner.linesShown', { from: formatNum(lines.first), to: formatNum(lines.first + lines.lines.length - 1), of: formatNum(lines.of) })}
          code={lines.lines.map(line => line.text).join('\n')} wrap
          part={{
            first: lines.first, change: side === 'after' ? 'in' : 'out', marked: new Set(lines.lines.flatMap((line, at) => line.marked ? at : [])),
            word: side === 'after' ? t('xwhmSecurity.cleaner.comesIn') : t('xwhmSecurity.cleaner.goesOut'),
          }}
        />
      : <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.cleaner.tooLarge')}</p>}
    <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
      {file.note && <><Bdi>{file.note}</Bdi>{' '}</>}
      {!file.certain && <strong className="font-semibold text-text">{t('xwhmSecurity.cleaner.lookYourself')} </strong>}
      {data?.problem ? words.problem(data.problem) : words.way(file.way)}{' '}
      {file.changedAt && <>{t('xwhmSecurity.cleaner.changedAt')} <DateCell>{formatTs(file.changedAt)}</DateCell></>}
    </p>
  </>
}

function Kept({ kept, locked, send }: { readonly kept: KeptOriginal; readonly locked: boolean; readonly send: Send }) {
  const { t, formatTs } = useSecurityText()
  const words = useCleanerWords()
  const facts: readonly (readonly [string, ReactNode])[] = [
    [t('xwhmSecurity.cleaner.why'), kept.program
      ? t('xwhmSecurity.cleaner.fromTo', { name: kept.program.name, from: kept.program.version, to: kept.version ?? '' }) : words.reason(kept.reason)],
    [t('xwhmSecurity.cleaner.doneAt'), <DateCell key="at">{formatTs(kept.at)}</DateCell>],
    [t('xwhmSecurity.cleaner.doneBy'), <Bdi key="by">{kept.actor}</Bdi>],
    [t('xwhmSecurity.cleaner.keptUntil'), <DateCell key="until">{formatTs(kept.keepUntil)}</DateCell>],
  ]
  return <>
    <dl className="grid grid-cols-1 gap-4 sm:grid-cols-2">
      {facts.map(([name, value]) => (
        <div key={name} className="min-w-0 space-y-2">
          <dt className="text-[13px] leading-(--ds-lh-13) text-text-2">{name}</dt>
          <dd className="text-[14px] leading-(--ds-lh-14) text-text wrap-anywhere">{value}</dd>
        </div>
      ))}
    </dl>
    <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{words.way(kept.way)}</p>
    <div>
      <Button variant="secondary" disabled={locked} leadingIcon={<RotateCcw className="size-4" aria-hidden="true" />}
        onClick={() => void send('restore', { id: kept.id }, t('xwhmSecurity.cleaner.originalBack'))}>
        {kept.program ? t('xwhmSecurity.cleaner.oldVersionBack') : t('xwhmSecurity.cleaner.putBack')}
      </Button>
    </div>
  </>
}
