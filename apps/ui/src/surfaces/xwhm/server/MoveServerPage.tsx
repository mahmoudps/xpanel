import { Download } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Link } from 'react-router'
import {
  Bdi, Button, DataTable, ErrorState, LiveReadState, PageHeader, Select, Skeleton, StatStrip, StatusBadge, Tabs,
  useToast, type DataTableColumn, type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDuration } from '../../../lib/formatters.ts'
import { useRunningJobs, type JobView } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  DEFAULT_OPTIONS, MOVE_LIMIT, MOVE_STATES, countRows, filterRows, knownSources, matchesRow, movable, moveRequest, moveRows, nameMatches,
  needsSite, offerOf, runningRows, startMove, stopMove,
  type Endpoint, type MoveRecord, type MoveReview, type MoveRow, type MoveState, type Sites, type SourceInventory,
} from './move-server.ts'
import { MoveOptionsCard, MoveRunningCard, MoveSitesDialog } from './MoveServerOptions.tsx'
import { MoveServerSettings } from './MoveServerSettings.tsx'
import { SourceFactsCard, SourceStart } from './MoveServerSource.tsx'
import { extractErrorInfo, formatCount, usePageIdentity, type WorkspacePageProps } from './shared.tsx'
import { MovingLine, TransferLog } from './TransferLog.tsx'
import { downloadReport } from './transfer-report.ts'
import './messages.ts'

const TONES: Readonly<Record<MoveState, StatusTone>> = {
  new: 'neutral', moving: 'info', moved: 'ok', fetched: 'info', failed: 'bad', taken: 'warn', removed: 'neutral',
}
/** How many other domains of an account stand open; the rest unfolds. */
const OPEN_DOMAINS = 3
const rowId = (row: MoveRow) => row.user
const rowLabel = (row: MoveRow) => row.account?.domain || row.record?.domain || row.user

/** Every domain of an account, the main one first; a long list unfolds, and opens by itself on a match. */
function Domains({ row, query }: { readonly row: MoveRow; readonly query: string }) {
  const { t } = useI18n()
  const others = row.account?.domains ?? []
  // One more than the open ones needs no fold: its button would take the same line.
  const open = others.length <= OPEN_DOMAINS + 1 ? others : others.slice(0, OPEN_DOMAINS)
  const folded = others.slice(open.length)
  const list = (domains: readonly string[]) => (
    <ul className="grid list-none gap-1 p-0 text-[13px] leading-(--ds-lh-13) font-normal text-text-2">
      {domains.map(domain => <li key={domain} className="wrap-anywhere"><Bdi>{domain}</Bdi></li>)}
    </ul>
  )
  return (
    <div className="grid min-w-0 gap-1">
      <Bdi className="font-medium wrap-anywhere">{rowLabel(row)}</Bdi>
      {open.length > 0 && list(open)}
      {folded.length > 0 && (
        <details open={query !== '' && folded.some(domain => nameMatches(domain, query))}>
          <summary className="min-h-6 cursor-pointer text-[13px] leading-(--ds-lh-13) font-normal text-accent">
            {t('xwhmServer.moveServer.moreDomains', { count: folded.length })}
          </summary>
          <div className="mt-1">{list(folded)}</div>
        </details>
      )}
    </div>
  )
}

interface RowStateProps {
  readonly row: MoveRow
  readonly jobs: readonly JobView[]
  /** Offered for a name that is in use here. */
  readonly onRename?: () => void
}

