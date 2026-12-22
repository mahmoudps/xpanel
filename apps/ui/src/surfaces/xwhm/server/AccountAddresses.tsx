import { ArrowRightLeft } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Select,
  Skeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { sendInBatches } from '../../../lib/batches.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { extractErrorInfo, formatCount, type ParsedErrorInfo } from './shared.tsx'
import './messages.ts'

export interface SiteAccount {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly ipv4: string
  readonly ipv6?: string | null
}

interface PoolAddress {
  readonly address: string
  readonly version: 4 | 6
  readonly role: 'shared' | 'dedicated' | 'mail'
  readonly reserved?: boolean
}

const KEEP = 'keep'
const NONE = 'none'
const FROM_RANGE = 'range:'

/** The most accounts one change names (`change_account_ips`). */
const CHANGE_LIMIT = 256

/**
 * Brings the selected accounts to the chosen addresses: fixed ones many at a time, the next free address of a range one
 * account after the other. `left` are the accounts without a confirmed result. When nothing is confirmed, it throws.
 */
export async function changeAddresses(accounts: readonly SiteAccount[], ipv4: string, ipv6: string): Promise<{ readonly left: readonly SiteAccount[]; readonly error?: unknown }> {
  const change = {
    ...(ipv4 !== KEEP && { ipv4 }),
    ...(ipv6 !== KEEP && !ipv6.startsWith(FROM_RANGE) && { ipv6: ipv6 === NONE ? null : ipv6 }),
  }
  const fixed = Object.keys(change).length === 0 ? null : await sendInBatches(accounts, CHANGE_LIMIT, batch =>
    apiPost('/api/ips/change-many', { changes: batch.map(({ id }) => ({ accountId: id, ...change })) }))
  if (!ipv6.startsWith(FROM_RANGE)) return fixed ?? { left: [] }
  if (fixed?.error !== undefined) return { left: accounts, error: fixed.error }
  const rangeId = ipv6.slice(FROM_RANGE.length)
  try {
    return await sendInBatches(accounts, 1, async batch => {
      for (const { id } of batch) await apiPost(`/api/accounts/${id}/ipv6`, { rangeId })
    })
  } catch (error) {
    if (!fixed) throw error
    return { left: accounts, error }
  }
}

