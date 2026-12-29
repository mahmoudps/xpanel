import { ArrowRight } from 'lucide-react'
import type { ReactNode } from 'react'
import { Bdi, ScrollRegion } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { formatCount } from './shared.tsx'
import './messages.ts'

export interface DomainMail {
  readonly domain: string
  readonly forwarders: readonly { readonly local: string; readonly to: readonly string[] }[]
  /** The domain that takes all mail no mailbox or forwarder of this one takes. */
  readonly forwardDomain?: string
  readonly defaultAddress: { readonly kind: 'reject' | 'discard' | 'forward'; readonly to?: readonly string[] }
}

/** A longer list scrolls inside; a few more rows than fit are shown whole. */
const SCROLL_FROM = 10

interface Props {
  readonly rows: readonly DomainMail[]
  readonly selection?: boolean
  readonly disabled: boolean
  readonly onChange: (selection: boolean) => void
}

/** One address and where its mail goes. */
function Rule({ address, children }: { readonly address: string; readonly children: ReactNode }) {
  return (
    <div className="col-span-3 grid grid-cols-subgrid items-start border-t border-line py-2">
      <dt className="min-w-0"><Bdi className="font-mono wrap-anywhere">{address}</Bdi></dt>
      <dd aria-hidden="true"><ArrowRight className="mt-1 size-4 text-muted rtl:-scale-x-100" /></dd>
      <dd className="grid min-w-0 gap-1">{children}</dd>
    </div>
  )
}

export function TransferMailRouting({ rows, selection, disabled, onChange }: Props) {
  const { locale } = useI18n()
  const title = translate(locale, 'xwhmServer.transferMailRouting.mailForwarding')
  const address = (value?: string) => <Bdi key={value} className="font-mono wrap-anywhere">{value}</Bdi>
  const count = rows.reduce((sum, row) => sum + row.forwarders.length + 1, 0)
  const list = (
    <dl className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] gap-x-4 text-[13px] leading-(--ds-lh-13)">
      {rows.flatMap(row => [
        ...row.forwarders.map(rule => (
          <Rule key={`${rule.local}@${row.domain}`} address={`${rule.local}@${row.domain}`}>{rule.to.map(address)}</Rule>
        )),
        <Rule key={`*@${row.domain}`} address={`*@${row.domain}`}>
          {row.forwardDomain
            ? address(`*@${row.forwardDomain}`)
            : row.defaultAddress.kind === 'forward'
              ? address(row.defaultAddress.to?.[0])
              : row.defaultAddress.kind === 'discard'
                ? translate(locale, 'xwhmServer.transferMailRouting.discardWithoutReply')
                : translate(locale, 'xwhmServer.transferMailRouting.reject')}
        </Rule>,
      ])}
    </dl>
  )
  return <fieldset disabled={disabled} className="grid min-w-0 gap-4">
    <legend className="mb-1 text-[15px] font-semibold text-text">
      {title}{' '}<Bdi className="tabular-nums">({formatCount(count, locale)})</Bdi>{' '}<span className="text-bad" aria-hidden="true">*</span><span className="sr-only">{translate(locale, 'common.required')}</span>
    </legend>
    <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{translate(locale, 'xwhmServer.transferMailRouting.reviewEveryDestinationForwarderSend')}</p>
    {count > SCROLL_FROM ? <ScrollRegion label={title}>{list}</ScrollRegion> : list}
    <div className="grid gap-2 @min-[32rem]/wizard:grid-cols-2">
      {[true, false].map(choice => (
        <label key={String(choice)} className="flex min-h-11 cursor-pointer items-start gap-2 rounded-control border border-line-strong p-3 text-[14px] leading-(--ds-lh-14) has-checked:border-accent has-checked:bg-accent-soft">
          <input type="radio" name="importMailRouting" className="mt-1 shrink-0" checked={choice === selection} onChange={() => onChange(choice)} />
          {choice
            ? translate(locale, 'xwhmServer.transferMailRouting.applyMailRules')
            : translate(locale, 'xwhmServer.transferMailRouting.skipRulesRejectUnknownRecipients')}
        </label>
      ))}
    </div>
  </fieldset>
}