function RowState({ row, jobs, onRename }: RowStateProps) {
  const { t, locale } = useI18n()
  const { state, record } = row
  return (
    <div className="grid min-w-0 justify-items-start gap-2">
      {state === 'moved' && record?.result?.notArrived
        ? <StatusBadge tone="warn" label={t('xwhmServer.transferLog.incomplete')} />
        : <StatusBadge tone={TONES[state]} label={t(`xwhmServer.moveServer.states.${state}`)} />}
      {state === 'moving' && record && <MovingLine record={record} jobs={jobs} label={rowLabel(row)} />}
      {state === 'moved' && typeof record?.seconds === 'number' && (
        <span className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmServer.moveServer.took', { duration: formatDuration(record.seconds, locale) })}</span>
      )}
      {state === 'fetched' && (
        <Link to="/whm/transfers" className="inline-flex min-h-6 items-center text-[13px] leading-(--ds-lh-13) text-accent underline underline-offset-2">{t('xwhmServer.moveServer.reviewIt')}</Link>
      )}
      {row.reason && <p className={`text-[13px] leading-(--ds-lh-13) wrap-anywhere ${state === 'failed' ? 'text-bad' : 'text-text-2'}`}><bdi>{row.reason}</bdi></p>}
      {state === 'taken' && onRename && <Button size="sm" onClick={onRename} aria-label={`${t('xwhmServer.moveServer.rename')}: ${rowLabel(row)}`}>{t('xwhmServer.moveServer.rename')}</Button>}
    </div>
  )
}

interface MoveWorkspace {
  readonly cpanelImports: readonly MoveRecord[]
  readonly capabilities: { readonly cpanelImport: boolean }
}

