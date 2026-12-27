import { useEffect, useRef, useState } from 'react'
import { Bdi, Button, DataTable, Field, Input, IsolatedText, StatusBadge, useToast, type DataTableColumn } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

interface SourceAccount {
  readonly user: string
  /** Its name at the source, when that is not the one used here: a login, or a domain where accounts are named so. */
  readonly sourceAccount?: string | null
  readonly domain?: string | null
  readonly plan?: string
  readonly diskBytes: number | null
  readonly suspended?: boolean
  readonly databases?: readonly { readonly name: string; readonly bytes: number | null }[]
}

interface Endpoint {
  readonly host: string
  readonly port: number
  readonly hostKeyFingerprint: string
}

export interface SourceInventory {
  readonly source: {
    readonly panel: 'cpanel' | 'linux' | 'xpanel' | 'directadmin' | 'plesk' | 'hestia' | 'cyberpanel' | 'aapanel'
    /** A panel the import does not read, on a server listed as one without a panel. */
    readonly otherPanel?: string | null
    /** What the source holds and the list does not offer: names this server cannot take, sites without a folder. */
    readonly unlisted?: readonly string[]
    /** How many more there are than [unlisted] names. */
    readonly unlistedMore?: number
    readonly os: string | null
    readonly freeBytes: number | null
    readonly stagingFreeBytes: number | null
    readonly importLimit: number
    readonly tools: readonly string[]
    readonly databasesRead: boolean
  }
  readonly accounts: readonly SourceAccount[]
}

interface PlannedAccount extends Omit<SourceAccount, 'databases'> {
  readonly databases: readonly string[] | null
  readonly method: 'tar' | 'site' | 'panel' | 'panelStream'
}

interface TransferReview {
  readonly source: SourceInventory['source']
  readonly accounts: readonly PlannedAccount[]
  readonly targetUsername: string | null
  readonly digest: string
  readonly parallelism: number
  readonly stagingRequiredBytes: number
  readonly blocking: readonly string[]
  readonly warnings: readonly string[]
}

type SiteChoice = { readonly domain: string; readonly databases: readonly string[] }
type Sites = Readonly<Record<string, SiteChoice>>
const emptySite: SiteChoice = { domain: '', databases: [] }

export function completeTransferReview(plan: TransferReview, selected: number): boolean {
  return Boolean(plan.digest) && Array.isArray(plan.blocking) && Array.isArray(plan.warnings)
    && Array.isArray(plan.accounts) && plan.accounts.length === selected && selected > 0
    && Number.isFinite(plan.source?.importLimit) && plan.source.importLimit > 0
    && Number.isFinite(plan.stagingRequiredBytes) && plan.stagingRequiredBytes > 0
}

function siteFor(sites: Sites, user: string) {
  return Object.hasOwn(sites, user) ? sites[user]! : emptySite
}

/** The folders of a server without a panel that no web server is seen to serve: their domain is asked. */
const withoutDomain = (rows: readonly SourceAccount[]) => rows.filter(row => !row.sourceAccount)

export function transferRequest(endpoint: Endpoint, rows: readonly SourceAccount[], target: string, sites?: Sites) {
  const typed = sites ? withoutDomain(rows) : []
  return {
    ...endpoint,
    ...(rows.length === 1
      ? { cpanelUser: rows[0]!.user, ...(target.trim() ? { targetUsername: target.trim() } : {}) }
      : { cpanelUsers: rows.map(row => row.user) }),
    ...(sites && typed.length > 0 && {
      sites: Object.fromEntries(typed.map(({ user }) => {
        const site = siteFor(sites, user)
        return [user, { domain: site.domain.trim(), databases: site.databases }]
      })),
    }),
  }
}

interface Props {
  readonly endpoint: Endpoint
  readonly inventory: SourceInventory
  readonly target: string
  readonly busy: boolean
  readonly enabled: boolean
  readonly onBusy: (busy: boolean) => void
  readonly onStarted: (id: string) => void
}

