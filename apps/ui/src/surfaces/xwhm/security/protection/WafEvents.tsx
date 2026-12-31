import { X } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, DataTable, DateCell, Drawer, Form, OptionCards, StatusBadge, type DataTableColumn, type OptionCard,
} from '../../../../components/index.ts'
import { apiPost, apiPut } from '../../../../lib/api-client.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'
import type { Filter, WafHit } from './history.ts'
import { useNames } from './names.ts'
import { exceptionFor, type SitesView } from './waf.ts'

const hitId = (hit: WafHit) => [hit.site, hit.address, hit.path, hit.rule, hit.stopped, hit.method].join(' ')

/** What the websites were asked and did not answer, and what was only written down. */
export function WafEvents({ rows, filters, onFilters, onLook }: {
  readonly rows: readonly WafHit[]
  readonly filters: readonly Filter[]
  readonly onFilters: (filters: readonly Filter[]) => void
  readonly onLook: (hit: WafHit) => void
}) {
  const { t, formatTs, formatNum } = useSecurityText()
  const names = useNames()
  const nameOf = ({ field, value }: Filter) => field === 'kind' ? names.kind(value) : field === 'country' ? names.country(value)
    : field === 'gate' ? names.gate(value) : value
  const columns: readonly DataTableColumn<WafHit>[] = [
    {
      id: 'attack', header: t('xwhmSecurity.protection.attack'), sortValue: row => names.kind(row.kind), mobileRole: 'primary',
      cell: row => (
        <div>
          <span className="font-semibold text-text">{names.kind(row.kind)}</span>
          {row.kind === 'other' && row.message && <p className="text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere"><Bdi>{row.message}</Bdi></p>}
        </div>
      ),
    },
    {
      id: 'page', header: t('xwhmSecurity.protection.page'), sortValue: row => `${row.site}${row.path}`, mobileRole: 'detail', phone: 'under', className: 'sm:min-w-52',
      cell: row => (
        <div className="min-w-0 wrap-anywhere">
          <Bdi className="text-text">{row.site}</Bdi>
          <div className="text-[13px] leading-(--ds-lh-13) text-text-2"><Bdi className="font-mono">{`${row.method} ${row.path}`}</Bdi></div>
        </div>
      ),
    },
    {
      id: 'visitor', header: t('xwhmSecurity.protection.visitor'), sortValue: row => row.address, mobileRole: 'detail', phone: 'under',
      cell: row => (
        <div className="min-w-0">
          {/* Only an IPv6 address is long enough to need a second line. */}
          <Bdi className={`text-text ${row.address.includes(':') ? 'wrap-anywhere' : 'whitespace-nowrap'}`}>{row.address}</Bdi>
          <div className="text-[13px] leading-(--ds-lh-13) text-text-2">{names.country(row.country ?? '')}</div>
        </div>
      ),
    },
    {
      id: 'result', header: t('xwhmSecurity.protection.result'), sortValue: row => Number(row.stopped), mobileRole: 'metric', phone: 'opposite',
      cell: row => row.stopped
        ? <StatusBadge tone="ok" label={t('xwhmSecurity.protection.stopped')} />
        : <StatusBadge tone="warn" label={t('xwhmSecurity.protection.onlyWritten')} />,
    },
    {
      id: 'times', header: t('xwhmSecurity.protection.times'), numeric: true, sortValue: row => row.hits, mobileRole: 'detail', phone: 'under', phoneLabel: true,
      cell: row => formatNum(row.hits),
    },
    {
      id: 'last', header: t('xwhmSecurity.protection.lastTime'), sortValue: row => row.last, mobileRole: 'secondary', phone: 'under',
      cell: row => <DateCell>{formatTs(row.last)}</DateCell>,
    },
  ]
  return (
    <DataTable
      rows={rows}
      columns={columns}
      getRowId={hitId}
      getRowLabel={row => `${names.kind(row.kind)} ${row.site}${row.path}`}
      rowActions={[{
        id: 'look',
        action: row => <Button variant="secondary" size="sm" onClick={() => onLook(row)}>{t('xwhmSecurity.protection.details')}</Button>,
      }]}
      searchPlaceholder={t('xwhmSecurity.protection.searchEvents')}
      searchMatcher={(row, query) => [row.site, row.path, row.address, String(row.rule), row.message, names.kind(row.kind)].some(part => part.toLowerCase().includes(query))}
      toolbarExtra={filters.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          {filters.map(filter => (
            <button key={`${filter.field}${filter.value}${filter.not}`} type="button" className="ds-chip ds-chip--filter"
              aria-label={t('xwhmSecurity.protection.removeFilter', { name: nameOf(filter) })}
              onClick={() => onFilters(filters.filter(one => one !== filter))}>
              <bdi>{filter.not ? t('xwhmSecurity.protection.without', { name: nameOf(filter) }) : nameOf(filter)}</bdi>
              <X className="size-4" aria-hidden="true" />
            </button>
          ))}
        </div>
      )}
      emptyTitle={filters.length > 0 ? t('xwhmSecurity.protection.nothingMatches') : t('xwhmSecurity.protection.noAttacks')}
      emptyDescription={t('xwhmSecurity.protection.noAttacksHint')}
    />
  )
}

type Next = 'field' | 'page' | 'site' | 'keep' | 'back' | 'block'