export default function MoveServerPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(async signal => {
    const [workspace, { plans }] = await Promise.all([
      apiGet<MoveWorkspace>('/api/transfers/sessions', { signal }),
      apiGet<{ plans: readonly { id: string; name: string }[] }>('/api/plans', { signal }),
    ])
    return { workspace, plans }
  })
  const jobs = useRunningJobs('restore.cpanel-import')
  const records = useMemo(() => data?.workspace.cpanelImports ?? [], [data])
  const enabled = Boolean(data?.workspace.capabilities.cpanelImport)
  const known = useMemo(() => knownSources(records), [records])

  const [endpoint, setEndpoint] = useState<Endpoint | null>(null)
  const [inventory, setInventory] = useState<SourceInventory | null>(null)
  const [reading, setReading] = useState<Endpoint | null>(null)
  const [readError, setReadError] = useState<string | null>(null)
  // The reader opened or left a source, so the card that takes its place takes the focus; a move that runs opens its own without it.
  const [acted, setActed] = useState(false)
  const found = useRef(false)
  const optionsTitle = useRef<HTMLSpanElement>(null)

  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set())
  const [stateFilter, setStateFilter] = useState<MoveState | ''>('')
  const [planFilter, setPlanFilter] = useState<string | null>(null)
  const [options, setOptions] = useState(DEFAULT_OPTIONS)
  const [sites, setSites] = useState<Sites>({})
  const [asking, setAsking] = useState(false)
  const [review, setReview] = useState<MoveReview | null>(null)
  const [moveError, setMoveError] = useState<string | null>(null)
  const [starting, setStarting] = useState(false)
  const [stopping, setStopping] = useState(false)

  const forget = () => {
    setPicked(new Set())
    setStateFilter('')
    setPlanFilter(null)
    setOptions(DEFAULT_OPTIONS)
    setSites({})
    setReview(null)
    setMoveError(null)
  }

  const read = useCallback(async ({ host, port, hostKeyFingerprint }: Endpoint) => {
    const source = { host, port, hostKeyFingerprint }
    setReading(source)
    setReadError(null)
    try {
      setInventory(await apiPost<SourceInventory>('/api/transfers/cpanel-imports/ssh/accounts', source))
      setEndpoint(source)
    } catch (err) {
      setReadError(extractErrorInfo(err, locale).message)
    } finally {
      setReading(null)
    }
  }, [locale])

  // A move goes on without the page, so its source opens again when the reader comes back.
  const atWork = known.find(source => source.moving)
  useEffect(() => {
    if (found.current || !data) return
    found.current = true
    if (!atWork) return
    setEndpoint({ host: atWork.host, port: atWork.port, hostKeyFingerprint: atWork.hostKeyFingerprint })
    void read(atWork)
  }, [data, atWork, read])

  const rows = useMemo(() => endpoint ? moveRows(endpoint, inventory?.accounts ?? null, records) : [], [endpoint, inventory, records])
  const counts = useMemo(() => countRows(rows), [rows])
  const shown = useMemo(() => filterRows(rows, stateFilter, planFilter), [rows, stateFilter, planFilter])
  const chosen = useMemo(() => rows.filter(row => picked.has(row.user)), [rows, picked])
  const taken = useMemo(() => movable(chosen, options).map(row => row.account), [chosen, options])
  const plans = useMemo(() => [...new Set(rows.map(row => row.account?.plan ?? ''))].sort((a, b) => a.localeCompare(b, locale)), [rows, locale])
  const asked = inventory ? taken.filter(account => needsSite(inventory.source.panel, account)) : []
  const movesHere = inventory !== null && inventory.source.panel !== 'xpanel'

  const pick = (ids: ReadonlySet<string>) => {
    setPicked(ids)
    // A name was typed for one account and goes with it.
    setOptions(current => ({ ...current, target: '' }))
    setReview(null)
    setMoveError(null)
  }
  // An account that failed is tried again with the others.
  const left = useMemo(() => rows.filter(row => row.account && ['new', 'fetched', 'failed'].includes(row.state)).slice(0, MOVE_LIMIT), [rows])

  const start = async () => {
    if (!endpoint || !inventory || starting || !taken.length) return
    setAsking(false)
    setStarting(true)
    setReview(null)
    setMoveError(null)
    try {
      const answer = await startMove(moveRequest(endpoint, inventory.source.panel, taken, options, sites), taken.length)
      if (!answer.review) {
        setMoveError(t('xwhmServer.moveServer.incomplete'))
        return
      }
      setReview(answer.review)
      if (!answer.started) return
      setPicked(new Set())
      setOptions(current => ({ ...current, target: '' }))
      pushToast({
        tone: 'ok',
        title: t(options.importNow ? 'xwhmServer.moveServer.started' : 'xwhmServer.moveServer.fetchStarted', { count: answer.started }),
      })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setMoveError(info.unknownOutcome ? t('xwhmServer.moveServer.unknownResult') : info.message)
    } finally {
      await reload()
      setStarting(false)
    }
  }

  const stop = async () => {
    if (!endpoint || stopping) return
    setStopping(true)
    try {
      const stopped = await stopMove(endpoint)
      pushToast({ tone: 'ok', title: stopped > 0 ? t('xwhmServer.moveServer.stopped', { count: stopped }) : t('xwhmServer.moveServer.noneWaited') })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ tone: info.unknownOutcome ? 'warn' : 'bad', title: t('states.actionFailed', { action: t('xwhmServer.moveServer.stop') }), description: info.message })
    } finally {
      await reload()
      setStopping(false)
    }
  }

  const report = async () => {
    try {
      await downloadReport(locale, null, new Set(rows.flatMap(row => row.record?.id ?? [])))
    } catch (err) {
      pushToast({ tone: 'bad', title: t('xwhmServer.transferReport.downloadFailed'), description: extractErrorInfo(err, locale).message })
    }
  }

  const columns: DataTableColumn<MoveRow>[] = [
    {
      id: 'domains',
      header: t('xwhmServer.common.domains'),
      cell: (row, query) => <Domains row={row} query={query} />,
      sortValue: rowLabel,
      mobileRole: 'primary',
      className: 'sm:min-w-52',
    },
    {
      id: 'account',
      header: t('xwhmServer.common.account'),
      cell: ({ user, account }) => (
        <div className="grid min-w-0 justify-items-start gap-1">
          <Bdi className="font-mono text-[13px] wrap-anywhere">{user}</Bdi>
          {account?.sourceAccount && ![user, account.domain].includes(account.sourceAccount) && (
            <Bdi className="font-mono text-[13px] text-muted wrap-anywhere">{account.sourceAccount}</Bdi>
          )}
          {account?.plan && <Bdi className="text-[13px] text-muted wrap-anywhere">{account.plan}</Bdi>}
          {account?.suspended && <StatusBadge tone="warn" label={t('xwhmServer.moveServer.suspended')} />}
        </div>
      ),
      sortValue: row => row.user,
      mobileRole: 'secondary',
      phone: 'under',
    },
    {
      id: 'size',
      header: t('xwhmServer.common.size'),
      cell: ({ account }) => account && (account.diskBytes === null ? t('xwhmServer.moveServer.unknown') : formatBytes(account.diskBytes, locale)),
      sortValue: row => row.account?.diskBytes ?? -1,
      numeric: true,
      mobileRole: 'metric',
      phone: 'opposite',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <RowState row={row} jobs={jobs} onRename={movesHere ? () => pick(new Set([row.user])) : undefined} />,
      sortValue: row => MOVE_STATES.indexOf(row.state),
      phone: 'under',
      className: 'sm:min-w-36',
    },
  ]

  const loadError = error ? extractErrorInfo(error, locale) : null
  const states = MOVE_STATES.filter(state => state === stateFilter || rows.some(row => row.state === state))
  const list = (
    <DataTable
      rows={shown}
      columns={columns}
      getRowId={rowId}
      getRowLabel={rowLabel}
      scrollRegionLabel={t('xwhmServer.common.accounts')}
      selectable={movesHere}
      selection={{ ids: picked, onChange: pick, offer: offerOf }}
      bulkContent={() => (
        <span className="@min-[69rem]/page:hidden">
          <Button size="sm" onClick={() => optionsTitle.current?.focus()}>{t('xwhmServer.moveServer.toOptions')}</Button>
        </span>
      )}
      matchingSelection={{ scope: `${stateFilter}|${planFilter ?? ''}`, label: t('xwhmServer.moveServer.selectMatches') }}
      searchPlaceholder={t('xwhmServer.moveServer.search')}
      searchMatcher={matchesRow}
      toolbarExtra={<>
        <Select
          ariaLabel={t('xwhmServer.moveServer.filterState')}
          value={stateFilter}
          onValueChange={value => setStateFilter(value as MoveState | '')}
          options={[
            { value: '', label: t('xwhmServer.moveServer.everyState') },
            ...states.map(state => ({ value: state, label: t(`xwhmServer.moveServer.states.${state}`) })),
          ]}
        />
        {(plans.length > 1 || planFilter !== null) && (
          <Select
            ariaLabel={t('xwhmServer.moveServer.filterPlan')}
            value={planFilter === null ? 'every' : `plan:${planFilter}`}
            onValueChange={value => setPlanFilter(value === 'every' ? null : value.slice('plan:'.length))}
            options={[
              { value: 'every', label: t('xwhmServer.moveServer.everyPlan') },
              ...plans.map(plan => ({ value: `plan:${plan}`, label: plan || t('xwhmServer.moveServer.noPlan') })),
            ]}
          />
        )}
      </>}
      emptyTitle={t(rows.length ? 'xwhmServer.moveServer.noMatch' : 'xwhmServer.moveServer.empty')}
      emptyDescription={rows.length ? undefined : t(inventory?.source.panel === 'linux' ? 'xwhmServer.moveServer.emptySite' : 'xwhmServer.moveServer.emptyAccount')}
      emptyAction={rows.length > 0 && <Button onClick={() => { setStateFilter(''); setPlanFilter(null) }}>{t('common.clearAll')}</Button>}
    />
  )

  const move = data && (!endpoint ? (
    <>
      {!enabled && <p className="text-warn">{t('xwhmServer.moveServer.unavailable')}</p>}
      <SourceStart known={known} enabled={enabled} reading={reading} error={readError} focused={acted} onRead={source => { setActed(true); void read(source) }} />
    </>
  ) : (
    <>
      <SourceFactsCard
        endpoint={endpoint}
        source={inventory?.source ?? null}
        reading={reading !== null}
        error={readError}
        focused={acted}
        onRead={() => void read(endpoint)}
        onChange={() => {
          setActed(true)
          setEndpoint(null)
          setInventory(null)
          setReadError(null)
          forget()
        }}
      />
      {(rows.length > 0 || movesHere) && (
        <>
          {rows.length > 0 && (
            <StatStrip
              items={[
                { id: 'all', label: t('xwhmServer.moveServer.counts.all'), value: formatCount(counts.all, locale) },
                { id: 'moved', label: t('xwhmServer.moveServer.counts.moved'), value: formatCount(counts.moved, locale) },
                { id: 'moving', label: t('xwhmServer.moveServer.counts.moving'), value: formatCount(counts.moving, locale) },
                { id: 'failed', label: t('xwhmServer.moveServer.counts.failed'), value: formatCount(counts.failed, locale) },
                {
                  id: 'left',
                  label: t('xwhmServer.moveServer.counts.left'),
                  value: formatCount(counts.left, locale),
                  helper: counts.taken + counts.removed > 0 ? <>
                    {counts.taken > 0 && <span className="block">{t('xwhmServer.moveServer.takenHere', { count: counts.taken })}</span>}
                    {counts.removed > 0 && <span className="block">{t('xwhmServer.moveServer.removedHere', { count: counts.removed })}</span>}
                  </> : undefined,
                },
              ]}
            />
          )}
          {counts.moving > 0 && (
            <MoveRunningCard
              counts={countRows(runningRows(rows))}
              atWork={rows.filter(row => row.state === 'moving' && row.record?.state !== 'queued').length}
              jobs={rows.flatMap(row => {
                const job = row.state === 'moving' && jobs.find(({ id }) => id === row.record?.jobIds?.at(-1))
                return job ? [{ job, account: rowLabel(row) }] : []
              })}
              stopping={stopping}
              onStop={() => void stop()}
            />
          )}
          {movesHere && rows.length > 0 ? (
            // Beside the options the table needs room for its five columns; on a narrower page they stand under it.
            <div className="grid items-start gap-6 @min-[69rem]/page:grid-cols-[minmax(0,2fr)_minmax(0,1fr)]">
              {list}
              <div className="min-w-0 @min-[69rem]/page:sticky @min-[69rem]/page:top-20">
                <MoveOptionsCard
                  title={optionsTitle}
                  source={inventory.source}
                  plans={data.plans}
                  options={options}
                  onOptions={next => { setOptions(next); setReview(null); setMoveError(null) }}
                  chosen={chosen.length}
                  renaming={chosen.length === 1 && chosen[0]!.state === 'taken'}
                  accounts={taken}
                  left={left.length}
                  onChooseLeft={() => pick(new Set(left.map(rowId)))}
                  review={review}
                  error={moveError}
                  busy={starting}
                  enabled={enabled && !reading}
                  onStart={() => asked.length > 0 ? setAsking(true) : void start()}
                />
              </div>
            </div>
          ) : list}
        </>
      )}
      {inventory?.source.panel === 'cpanel' && <MoveServerSettings endpoint={endpoint} enabled={enabled && !reading} onChanged={() => void reload()} />}
      {inventory && (
        <MoveSitesDialog
          open={asking}
          onClose={() => setAsking(false)}
          accounts={asked}
          databasesRead={inventory.source.databasesRead}
          sites={sites}
          onSites={setSites}
          onStart={() => void start()}
        />
      )}
    </>
  ))

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={counts.moved + counts.failed > 0
          ? [{ id: 'report', label: t('xwhmServer.transferReport.download'), icon: <Download className="size-4" />, onSelect: () => void report() }]
          : []}
      />
      {loadError && !data ? (
        <ErrorState message={loadError.message} unknownOutcome={loadError.unknownOutcome} onRetry={() => void reload()} />
      ) : loading || !data ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <>
          {loadError && <p role="alert" className="text-warn">{t('xwhmServer.moveServer.stale')} {loadError.message}</p>}
          <Tabs
            items={[
              { value: 'move', label: t('xwhmServer.transferLog.tabs.move'), content: <div className="space-y-6">{move}</div> },
              { value: 'log', label: t('xwhmServer.transferLog.tabs.log'), content: <TransferLog records={records} jobs={jobs} /> },
            ]}
          />
        </>
      )}
    </div>
  )
}