export function TransferSourcePlan({ endpoint, inventory, target, busy, enabled, onBusy, onStarted }: Props) {
  const { t, locale } = useI18n()
  const { pushToast } = useToast()
  const [picked, setPicked] = useState<readonly SourceAccount[]>([])
  const [sites, setSites] = useState<Sites>({})
  const [review, setReview] = useState<TransferReview | null>(null)
  const [error, setError] = useState<string | null>(null)
  const title = useRef<HTMLHeadingElement>(null)
  const source = review?.source ?? inventory.source
  const plain = source.panel === 'linux'
  const asked = (rows: readonly SourceAccount[]) => plain ? withoutDomain(rows) : []
  const supported = source.panel !== 'xpanel'
  const panel = { cpanel: 'cPanel', linux: t('xwhmServer.sourcePlan.noPanel'), xpanel: 'xPanel', directadmin: 'DirectAdmin', plesk: 'Plesk', hestia: 'HestiaCP', cyberpanel: 'CyberPanel', aapanel: 'aaPanel' }[source.panel]
  const size = (n: number | null) => n === null || !Number.isFinite(n) ? t('xwhmServer.sourcePlan.unknown') : <Bdi>{formatBytes(n, locale)}</Bdi>
  const heading = review ? t('xwhmServer.sourcePlan.review') : picked.length ? t('xwhmServer.sourcePlan.siteSettings') : t('xwhmServer.sourcePlan.inventory')
  useEffect(() => { title.current?.focus() }, [heading])

  const send = async (rows: readonly SourceAccount[], digest?: string) => {
    if (busy || !enabled) return
    setError(null)
    onBusy(true)
    const request = transferRequest(endpoint, rows, target, plain ? sites : undefined)
    const path = '/api/transfers/cpanel-imports/ssh'
    try {
      if (!digest) {
        const next = await apiPost<TransferReview>(path, request)
        if (!completeTransferReview(next, rows.length)) throw new Error(t('xwhmServer.sourcePlan.incomplete'))
        setPicked(rows)
        setReview(next)
        return
      }
      const result = await apiPost<{ cpanelImports: readonly { readonly id: string }[] }>(path, { ...request, reviewDigest: digest })
      if (!result.cpanelImports?.[0]?.id || result.cpanelImports.length !== rows.length) throw new Error(t('xwhmServer.sourcePlan.unknownResult'))
      setPicked([])
      setSites({})
      setReview(null)
      onStarted(result.cpanelImports[0].id)
      pushToast({ tone: 'ok', title: t('xwhmServer.sourcePlan.started') })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setError(digest && info.unknownOutcome ? t('xwhmServer.sourcePlan.unknownResult') : info.message)
      setReview(null)
      if (!asked(rows).length) setPicked([])
    } finally {
      onBusy(false)
    }
  }

  const choose = (rows: readonly SourceAccount[]) => {
    setError(null)
    if (rows.length > 50) return setError(t('xwhmServer.sourcePlan.limitSelection'))
    if (asked(rows).length) setPicked(rows)
    else void send(rows)
  }

  const columns = <T extends Omit<SourceAccount, 'databases'>>(sortable: boolean): DataTableColumn<T>[] => [
    {
      id: 'user', header: t('xwhmServer.sourcePlan.account'), mobileRole: 'primary', sortValue: sortable ? a => a.user : undefined,
      cell: a => <div className="grid gap-1">
        <Bdi className="font-mono font-medium">{a.user}</Bdi>
        {a.sourceAccount && ![a.user, a.domain].includes(a.sourceAccount) && <Bdi className="font-mono text-muted">{a.sourceAccount}</Bdi>}
        {a.domain && <Bdi className="font-mono text-muted">{a.domain}</Bdi>}
        {a.suspended && <StatusBadge tone="warn" label={t('xwhmServer.sourcePlan.suspended')} />}
      </div>,
    },
    { id: 'disk', header: t('xwhmServer.sourcePlan.size'), mobileRole: 'metric', numeric: true, cell: a => size(a.diskBytes), sortValue: sortable ? a => a.diskBytes ?? -1 : undefined },
  ]
  const inventoryColumns = columns<SourceAccount>(true)
  if (!plain) inventoryColumns.push({ id: 'plan', header: t('xwhmServer.sourcePlan.plan'), mobileRole: 'secondary', cell: a => <Bdi>{a.plan || '—'}</Bdi> })
  const reviewColumns = columns<PlannedAccount>(false)
  reviewColumns.push({
    id: 'method', header: t('xwhmServer.sourcePlan.method'), mobileRole: 'secondary',
    cell: row => <div className="grid gap-1">
      <span><IsolatedText text={t(`xwhmServer.sourcePlan.methods.${row.method}`)} tokens={['pkgacct', 'tar', 'public_html']} /></span>
      {row.databases && (row.databases.length ? row.databases.map(db => <Bdi key={db}>{db}</Bdi>) : t('xwhmServer.sourcePlan.filesOnly'))}
    </div>,
  })
  const facts = [
    [t('xwhmServer.sourcePlan.panel'), plain ? panel : <Bdi>{panel}</Bdi>],
    [t('xwhmServer.sourcePlan.os'), source.os ? <Bdi>{source.os}</Bdi> : t('xwhmServer.sourcePlan.unknown')],
    [t('xwhmServer.sourcePlan.free'), size(source.freeBytes)],
    [t('xwhmServer.sourcePlan.staging'), size(source.stagingFreeBytes)],
    ...(review ? [
      [t('xwhmServer.sourcePlan.required'), size(review.stagingRequiredBytes)],
      [t('xwhmServer.sourcePlan.importLimit'), size(source.importLimit)],
    ] : []),
    [t('xwhmServer.sourcePlan.available'), <Bdi>{source.tools.join(', ') || '—'}</Bdi>],
    ...(review ? [[t('xwhmServer.sourcePlan.workers'), <Bdi>{review.parallelism}</Bdi>]] : []),
    ...(review?.targetUsername ? [[t('xwhmServer.sourcePlan.target'), <Bdi>{review.targetUsername}</Bdi>]] : []),
  ] as const

  return (
    <fieldset disabled={busy || !enabled} className="grid min-w-0 gap-6" aria-busy={busy}>
      <h3 ref={title} tabIndex={-1} className="text-[16px] font-semibold">{heading}</h3>
      <dl className="grid grid-cols-2 gap-4 @min-[68rem]/wizard:grid-cols-3">
        {facts.map(([label, value]) => <div key={String(label)} className="grid content-start gap-2 min-w-0">
          <dt className="text-muted">{label}</dt>
          <dd className="font-medium wrap-anywhere">{value}</dd>
        </div>)}
      </dl>
      {source.otherPanel && <p className="text-warn">{t('xwhmServer.sourcePlan.otherPanel', { panel: source.otherPanel })}</p>}
      {Boolean(source.unlisted?.length) && <p className="wrap-anywhere text-warn">
        <IsolatedText text={t('xwhmServer.sourcePlan.unlisted', { names: source.unlisted!.join(', ') })} tokens={[source.unlisted!.join(', ')]} />
        {Boolean(source.unlistedMore) && <> {t('xwhmServer.sourcePlan.unlistedMore', { count: source.unlistedMore! })}</>}
      </p>}
      {error && <p role="alert" className="text-bad">{error}</p>}
      {!supported ? <p role="status">{t('xwhmServer.sourcePlan.linked')}</p>
        : review ? <>
          {review.blocking.map(code => <p role="alert" key={code} className="text-bad">{t(`xwhmServer.sourcePlan.checks.${code}`)}</p>)}
          {review.warnings.map(code => <p key={code} className="text-warn">{t(`xwhmServer.sourcePlan.checks.${code}`)}</p>)}
          <DataTable rows={review.accounts} columns={reviewColumns} getRowId={a => a.user} searchable={false} scrollRegionLabel={heading} />
          <p className="text-muted">{t('xwhmServer.sourcePlan.explain')}</p>
          <div className="flex flex-wrap gap-4">
            <Button onClick={() => { setReview(null); if (!asked(picked).length) setPicked([]) }}>{t('common.back')}</Button>
            <Button variant="primary" disabled={busy || review.blocking.length > 0} onClick={() => void send(picked, review.digest)}>{t('xwhmServer.sourcePlan.confirm')}</Button>
          </div>
        </> : picked.length > 0 ? <>
          <p><IsolatedText text={t('xwhmServer.sourcePlan.scope')} tokens={['public_html']} /></p>
          {!source.databasesRead && <p className="text-warn">{t('xwhmServer.sourcePlan.checks.databases')}</p>}
          <div className="grid gap-6 @min-[32rem]/wizard:grid-cols-2">
            {asked(picked).map(a => {
              const site = siteFor(sites, a.user)
              const update = (patch: Partial<SiteChoice>) => setSites(prev => ({ ...prev, [a.user]: { ...site, ...patch } }))
              return <div key={a.user} className="grid content-start gap-4 min-w-0">
                <Field required label={<>{t('xwhmServer.sourcePlan.domain')} <Bdi>{a.user}</Bdi></>}>
                  {({ id }) => <Input id={id} technicalLtr required value={site.domain} onChange={e => update({ domain: e.target.value })} />}
                </Field>
                {a.databases?.map(db => <label key={db.name} className="flex gap-2 items-center min-h-[44px]">
                  <input type="checkbox" checked={site.databases.includes(db.name)} onChange={e => update({ databases: e.target.checked
                    ? [...site.databases, db.name] : site.databases.filter(name => name !== db.name) })} />
                  <span className="min-w-0 wrap-anywhere"><Bdi>{db.name}</Bdi> <span className="text-muted">{size(db.bytes)}</span></span>
                </label>)}
              </div>
            })}
          </div>
          <div className="flex flex-wrap gap-4">
            <Button onClick={() => { setPicked([]); setError(null) }}>{t('common.back')}</Button>
            <Button variant="primary" disabled={asked(picked).some(a => !siteFor(sites, a.user).domain.trim())} onClick={() => void send(picked)}>{t('xwhmServer.sourcePlan.review')}</Button>
          </div>
        </> : <DataTable
          rows={inventory.accounts}
          columns={inventoryColumns}
          getRowId={a => a.user}
          getRowLabel={a => [a.user, a.domain].filter(Boolean).join(' ')}
          selectable
          searchable={inventory.accounts.length > 10}
          bulkActions={[{ id: 'review', label: asked(inventory.accounts).length ? t('xwhmServer.sourcePlan.siteSettings') : t('xwhmServer.sourcePlan.review'), onAction: choose }]}
          emptyTitle={t('xwhmServer.sourcePlan.empty')}
          emptyDescription={t(plain ? 'xwhmServer.sourcePlan.emptySite' : 'xwhmServer.sourcePlan.emptyAccount')}
          scrollRegionLabel={heading}
        />}
    </fieldset>
  )
}
