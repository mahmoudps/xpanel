import { ExternalLink, ShieldCheck } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardFooter, CardHeader, Columns, EmptyState, ScrollRegion, StatusBadge,
} from '../../../components/index.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface SendingAddress {
  readonly address: string
  /** The block lists that hold it. */
  readonly listed: readonly string[]
  /** The lists that gave no answer. */
  readonly unread: readonly string[]
}

interface DomainEnd {
  readonly domain: string
  readonly account: string | null
  readonly ends: string
}

export interface ReputationView {
  readonly checkedAt: string | null
  readonly addresses: readonly SendingAddress[]
  readonly domains: readonly DomainEnd[]
  /** Domains whose registry publishes no date, or that nobody asked for yet. */
  readonly withoutDate: number
}

/** Each list names the reason of a listing on its own page, and takes an address off there. */
const PAGE: Record<string, (address: string) => string> = {
  'zen.spamhaus.org': address => `https://check.spamhaus.org/results/?query=${encodeURIComponent(address)}`,
  'bl.spamcop.net': address => `https://www.spamcop.net/w3m?action=checkblock&ip=${encodeURIComponent(address)}`,
  'psbl.surriel.com': address => `https://psbl.org/listing?ip=${encodeURIComponent(address)}`,
}

const DAY = 86_400_000
/** A registration this close to its end is marked. */
const NEAR = 30

function AddressRow({ row }: { readonly row: SendingAddress }) {
  const { t, locale } = useI18n()
  const held = row.listed.length
  return (
    <li className="grid gap-2 border-t border-line py-4 first:border-t-0 first:pt-0 last:pb-0">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Bdi className="font-mono text-[14px] font-semibold text-text [overflow-wrap:anywhere]">{row.address}</Bdi>
        {held > 0 ? <StatusBadge tone="bad" label={t('xwhmMail.reputation.onLists', { count: formatNumber(held, locale) })} />
          : row.unread.length > 0 ? <StatusBadge tone="neutral" label={t('xwhmMail.reputation.partlyKnown')} />
            : <StatusBadge tone="ok" label={t('xwhmMail.reputation.onNone')} />}
      </div>
      {held > 0 && <>
        <p className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xwhmMail.reputation.whatToDo')}</p>
        <ul className="flex flex-wrap gap-2">
          {row.listed.map(list => (
            <li key={list}>
              <a className="inline-flex min-h-9 items-center gap-2 rounded-control border border-line-strong px-3 text-[13px] text-text hover:border-accent hover:text-accent"
                href={PAGE[list]?.(row.address) ?? `https://${list}`} target="_blank" rel="noopener noreferrer">
                {t('xwhmMail.reputation.removeAt')} <Bdi className="font-mono">{list}</Bdi><ExternalLink aria-hidden className="size-4 shrink-0" />
              </a>
            </li>
          ))}
        </ul>
      </>}
      {row.unread.length > 0 && <p className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xwhmMail.reputation.noAnswer')} <Bdi className="font-mono">{row.unread.join(', ')}</Bdi></p>}
    </li>
  )
}

function DomainEnds({ data }: { readonly data: ReputationView }) {
  const { t, locale } = useI18n()
  const [query, setQuery] = useState('')
  const title = t('xwhmMail.reputation.domains')
  const words = query.trim().toLowerCase()
  const found = data.domains.filter(row => row.domain.includes(words) || (row.account ?? '').includes(words))
  const without = t('xwhmMail.reputation.withoutDate', { count: formatNumber(data.withoutDate, locale) })
  return (
    <Card held={data.domains.length > 0}>
      <CardHeader title={title} subtitle={data.domains.length > 0 && data.withoutDate > 0 ? `${t('xwhmMail.reputation.domainsHint')} ${without}` : t('xwhmMail.reputation.domainsHint')} />
      {data.domains.length === 0
        ? <CardBody><EmptyState title={t('xwhmMail.reputation.noDates')} description={t('xwhmMail.reputation.noDatesHint')} /></CardBody>
        : (
          <CardBody>
          <ScrollRegion label={title} count={found.length} query={query} onQuery={setQuery}>
            <ul className="divide-y divide-line">
              {found.map(row => {
                const days = Math.ceil((Date.parse(row.ends) - Date.now()) / DAY)
                return (
                  <li key={row.domain} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 py-3">
                    <Bdi className="font-medium text-text wrap-anywhere">{row.domain}</Bdi>
                    <Bdi className="justify-self-end text-[14px] text-text tabular-nums">{row.ends.slice(0, 10)}</Bdi>
                    <Bdi className="text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{row.account ?? ''}</Bdi>
                    {days <= NEAR && <span className="justify-self-end pt-1">
                      <StatusBadge tone={days <= 7 ? 'bad' : 'warn'} label={days <= 0 ? t('xwhmMail.reputation.ended') : t('xwhmMail.reputation.inDays', { days: formatNumber(days, locale) })} />
                    </span>}
                  </li>
                )
              })}
            </ul>
          </ScrollRegion>
          </CardBody>
        )}
    </Card>
  )
}

/** What block lists say about the addresses mail leaves from, and when the hosted domains end. */
export function Reputation({ data, checking, onCheck }: { readonly data: ReputationView; readonly checking: boolean; readonly onCheck: () => void }) {
  const { t, locale } = useI18n()
  const check = <Button variant="secondary" leadingIcon={<ShieldCheck className="size-4" aria-hidden="true" />} loading={checking} onClick={onCheck}>{t('xwhmMail.reputation.askNow')}</Button>
  const worstFirst = [...data.addresses].sort((a, b) => b.listed.length - a.listed.length)
  return (
    <Columns>
      <Card>
        <CardHeader title={t('xwhmMail.reputation.addresses')} subtitle={t('xwhmMail.reputation.addressesHint')} />
        {data.checkedAt === null || data.addresses.length === 0
          ? <CardBody><EmptyState icon={<ShieldCheck className="size-6" />} title={t(data.checkedAt === null ? 'xwhmMail.reputation.notAsked' : 'xwhmMail.reputation.noPublic')}
              description={t(data.checkedAt === null ? 'xwhmMail.reputation.notAskedHint' : 'xwhmMail.reputation.noPublicHint')} action={check} /></CardBody>
          : <>
            <CardBody><ul>{worstFirst.map(row => <AddressRow key={row.address} row={row} />)}</ul></CardBody>
            <CardFooter>
              <span className="text-[13px] text-muted">{t('xwhmMail.reputation.askedAt')} <Bdi>{formatDateTime(data.checkedAt, locale)}</Bdi></span>
              {check}
            </CardFooter>
          </>}
      </Card>
      <DomainEnds data={data} />
    </Columns>
  )
}