/** One event, why it was stopped, and what happens the next time. */
export function EventDrawer({ hit, sites, blocked, change, onSettle, onClose }: {
  readonly hit: WafHit
  readonly sites: SitesView | null
  /** Whether the visitor is shut out already. */
  readonly blocked: boolean
  readonly change: Change
  readonly onSettle: () => void
  readonly onClose: () => void
}) {
  const { t, formatTs, formatNum } = useSecurityText()
  const names = useNames()
  const form = useId()
  const off = exceptionFor(sites, hit)
  const [next, setNext] = useState<Next>('keep')
  const [busy, setBusy] = useState(false)
  const facts: readonly (readonly [string, React.ReactNode])[] = [
    [t('xwhmSecurity.protection.website'), <Bdi key="site">{hit.site}</Bdi>],
    [t('xwhmSecurity.protection.lastTime'), <Bdi key="last" data-ds-ts="true">{formatTs(hit.last)}</Bdi>],
    [t('xwhmSecurity.protection.page'), <Bdi key="page" className="font-mono">{`${hit.method} ${hit.path}`}</Bdi>],
    [t('xwhmSecurity.protection.times'), formatNum(hit.hits)],
    [t('xwhmSecurity.protection.visitor'), <Bdi key="visitor" className="font-mono">{hit.address}</Bdi>],
    [t('xwhmSecurity.protection.country'), names.country(hit.country ?? '')],
  ]
  // A gate of the web server has no rule to go without.
  const options: readonly OptionCard<Next>[] = [
    { value: 'keep', title: off ? t('xwhmSecurity.protection.leaveAsIs') : hit.stopped ? t('xwhmSecurity.protection.keepStopping') : t('xwhmSecurity.protection.keepWatching'),
      note: off ? t('xwhmSecurity.protection.leaveAsIsHint') : t('xwhmSecurity.protection.keepStoppingHint') },
    ...(hit.rule > 0 && !off ? [
      ...(hit.field ? [{ value: 'field' as const, title: t('xwhmSecurity.protection.allowRuleInField'), note: t('xwhmSecurity.protection.allowRuleInFieldHint') }] : []),
      { value: 'page' as const, title: t('xwhmSecurity.protection.allowRuleOnPage'), note: t('xwhmSecurity.protection.allowRuleOnPageHint') },
      { value: 'site' as const, title: t('xwhmSecurity.protection.allowRuleOnSite'), note: t('xwhmSecurity.protection.allowRuleOnSiteHint') },
    ] : []),
    ...(off ? [{ value: 'back' as const, title: t('xwhmSecurity.protection.ruleHoldsAgain'), note: t('xwhmSecurity.protection.ruleHoldsAgainHint') }] : []),
    ...(blocked ? [] : [
      { value: 'block' as const, title: t('xwhmSecurity.protection.blockVisitorDay'), note: t('xwhmSecurity.protection.blockVisitorDayHint') },
    ]),
  ]
  const save = async () => {
    if (next === 'keep') {
      onSettle()
      onClose()
      return
    }
    setBusy(true)
    const done = next === 'block'
      ? await change(() => apiPost('/api/firewall/bans', { addresses: [hit.address], hours: 24 }), t('xwhmSecurity.protection.blockedForDay', { address: hit.address }))
      : await change(() => apiPut('/api/server/sec/waf/site', {
        site: hit.site, ...(next === 'back' ? off : { rule: hit.rule, path: next === 'site' ? undefined : hit.path, field: next === 'field' ? hit.field : undefined }),
        remove: next === 'back', expectedRevision: sites?.revision,
      }), next === 'back' ? t('xwhmSecurity.protection.ruleBack')
        : next === 'site' ? t('xwhmSecurity.protection.allowedOnSite') : t('xwhmSecurity.protection.allowedOnPage'))
    setBusy(false)
    if (done) onClose()
  }
  return (
    <Drawer open onOpenChange={open => { if (!open) onClose() }} busy={busy}
      title={hit.stopped ? t('xwhmSecurity.protection.stoppedRequest') : t('xwhmSecurity.protection.watchedRequest')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.close')}</Button>
        <Button variant="primary" type="submit" form={form} loading={busy}>{t('common.save')}</Button>
      </>}>
      <Form id={form} onSubmit={event => { event.preventDefault(); void save() }}>
        <div className="grid gap-6">
          <div className="rounded-control border border-line bg-subtle px-4 py-3 text-[14px] leading-(--ds-lh-14)">
            <p className="font-semibold text-text">{names.kind(hit.kind)}</p>
            {hit.message && <p className="mt-1 text-text-2 wrap-anywhere"><Bdi>{hit.message}</Bdi></p>}
            {hit.rule > 0 && (
              <p className="mt-1 text-text-2 wrap-anywhere">
                {t('xwhmSecurity.protection.ruleNumber')} <Bdi className="font-mono">{String(hit.rule)}</Bdi>
                {hit.field && <> · <Bdi className="font-mono">{hit.field}</Bdi></>}
              </p>
            )}
          </div>
          <dl className="grid grid-cols-2 gap-4 text-[14px] leading-(--ds-lh-14)">
            {facts.map(([name, value]) => (
              <div key={name} className="min-w-0 space-y-1">
                <dt className="text-text-2">{name}</dt>
                <dd className="font-medium text-text wrap-anywhere">{value}</dd>
              </div>
            ))}
          </dl>
          <OptionCards legend={t('xwhmSecurity.protection.nextTime')} value={next} options={options} onChange={setNext} disabled={busy} />
        </div>
      </Form>
    </Drawer>
  )
}