/** The address each account's sites answer on, changed for one account, for many, or for a whole address. */
export function AccountAddresses({ pool, ranges, onChanged }: {
  readonly pool: readonly PoolAddress[]
  readonly ranges: readonly { readonly id: string; readonly cidr: string }[]
  readonly onChanged: () => Promise<void> | void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, loading, error, reload } = useLiveResource(
    signal => apiGet<{ accounts: readonly SiteAccount[] }>('/api/accounts', { signal }),
  )
  const [targets, setTargets] = useState<readonly SiteAccount[] | null>(null)
  const [single, setSingle] = useState(false)
  const [moving, setMoving] = useState(false)
  const [ipv4, setIpv4] = useState(KEEP)
  const [ipv6, setIpv6] = useState(KEEP)
  const [from, setFrom] = useState('')
  const [to, setTo] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ParsedErrorInfo | null>(null)

  const siteAddresses = pool.filter(entry => entry.role !== 'mail')
  const option = (entry: PoolAddress) => ({
    value: entry.address,
    label: `${entry.address} · ${stateLabel(locale, entry.role)}${entry.reserved ? ` · ${translate(locale, 'xwhmServer.accountAddresses.reserved')}` : ''}`,
    disabled: entry.reserved === true,
  })
  const family = (version: 4 | 6) => siteAddresses.filter(entry => entry.version === version).map(option)
  const fromEntry = siteAddresses.find(entry => entry.address === from)

  const open = (accounts: readonly SiteAccount[]) => {
    const only = accounts.length === 1 ? accounts[0] : undefined
    setIpv4(only?.ipv4 ?? KEEP)
    setIpv6(only ? only.ipv6 ?? NONE : KEEP)
    setFailure(null)
    setSingle(accounts.length === 1)
    setTargets(accounts)
  }

  const only = single ? targets?.[0] : undefined
  const chosenIpv4 = only && ipv4 === only.ipv4 ? KEEP : ipv4
  const chosenIpv6 = only && ipv6 === (only.ipv6 ?? NONE) ? KEEP : ipv6

  /** `work` answers why it is not finished, when only a part of it is done. */
  const run = async (work: () => Promise<ParsedErrorInfo | null>, done: string) => {
    setBusy(true)
    setFailure(null)
    try {
      const unfinished = await work()
      if (unfinished) return setFailure(unfinished)
      setTargets(null)
      setMoving(false)
      pushToast({ title: done, tone: 'ok' })
    } catch (err) {
      setFailure(extractErrorInfo(err, locale))
    } finally {
      setBusy(false)
      await Promise.all([reload(), onChanged()])
    }
  }

  const columns = useMemo<DataTableColumn<SiteAccount>[]>(() => [
    {
      id: 'account',
      header: translate(locale, 'xwhmServer.common.account'),
      cell: row => (
        <div className="min-w-0">
          <Bdi className="font-mono font-semibold text-text">{row.username}</Bdi>
          <div className="text-[12px] text-muted wrap-anywhere"><Bdi className="font-mono">{row.primaryDomain}</Bdi></div>
        </div>
      ),
      sortValue: row => row.username,
      mobileRole: 'primary',
    },
    {
      id: 'ipv4',
      header: 'IPv4',
      cell: row => <Bdi className="font-mono">{row.ipv4}</Bdi>,
      sortValue: row => row.ipv4,
      mobileRole: 'metric',
    },
    {
      id: 'ipv6',
      header: 'IPv6',
      cell: row => (row.ipv6 ? <Bdi className="font-mono wrap-anywhere">{row.ipv6}</Bdi> : <span className="text-muted">{translate(locale, 'xwhmServer.common.none')}</span>),
      sortValue: row => row.ipv6 ?? '',
      mobileRole: 'secondary',
    },
  ], [locale])

  const rowActions: readonly RowAction<SiteAccount>[] = [
    {
      id: 'change',
      action: row => (
        <Button size="sm" variant="secondary" onClick={() => open([row])} aria-label={`${translate(locale, 'xwhmServer.accountAddresses.changeAddress')}: ${row.username}`}>
          {translate(locale, 'xwhmServer.accountAddresses.changeAddress')}
        </Button>
      ),
    },
  ]

  if (error && !data) {
    const info = extractErrorInfo(error, locale)
    return <ErrorState message={info.message} unknownOutcome={info.unknownOutcome} onRetry={() => void reload()} />
  }
  if (loading && !data) return <Skeleton heightClass="h-64" />

  return (
    <>
      <DataTable
        rows={data?.accounts ?? []}
        columns={columns}
        rowActions={rowActions}
        getRowId={row => row.id}
        getRowLabel={row => row.username}
        searchMatcher={(row, q) => [row.username, row.primaryDomain, row.ipv4, row.ipv6 ?? ''].some(text => text.toLowerCase().includes(q))}
        selectable
        bulkActions={[{ id: 'change-address', label: translate(locale, 'xwhmServer.accountAddresses.changeAddress'), onAction: open }]}
        toolbarExtra={
          <Button
            variant="secondary"
            onClick={() => {
              setFrom('')
              setTo('')
              setFailure(null)
              setMoving(true)
            }}
          >
            <ArrowRightLeft className="size-4" aria-hidden="true" />
            {translate(locale, 'xwhmServer.accountAddresses.replaceAddress')}
          </Button>
        }
        emptyTitle={translate(locale, 'xwhmServer.accountAddresses.noAccounts')}
        emptyDescription={translate(locale, 'xwhmServer.accountAddresses.createHostingAccountFirst')}
      />

      <Dialog
        open={targets !== null}
        onOpenChange={next => { if (!next) setTargets(null) }}
        busy={busy}
        title={translate(locale, 'xwhmServer.accountAddresses.changeSiteAddress')}
        description={translate(locale, 'xwhmServer.accountAddresses.dnsRecordsPointOldAddress')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setTargets(null)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              loading={busy}
              disabled={(chosenIpv4 === KEEP && chosenIpv6 === KEEP) || failure?.unknownOutcome}
              onClick={() => void run(async () => {
                if (!targets) return null
                const { left, error } = await changeAddresses(targets, chosenIpv4, chosenIpv6)
                if (left.length === 0) return null
                // Only they stay selected, so another try sends no confirmed change again.
                setTargets(left)
                const stopped = extractErrorInfo(error, locale)
                return {
                  ...stopped,
                  message: translate(locale, 'xwhmServer.accountAddresses.notEveryAccountChanged', {
                    changed: formatCount(targets.length - left.length, locale),
                    all: formatCount(targets.length, locale),
                    accounts: left.map(account => account.username).join(translate(locale, 'common.listSeparator')),
                    reason: stopped.message,
                  }),
                }
              }, translate(locale, 'xwhmServer.accountAddresses.siteAddressChanged'))}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {failure && <ErrorState message={failure.message} unknownOutcome={failure.unknownOutcome} />}
          <p className="text-[14px] leading-(--ds-lh-14) wrap-anywhere">
            {only
              ? <Bdi className="font-mono font-semibold">{only.username}</Bdi>
              : translate(locale, 'xwhmServer.accountAddresses.accountsSelectedTargetscount', { targetsCount: formatCount(targets?.length ?? 0, locale) })}
          </p>
          <Field label="IPv4">
            {({ id }) => (
              <Select
                id={id}
                value={ipv4}
                onValueChange={setIpv4}
                options={[...(only ? [] : [{ value: KEEP, label: translate(locale, 'xwhmServer.accountAddresses.keepCurrentAddress') }]), ...family(4)]}
              />
            )}
          </Field>
          <Field label="IPv6" hint={translate(locale, 'xwhmServer.accountAddresses.dedicatedAddressNeedsPlanAllows')}>
            {({ id }) => (
              <Select
                id={id}
                value={ipv6}
                onValueChange={setIpv6}
                options={[
                  ...(only ? [] : [{ value: KEEP, label: translate(locale, 'xwhmServer.accountAddresses.keepCurrentAddress') }]),
                  { value: NONE, label: translate(locale, 'xwhmServer.accountAddresses.noIpv6Address') },
                  ...ranges.map(range => ({ value: `${FROM_RANGE}${range.id}`, label: translate(locale, 'xwhmServer.accountAddresses.nextFreeAddressCidr', { cidr: range.cidr }) })),
                  ...family(6),
                ]}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={moving}
        onOpenChange={setMoving}
        busy={busy}
        title={translate(locale, 'xwhmServer.accountAddresses.replaceAddress')}
        description={translate(locale, 'xwhmServer.accountAddresses.everyAccountDnsRecordMail')}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setMoving(false)}>{t('common.cancel')}</Button>
            <Button
              variant="danger"
              loading={busy}
              disabled={!from || !to || failure?.unknownOutcome}
              onClick={() => void run(async () => {
                await apiPost('/api/ips/migrate', { mappings: [{ from, to }] })
                return null
              }, translate(locale, 'xwhmServer.accountAddresses.addressReplaced'))}
            >
              {translate(locale, 'xwhmServer.accountAddresses.replaceAddressButton')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {failure && <ErrorState message={failure.message} unknownOutcome={failure.unknownOutcome} />}
          <Field label={translate(locale, 'xwhmServer.accountAddresses.oldAddress')} required>
            {({ id }) => <Select id={id} value={from} onValueChange={(value) => { setFrom(value); setTo('') }} options={siteAddresses.map(entry => ({ ...option(entry), disabled: false }))} />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.accountAddresses.newAddress')} required>
            {({ id }) => (
              <Select
                id={id}
                value={to}
                onValueChange={setTo}
                disabled={!fromEntry}
                options={siteAddresses.filter(entry => entry.version === fromEntry?.version && entry.address !== from).map(option)}
              />
            )}
          </Field>
        </div>
      </Dialog>
    </>
  )
}
