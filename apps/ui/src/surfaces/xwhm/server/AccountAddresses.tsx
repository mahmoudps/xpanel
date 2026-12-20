import { ArrowRightLeft } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  Select,
  Skeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { bi, extractErrorInfo, formatCount, type ParsedErrorInfo } from './shared.tsx'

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

/** The requests that bring the selected accounts to the chosen addresses, in order. */
export function addressRequests(
  accounts: readonly SiteAccount[],
  ipv4: string,
  ipv6: string,
): readonly { readonly path: string; readonly body: unknown }[] {
  const rangeId = ipv6.startsWith(FROM_RANGE) ? ipv6.slice(FROM_RANGE.length) : null
  const change = {
    ...(ipv4 !== KEEP && { ipv4 }),
    ...(ipv6 !== KEEP && !rangeId && { ipv6: ipv6 === NONE ? null : ipv6 }),
  }
  return [
    ...(Object.keys(change).length > 0
      ? [{ path: '/api/ips/change-many', body: { changes: accounts.map(({ id }) => ({ accountId: id, ...change })) } }]
      : []),
    ...(rangeId ? accounts.map(({ id }) => ({ path: `/api/accounts/${id}/ipv6`, body: { rangeId } })) : []),
  ]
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
  const [moving, setMoving] = useState(false)
  const [ipv4, setIpv4] = useState(KEEP)
  const [ipv6, setIpv6] = useState(KEEP)
  const [from, setFrom] = useState('')
  const [to, setTo] = useState('')
  const [typed, setTyped] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ParsedErrorInfo | null>(null)

  const siteAddresses = pool.filter(entry => entry.role !== 'mail')
  const option = (entry: PoolAddress) => ({
    value: entry.address,
    label: `${entry.address} · ${stateLabel(locale, entry.role)}${entry.reserved ? ` · ${bi(locale, 'reserved', 'محجوز')}` : ''}`,
    disabled: entry.reserved === true,
  })
  const family = (version: 4 | 6) => siteAddresses.filter(entry => entry.version === version).map(option)
  const fromEntry = siteAddresses.find(entry => entry.address === from)

  const open = (accounts: readonly SiteAccount[]) => {
    const only = accounts.length === 1 ? accounts[0] : undefined
    setIpv4(only?.ipv4 ?? KEEP)
    setIpv6(only ? only.ipv6 ?? NONE : KEEP)
    setFailure(null)
    setTargets(accounts)
  }

  const only = targets?.length === 1 ? targets[0] : undefined
  const requests = targets
    ? addressRequests(
        targets,
        only && ipv4 === only.ipv4 ? KEEP : ipv4,
        only && ipv6 === (only.ipv6 ?? NONE) ? KEEP : ipv6,
      )
    : []

  const run = async (work: () => Promise<void>, done: string) => {
    setBusy(true)
    setFailure(null)
    try {
      await work()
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
      header: bi(locale, 'Account', 'الحساب'),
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
      cell: row => (row.ipv6 ? <Bdi className="font-mono wrap-anywhere">{row.ipv6}</Bdi> : <span className="text-muted">{bi(locale, 'None', 'لا يوجد')}</span>),
      sortValue: row => row.ipv6 ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button size="sm" variant="secondary" onClick={() => open([row])} aria-label={`${bi(locale, 'Change address', 'تغيير العنوان')}: ${row.username}`}>
          {bi(locale, 'Change address', 'تغيير العنوان')}
        </Button>
      ),
    },
  ], [locale, t])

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
        getRowId={row => row.id}
        getRowLabel={row => row.username}
        searchMatcher={(row, q) => [row.username, row.primaryDomain, row.ipv4, row.ipv6 ?? ''].some(text => text.toLowerCase().includes(q))}
        selectable
        bulkActions={[{ id: 'change-address', label: bi(locale, 'Change address', 'تغيير العنوان'), onAction: open }]}
        toolbarExtra={
          <Button
            variant="secondary"
            onClick={() => {
              setFrom('')
              setTo('')
              setTyped('')
              setFailure(null)
              setMoving(true)
            }}
          >
            <ArrowRightLeft className="size-4" aria-hidden="true" />
            {bi(locale, 'Replace an address', 'استبدال عنوان')}
          </Button>
        }
        emptyTitle={bi(locale, 'No accounts', 'لا توجد حسابات')}
        emptyDescription={bi(locale, 'Create a hosting account first.', 'أنشئ حساب استضافة أولًا.')}
      />

      <Dialog
        open={targets !== null}
        onOpenChange={next => { if (!next) setTargets(null) }}
        busy={busy}
        title={bi(locale, 'Change site address', 'تغيير عنوان الموقع')}
        description={bi(
          locale,
          'DNS records that point to the old address move with the account. A dedicated address stays held until the server has left it.',
          'تنتقل سجلات DNS التي تشير إلى العنوان القديم مع الحساب، ويبقى العنوان المخصص محجوزًا حتى يتوقف الخادم عن استخدامه.',
        )}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setTargets(null)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              loading={busy}
              disabled={requests.length === 0 || failure?.unknownOutcome}
              onClick={() => void run(async () => {
                for (const request of requests) await apiPost(request.path, request.body)
              }, bi(locale, 'Site address changed', 'تم تغيير عنوان الموقع'))}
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
              : bi(locale, `Accounts selected: ${formatCount(targets?.length ?? 0, locale)}`, `الحسابات المحددة: ${formatCount(targets?.length ?? 0, locale)}`)}
          </p>
          <Field label="IPv4">
            {({ id }) => (
              <Select
                id={id}
                value={ipv4}
                onValueChange={setIpv4}
                options={[...(only ? [] : [{ value: KEEP, label: bi(locale, 'Keep the current address', 'إبقاء العنوان الحالي') }]), ...family(4)]}
              />
            )}
          </Field>
          <Field label="IPv6" hint={bi(locale, 'A dedicated address needs a plan that allows one.', 'يتطلب العنوان المخصص خطة تسمح به.')}>
            {({ id }) => (
              <Select
                id={id}
                value={ipv6}
                onValueChange={setIpv6}
                options={[
                  ...(only ? [] : [{ value: KEEP, label: bi(locale, 'Keep the current address', 'إبقاء العنوان الحالي') }]),
                  { value: NONE, label: bi(locale, 'No IPv6 address', 'دون عنوان IPv6') },
                  ...ranges.map(range => ({ value: `${FROM_RANGE}${range.id}`, label: bi(locale, `Next free address of ${range.cidr}`, `أول عنوان متاح من ${range.cidr}`) })),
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
        title={bi(locale, 'Replace an address', 'استبدال عنوان')}
        description={bi(
          locale,
          'Every account, DNS record, mail route and reseller that uses the old address moves to the new one, which takes its role.',
          'ينتقل كل حساب وسجل DNS ومسار بريد وموزّع يستخدم العنوان القديم إلى العنوان الجديد، الذي يأخذ دوره.',
        )}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setMoving(false)}>{t('common.cancel')}</Button>
            <Button
              variant="danger"
              loading={busy}
              disabled={!from || !to || typed !== from || failure?.unknownOutcome}
              onClick={() => void run(async () => {
                await apiPost('/api/ips/migrate', { mappings: [{ from, to }] })
              }, bi(locale, 'Address replaced', 'تم استبدال العنوان'))}
            >
              {bi(locale, 'Replace address', 'استبدال العنوان')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {failure && <ErrorState message={failure.message} unknownOutcome={failure.unknownOutcome} />}
          <Field label={bi(locale, 'Old address', 'العنوان القديم')} required>
            {({ id }) => <Select id={id} value={from} onValueChange={(value) => { setFrom(value); setTo('') }} options={siteAddresses.map(entry => ({ ...option(entry), disabled: false }))} />}
          </Field>
          <Field label={bi(locale, 'New address', 'العنوان الجديد')} required>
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
          <Field label={bi(locale, 'Type the old address to confirm', 'اكتب العنوان القديم للتأكيد')} required>
            {({ id }) => <Input id={id} technicalLtr autoComplete="off" value={typed} onChange={e => setTyped(e.target.value)} />}
          </Field>
        </div>
      </Dialog>
    </>
  )
}
