import { Gauge } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import {
  Bdi, Button, Card, CardBody, CardFooter, CardHeader, ConfirmDialog, DataTable, Dialog, LiveFormNotice, RangeField, Segmented, StatusBadge, Switch, type DataTableColumn,
} from '../../../components/index.ts'
import { ShareBar } from '../../../components/ShareBar.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { SlowQueries, type SlowQueriesView } from '../../xpanel/databases/SlowQueries.tsx'
import { useChange } from '../security/protection/change.ts'
import type { Change } from '../security/protection/firewall.ts'
import { SecurityPageShell } from '../security/shared.tsx'
import './messages.ts'
import type { WorkspacePageProps } from './shared.tsx'

/** Null is no limit. */
interface Limits {
  readonly connections: number | null
  readonly seconds: number | null
}

interface Policy extends Limits {
  readonly measure: boolean
  readonly accounts: Readonly<Record<string, Limits>>
}

interface AccountUse {
  readonly account: string
  readonly users: number
  readonly connections: number | null
  readonly running: number | null
  /** One of its users holds as many connections as it may. */
  readonly full: boolean
  readonly limits: Limits
  readonly own: boolean
  /** How long MariaDB worked for it; null while nobody counts. */
  readonly seconds: number | null
  readonly rowsRead: number | null
  readonly stopped: boolean | null
}

export interface DatabaseUseView {
  readonly revision: string
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly policy: Policy
  readonly server: { readonly connections: number | null; readonly mostConnections: number | null }
  readonly since: string | null
  /** Changes the server has not taken yet. */
  readonly waiting: number
  readonly rows: readonly AccountUse[]
}

const USE = '/api/server/databases/use'
/** What a limit begins with: enough for a busy shop, too little for one website to fill the server. */
const START: { readonly connections: number; readonly seconds: number } = { connections: 50, seconds: 300 }

function LimitFields({ limits, start, disabled, onChange, children }: {
  readonly limits: Limits
  readonly start: Limits
  readonly disabled: boolean
  readonly onChange: (part: Partial<Limits>) => void
  readonly children?: ReactNode
}) {
  const { t } = useI18n()
  return (
    <div className="grid items-start gap-x-8 gap-y-6 @min-[50rem]/page:grid-cols-2 @min-[58rem]/page:grid-cols-3">
      <RangeField label={t('xwhmSoftware.dbUse.connections')} unit={t('xwhmSoftware.dbUse.atOnce')} hint={t('xwhmSoftware.dbUse.connectionsHint')}
        value={limits.connections} base={null} start={start.connections ?? START.connections} min={1} max={10_000} reach={500} disabled={disabled} onChange={connections => onChange({ connections })} />
      <RangeField label={t('xwhmSoftware.dbUse.queryTime')} unit={t('xwhmSoftware.dbUse.inSeconds')} hint={t('xwhmSoftware.dbUse.queryTimeHint')}
        value={limits.seconds} base={null} start={start.seconds ?? START.seconds} min={1} max={86_400} reach={3600} disabled={disabled} onChange={seconds => onChange({ seconds })} />
      {children}
    </div>
  )
}

/** The limits of one account: those of every account, or its own. */
function AccountLimits({ row, everyone, change, onClose }: {
  readonly row: AccountUse
  readonly everyone: Limits
  readonly change: Change
  readonly onClose: () => void
}) {
  const { t } = useI18n()
  const [own, setOwn] = useState(row.own)
  const [limits, setLimits] = useState(row.limits)
  const [busy, setBusy] = useState(false)
  const save = async () => {
    setBusy(true)
    const saved = await change(() => apiPost(`${USE}/account`, own ? { account: row.account, ...limits } : { account: row.account, own: false }), t('xwhmSoftware.dbUse.saved'))
    setBusy(false)
    if (saved) onClose()
  }
  return (
    <Dialog open onOpenChange={next => { if (!next) onClose() }} busy={busy}
      title={t('xwhmSoftware.dbUse.limitsOf', { account: row.account })}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" loading={busy} onClick={() => void save()}>{t('common.save')}</Button>
      </>}>
      <div className="grid gap-6">
        <div><Segmented label={t('xwhmSoftware.dbUse.whichLimits')} value={own ? 'own' : 'everyone'} disabled={busy} onChange={next => setOwn(next === 'own')}
          options={[{ value: 'everyone', label: t('xwhmSoftware.dbUse.likeEveryone') }, { value: 'own', label: t('xwhmSoftware.dbUse.ownLimits') }]} /></div>
        {own ? <LimitFields limits={limits} start={everyone} disabled={busy} onChange={part => setLimits({ ...limits, ...part })} />
          : <p className="text-[14px] leading-(--ds-lh-14) text-text"><LimitText limits={everyone} /></p>}
      </div>
    </Dialog>
  )
}

