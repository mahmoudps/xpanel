import { Plus, X } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, Columns, ConfirmDialog, DataTable, Dialog, EmptyState, ErrorState, Field, Form, Input, OptionCards,
  Select, Skeleton, StatusBadge, useForm, type DataTableColumn,
} from '../../../../components/index.ts'
import { apiGet, apiPut } from '../../../../lib/api-client.ts'
import { isNetwork } from '../../../../lib/form-rules.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { useChange } from './change.ts'
import { portName, useNames } from './names.ts'

export type WatchMode = 'off' | 'watch' | 'block'

interface Allowed { readonly address?: string; readonly port?: number; readonly account?: string }

interface OutgoingPolicy {
  readonly mode: WatchMode
  readonly accounts: Readonly<Record<string, WatchMode>>
  readonly allowed: readonly Allowed[]
}

interface OutgoingAccount {
  readonly id: string
  readonly username: string
  readonly mode: WatchMode
  readonly ownMode: WatchMode | null
  readonly readyAt: string | null
  readonly watched: number
  readonly refused: number
}

interface Destination {
  readonly account: string
  readonly username: string | null
  readonly address: string
  readonly port: number
  readonly protocol: string
  readonly country: string | null
  readonly refused: boolean
  readonly hits: number
  readonly last: string
}

interface OutgoingView {
  readonly revision: string
  readonly policy: OutgoingPolicy
  readonly application: 'applied' | 'drift'
  readonly readyAt: string | null
  readonly accounts: readonly OutgoingAccount[]
  readonly rows: readonly Destination[]
  readonly observedAt: string
}

const PATH = '/api/server/sec/outgoing'
const EVERY = '*'