function LimitText({ limits: { connections, seconds } }: { readonly limits: Limits }) {
  const { t, locale } = useI18n()
  const held = connections === null ? null : t('xwhmSoftware.dbUse.countConnections', { count: formatNumber(connections, locale) })
  const time = seconds === null ? null : t('xwhmSoftware.dbUse.perQuery', { time: formatDuration(seconds, locale) })
  return <>{held && time ? t('xwhmSoftware.dbUse.both', { held, time }) : held ?? time ?? t('forms.noLimit')}</>
}

/** The limits of every account without its own, and whether MariaDB counts its work. */
function EveryAccount({ data, change, saving }: { readonly data: DatabaseUseView; readonly change: Change; readonly saving: boolean }) {
  const { t } = useI18n()
  const saved = useMemo(() => ({ connections: data.policy.connections, seconds: data.policy.seconds, measure: data.policy.measure, revision: data.revision }), [data.policy, data.revision])
  const form = useLiveForm(saved, saved)
  const { revision, ...values } = form.values
  const save = () => change(async () => {
    await apiPut(USE, { policy: { ...values, accounts: data.policy.accounts }, expectedRevision: revision })
    form.markSaved()
  }, t('xwhmSoftware.dbUse.saved'))
  return (
    <Card>
      <CardHeader title={t('xwhmSoftware.dbUse.everyAccount')} subtitle={t('xwhmSoftware.dbUse.everyAccountHint')} />
      <CardBody>
        <div className="space-y-6">
          <LiveFormNotice form={form} />
          <LimitFields limits={form.values} start={START} disabled={saving} onChange={part => {
            if (part.connections !== undefined) form.set('connections', part.connections)
            if (part.seconds !== undefined) form.set('seconds', part.seconds)
          }}>
            <Switch checked={form.values.measure} disabled={saving} onCheckedChange={measure => form.set('measure', measure)}
              label={t('xwhmSoftware.dbUse.measure')} description={t('xwhmSoftware.dbUse.measureHint')} />
          </LimitFields>
        </div>
      </CardBody>
      <CardFooter>
        {form.dirty && <Button variant="secondary" disabled={saving} onClick={form.discard}>{t('common.discard')}</Button>}
        <Button variant="primary" loading={saving && form.dirty} disabled={saving || !form.dirty} onClick={() => void save()}>{t('common.save')}</Button>
      </CardFooter>
    </Card>
  )
}

/** Turns the slow query log on. MariaDB reads that setting only when it starts. */
function RecordSlowQueries() {
  const { t } = useI18n()
  const [asked, setAsked] = useState(false)
  const { change } = useChange(async () => undefined)
  const record = async () => {
    const done = await change(async () => {
      const saved = await apiGet<{ values: Record<string, unknown>; revision: string }>('/api/server/tweak-settings')
      const values: Record<string, unknown> = { ...saved.values, 'sql.slowQueryLog': true }
      await apiPut('/api/server/tweak-settings', { values, expectedRevision: saved.revision })
    }, t('xwhmSoftware.dbUse.recording'))
    if (done) setAsked(false)
  }
  return <>
    <Button variant="primary" onClick={() => setAsked(true)}>{t('xwhmSoftware.dbUse.record')}</Button>
    <ConfirmDialog open={asked} onOpenChange={setAsked} title={t('xwhmSoftware.dbUse.record')} description={t('xwhmSoftware.dbUse.recordEffect')}
      targetLabel="MariaDB" reversible confirmLabel={t('xwhmSoftware.dbUse.record')} onConfirm={record} />
  </>
}

const readSlow = (signal: AbortSignal) => apiGet<SlowQueriesView>('/api/server/databases/slow-queries', { signal })

export default function DatabaseUsePage(props: WorkspacePageProps) {
  const { t, locale } = useI18n()
  const { data, loading, error, reload } = useLiveResource(signal => apiGet<DatabaseUseView>(USE, { signal }), { everyMs: 15_000 })
  const { saving, change } = useChange(reload)
  const [open, setOpen] = useState<AccountUse | null>(null)
  const rows = data?.rows ?? []
  const full = rows.filter(row => row.full).length
  const busiest = Math.max(...rows.map(row => row.seconds ?? 0), 0.1)
  const measured = data?.since != null
  const columns: readonly DataTableColumn<AccountUse>[] = [
    {
      id: 'account', header: t('xwhmSoftware.dbUse.account'), sortValue: row => row.account, mobileRole: 'primary',
      cell: row => (
        <span className="grid min-w-0 gap-1">
          <Bdi className="font-medium text-text">{row.account}</Bdi>
          {row.own && <span className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSoftware.dbUse.itsOwn')} <LimitText limits={row.limits} /></span>}
          {row.full && <span><StatusBadge tone="warn" label={t('xwhmSoftware.dbUse.atLimit')} /></span>}
          {row.stopped && <span className="text-[13px] leading-(--ds-lh-13) text-warn">{t('xwhmSoftware.dbUse.stopped')}</span>}
        </span>
      ),
    },
    ...(measured ? [{
      id: 'work', header: t('xwhmSoftware.dbUse.worked'), numeric: true, phone: 'under', phoneLabel: true, sortValue: (row: AccountUse) => row.seconds ?? 0,
      cell: (row: AccountUse) => (
        <span className="inline-grid w-20 gap-1">
          <span>{formatDuration(row.seconds ?? 0, locale)}</span>
          <ShareBar percent={(row.seconds ?? 0) / busiest * 100} />
        </span>
      ),
    } as const] : []),
    { id: 'now', header: t('xwhmSoftware.dbUse.connections'), numeric: true, phoneLabel: true, phone: 'under', sortValue: row => row.connections ?? 0, cell: row => formatNumber(row.connections ?? 0, locale) },
  ]
  return (
    <SecurityPageShell {...props} loading={loading && !data} error={data ? null : error} onRetry={() => void reload()}
      statusPill={!data ? <></>
        : data.state === 'unavailable' ? <StatusBadge tone="bad" label={t('xwhmSoftware.dbUse.noAnswer')} />
        : full > 0 ? <StatusBadge tone="warn" label={t('xwhmSoftware.dbUse.accountsFull', { count: formatNumber(full, locale) })} />
        : <StatusBadge tone="ok" label={t('xwhmSoftware.dbUse.roomForAll')} />}
      tools={data?.server.connections != null && data.server.mostConnections != null && (
        <span className="inline-flex items-center gap-2 text-[13px] leading-(--ds-lh-13) tabular-nums text-text-2">
          <Gauge className="size-4" aria-hidden="true" />
          {t('xwhmSoftware.dbUse.serverNow', { count: formatNumber(data.server.connections, locale), most: formatNumber(data.server.mostConnections, locale) })}
        </span>
      )}>
      {data && <>
        <DataTable rows={rows} columns={columns} getRowId={row => row.account} getRowLabel={row => row.account} pageSize={10} scrollRegionLabel={t('xwhmSoftware.dbUse.accounts')}
          searchable={rows.length > 9} searchMatcher={(row, query) => row.account.toLowerCase().includes(query)}
          toolbarExtra={(
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {data.since ? <>{t('xwhmSoftware.dbUse.countedSince')} <Bdi className="whitespace-nowrap">{formatDateTime(data.since, locale)}</Bdi></> : t('xwhmSoftware.dbUse.notCounted')}
            </p>
          )}
          rowActions={[{ id: 'limits', action: row => <Button size="sm" variant="secondary" disabled={saving} onClick={() => setOpen(row)}>{t('xwhmSoftware.dbUse.setLimits')}</Button> }]}
          emptyTitle={t('xwhmSoftware.dbUse.noUsers')} emptyDescription={t('xwhmSoftware.dbUse.noUsersWhy')} />
        <EveryAccount data={data} change={change} saving={saving} />
        <SlowQueries server read={readSlow} off={<RecordSlowQueries />} />
        {open && <AccountLimits key={open.account} row={open} everyone={data.policy} change={change} onClose={() => setOpen(null)} />}
      </>}
    </SecurityPageShell>
  )
}