/** What the websites connect to, and whether an unusual destination is refused. */
export function Outgoing() {
  const { t, locale, formatNum, formatTs } = useSecurityText()
  const names = useNames()
  const [account, setAccount] = useState(EVERY)
  const [blocking, setBlocking] = useState<{ readonly policy: OutgoingPolicy; readonly target: string; readonly count: number } | null>(null)
  const [allowing, setAllowing] = useState<Allowed | null>(null)
  const { data, error, reload } = useLiveResource(
    signal => apiGet<OutgoingView>(account === EVERY ? PATH : `${PATH}?account=${encodeURIComponent(account)}`, { signal }),
    { everyMs: 30_000, deps: [account] })
  const { saving, change } = useChange(reload)
  if (!data) return error ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-80" />

  const { policy } = data
  const ready = (at: string | null) => at !== null && at <= data.observedAt
  const save = (next: OutgoingPolicy) => change(() => apiPut(PATH, { policy: next, expectedRevision: data.revision }), t('xwhmSecurity.protection.outgoingSaved'))
  const modes = { off: t('xwhmSecurity.protection.modeOff'), watch: t('xwhmSecurity.protection.modeWatch'), block: t('xwhmSecurity.protection.block') }
  const chooseMode = (mode: WatchMode) => {
    const next = { ...policy, mode }
    if (mode !== 'block') return void save(next)
    const followers = data.accounts.filter(one => one.ownMode === null)
    setBlocking({ policy: next, target: t('xwhmSecurity.protection.accountsWithoutChoice'), count: followers.reduce((sum, one) => sum + one.watched, 0) })
  }
  const chooseAccount = (one: OutgoingAccount, mode: string) => {
    const { [one.id]: _, ...others } = policy.accounts
    const next = { ...policy, accounts: mode === EVERY ? others : { ...others, [one.id]: mode as WatchMode } }
    if (mode === 'block' && one.mode !== 'block') setBlocking({ policy: next, target: one.username, count: one.watched })
    else void save(next)
  }
  const nameOf = (id: string) => data.accounts.find(one => one.id === id)?.username ?? id

  const destinations: readonly DataTableColumn<Destination>[] = [
    {
      id: 'address', header: t('xwhmSecurity.protection.destination'), sortValue: row => row.address, mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <Bdi className="font-mono font-semibold text-text wrap-anywhere">{row.address}</Bdi>
          {row.country && <div className="text-[13px] leading-(--ds-lh-13) text-text-2">{names.country(row.country)}</div>}
        </div>
      ),
    },
    {
      id: 'port', header: t('xwhmSecurity.protection.port'), sortValue: row => row.port, mobileRole: 'detail', phone: 'under',
      cell: row => <Bdi className="whitespace-nowrap">{portName(String(row.port))}{row.protocol === 'udp' && ' · UDP'}</Bdi>,
    },
    { id: 'account', header: t('xwhmSecurity.common.account'), sortValue: row => row.username ?? '', mobileRole: 'detail', phone: 'under', cell: row => <Bdi>{row.username ?? '—'}</Bdi> },
    { id: 'times', header: t('xwhmSecurity.protection.times'), numeric: true, sortValue: row => row.hits, mobileRole: 'metric', phone: 'under', phoneLabel: true, cell: row => formatNum(row.hits) },
    { id: 'last', header: t('xwhmSecurity.protection.lastTime'), sortValue: row => row.last, mobileRole: 'detail', phone: 'under', cell: row => <Bdi className="whitespace-nowrap">{formatTs(row.last)}</Bdi> },
    {
      id: 'state', header: t('xwhmSecurity.protection.whatHappened'), sortValue: row => Number(row.refused), mobileRole: 'detail', phone: 'under',
      cell: row => row.refused
        ? <StatusBadge tone="bad" label={t('xwhmSecurity.protection.refusedConnection')} />
        : <StatusBadge tone="neutral" label={t('xwhmSecurity.protection.gateWatched')} />,
    },
  ]
  const accounts: readonly DataTableColumn<OutgoingAccount>[] = [
    { id: 'name', header: t('xwhmSecurity.common.account'), sortValue: row => row.username, mobileRole: 'primary', cell: row => <Bdi className="font-semibold text-text">{row.username}</Bdi> },
    { id: 'seen', header: t('xwhmSecurity.protection.unusualConnections'), numeric: true, sortValue: row => row.watched + row.refused, mobileRole: 'metric', phone: 'under', phoneLabel: true, cell: row => formatNum(row.watched + row.refused) },
    {
      id: 'mode', header: t('xwhmSecurity.protection.countryMode'), sortValue: row => row.mode, mobileRole: 'detail',
      cell: row => (
        <Select ariaLabel={t('xwhmSecurity.protection.modeOfAccount', { account: row.username })} disabled={saving} value={row.ownMode ?? EVERY}
          onValueChange={mode => chooseAccount(row, mode)}
          options={[
            { value: EVERY, label: t('xwhmSecurity.protection.sameAsServer', { mode: modes[policy.mode] }) },
            { value: 'off', label: modes.off },
            { value: 'watch', label: modes.watch },
            { value: 'block', label: modes.block, disabled: row.mode !== 'block' && !ready(row.readyAt) },
          ]} />
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <Card>
        <CardHeader title={t('xwhmSecurity.protection.outgoing')} subtitle={t('xwhmSecurity.protection.outgoingHint')}
          actions={data.application === 'drift' && <StatusBadge tone="warn" label={t('xwhmSecurity.protection.notInForce')} />} />
        <CardBody className="space-y-4">
          <OptionCards inRow legend={t('xwhmSecurity.protection.outgoingMode')} value={policy.mode} disabled={saving} onChange={chooseMode}
            options={[
              { value: 'off', title: modes.off, note: t('xwhmSecurity.protection.outgoingOffHint') },
              { value: 'watch', title: modes.watch, note: t('xwhmSecurity.protection.outgoingWatchHint') },
              { value: 'block', title: modes.block, note: t('xwhmSecurity.protection.outgoingBlockHint'), disabled: policy.mode !== 'block' && !ready(data.readyAt) },
            ]} />
          {policy.mode !== 'block' && !ready(data.readyAt) && (
            <p className="text-[14px] leading-(--ds-lh-14) text-text-2">
              {data.readyAt
                ? <>{t('xwhmSecurity.protection.canBlockFrom')} <Bdi className="whitespace-nowrap font-medium text-text">{formatTs(data.readyAt)}</Bdi></>
                : t('xwhmSecurity.protection.watchBeforeBlock')}
            </p>
          )}
        </CardBody>
      </Card>

      <DataTable
        rows={data.rows} columns={destinations}
        getRowId={row => `${row.account} ${row.address} ${row.port} ${row.protocol} ${row.refused}`}
        getRowLabel={row => row.address}
        rowActions={[{
          id: 'allow',
          action: row => (
            <Button variant="secondary" size="sm" disabled={saving} onClick={() => setAllowing({ address: row.address, port: row.port, account: row.account })}>
              {t('xwhmSecurity.protection.allow')}
            </Button>
          ),
        }]}
        toolbarExtra={data.accounts.length > 1 && (
          <Select ariaLabel={t('xwhmSecurity.common.account')} value={account} onValueChange={setAccount}
            options={[{ value: EVERY, label: t('xwhmSecurity.protection.everyAccount') }, ...data.accounts.map(one => ({ value: one.id, label: one.username, technical: true }))]} />
        )}
        searchPlaceholder={t('xwhmSecurity.protection.searchDestinations')}
        searchMatcher={(row, query) => [row.address, String(row.port), row.username ?? '', row.country ? names.country(row.country).toLowerCase() : ''].some(text => text.includes(query))}
        emptyTitle={t('xwhmSecurity.protection.noDestinations')}
        emptyDescription={policy.mode === 'off' ? t('xwhmSecurity.protection.outgoingOffHint') : t('xwhmSecurity.protection.noDestinationsHint')}
      />

      <Columns split="7:5">
        <DataTable rows={data.accounts} columns={accounts} getRowId={row => row.id} getRowLabel={row => row.username} pageSize={10}
          searchPlaceholder={t('xwhmSecurity.protection.searchAccounts')} searchMatcher={(row, query) => row.username.includes(query)}
          emptyTitle={t('xwhmSecurity.protection.noAccounts')} />
        <Card>
          <CardHeader title={t('xwhmSecurity.protection.allowedDestinations')} subtitle={t('xwhmSecurity.protection.allowedDestinationsHint')}
            actions={(
              <Button variant="secondary" size="sm" disabled={saving} leadingIcon={<Plus className="size-4" aria-hidden="true" />} onClick={() => setAllowing({})}>
                {t('xwhmSecurity.protection.addDestination')}
              </Button>
            )} />
          <CardBody>
            {policy.allowed.length === 0 ? <EmptyState title={t('xwhmSecurity.protection.noAllowed')} /> : (
              <ul className="divide-y divide-line">
                {policy.allowed.map((one, index) => {
                  const label = one.address ?? t('xwhmSecurity.protection.everyAddress')
                  return (
                    <li key={`${one.address} ${one.port} ${one.account}`} className="flex items-center gap-4 py-3">
                      <div className="min-w-0 grow">
                        <Bdi className={`font-semibold text-text wrap-anywhere ${one.address ? 'font-mono' : ''}`}>{label}</Bdi>
                        <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                          {one.port ? <Bdi>{portName(String(one.port))}</Bdi> : t('xwhmSecurity.protection.everyPort')}
                          {' · '}
                          {one.account ? <Bdi>{nameOf(one.account)}</Bdi> : t('xwhmSecurity.protection.everyAccount')}
                        </p>
                      </div>
                      <Button variant="ghost" size="sm" disabled={saving} aria-label={t('xwhmSecurity.protection.removeName', { name: label })}
                        onClick={() => void save({ ...policy, allowed: policy.allowed.filter((_, at) => at !== index) })}>
                        <X className="size-4" aria-hidden="true" />
                      </Button>
                    </li>
                  )
                })}
              </ul>
            )}
          </CardBody>
        </Card>
      </Columns>

      <ConfirmDialog open={blocking !== null} onOpenChange={open => { if (!open) setBlocking(null) }} reversible
        title={t('xwhmSecurity.protection.blockOutgoing')} targetLabel={blocking?.target ?? ''} confirmLabel={t('xwhmSecurity.protection.block')}
        description={blocking?.count ? t('xwhmSecurity.protection.blockOutgoingEffect', { count: blocking.count }) : t('xwhmSecurity.protection.blockOutgoingNone')}
        onConfirm={async () => { if (blocking) await save(blocking.policy) }} />
      {allowing && (
        <AllowDialog first={allowing} accounts={data.accounts} busy={saving} onClose={() => setAllowing(null)}
          onAllow={async next => { if (await save({ ...policy, allowed: [...policy.allowed, next] })) setAllowing(null) }} />
      )}
    </div>
  )
}

function AllowDialog({ first, accounts, busy, onAllow, onClose }: {
  readonly first: Allowed
  readonly accounts: readonly OutgoingAccount[]
  readonly busy: boolean
  readonly onAllow: (allowed: Allowed) => Promise<void>
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const [address, setAddress] = useState(first.address ?? '')
  const [port, setPort] = useState(first.port ? String(first.port) : '')
  const [account, setAccount] = useState(first.account ?? EVERY)
  const place = address.trim()
  const number = Number(port)
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} busy={busy} title={t('xwhmSecurity.protection.allowDestination')}
      description={t('xwhmSecurity.protection.allowedDestinationsHint')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy}>{t('xwhmSecurity.protection.allow')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => {
        event.preventDefault()
        void onAllow({ ...place && { address: place }, ...port && { port: number }, ...account !== EVERY && { account } })
      }}>
        <div className="ds-form">
          <Field label={t('xwhmSecurity.protection.addressOrNetwork')} hint={t('xwhmSecurity.protection.emptyEveryAddress')}
            problem={!place && !port ? t('xwhmSecurity.protection.addressOrPort') : place && !isNetwork(place) ? t('forms.network') : null}>
            {field => <Input id={field.id} value={address} onChange={event => setAddress(event.target.value)} placeholder="203.0.113.7" technicalLtr autoComplete="off" />}
          </Field>
          <Field label={t('xwhmSecurity.protection.port')} hint={t('xwhmSecurity.protection.emptyEveryPort')}
            problem={port && !(Number.isInteger(number) && number >= 1 && number <= 65535) ? t('xwhmSecurity.protection.onePort') : null}>
            {field => <Input id={field.id} value={port} onChange={event => setPort(event.target.value.trim())} placeholder="3306" inputMode="numeric" technicalLtr autoComplete="off" />}
          </Field>
          <Field label={t('xwhmSecurity.common.account')}>
            {field => (
              <Select id={field.id} value={account} onValueChange={setAccount}
                options={[{ value: EVERY, label: t('xwhmSecurity.protection.everyAccount') }, ...accounts.map(one => ({ value: one.id, label: one.username, technical: true }))]} />
            )}
          </Field>
        </div>
      </Form>
    </Dialog>
  )
}
