import { Bdi } from '../../../components/index.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { bi } from './shared.tsx'

export interface DomainMail {
  readonly domain: string
  readonly forwarders: readonly { readonly local: string; readonly to: readonly string[] }[]
  readonly defaultAddress: { readonly kind: 'reject' | 'discard' | 'forward'; readonly to?: readonly string[] }
}

interface Props {
  readonly rows: readonly DomainMail[]
  readonly selection?: boolean
  readonly disabled: boolean
  readonly onChange: (selection: boolean) => void
}

export function TransferMailRouting({ rows, selection, disabled, onChange }: Props) {
  const { locale } = useI18n()
  return <fieldset disabled={disabled} className="grid min-w-0 gap-4">
    <legend className="mb-2 font-semibold">{bi(locale, 'Mail forwarding', 'تحويل البريد')}</legend>
    <p className="text-sm text-muted">{bi(locale,
      'Review every destination. A forwarder can send mail to another domain. The default address handles unknown recipients.',
      'راجع كل وجهة، فقد تُحوَّل الرسائل إلى نطاق آخر. يسري إعداد العنوان الافتراضي على الرسائل الموجّهة إلى عناوين غير موجودة.',
    )}</p>
    {rows.map(row => (
      <dl key={row.domain} className="grid min-w-0 grid-cols-2 gap-4 text-sm">
        {row.forwarders.map(rule => (
          <div className="grid grid-cols-subgrid col-span-2 items-start" key={rule.local}>
            <dt className="min-w-0"><Bdi className="font-mono wrap-anywhere">{rule.local}@{row.domain}</Bdi></dt>
            <dd className="grid min-w-0 gap-2">
              {rule.to.map(target => <Bdi key={target} className="font-mono wrap-anywhere">{target}</Bdi>)}
            </dd>
          </div>
        ))}
        <div className="grid grid-cols-subgrid col-span-2 items-start">
          <dt className="min-w-0"><Bdi className="font-mono wrap-anywhere">*@{row.domain}</Bdi></dt>
          <dd className="min-w-0">
            {row.defaultAddress.kind === 'forward'
              ? <Bdi className="font-mono wrap-anywhere">{row.defaultAddress.to?.[0]}</Bdi>
              : row.defaultAddress.kind === 'discard'
                ? bi(locale, 'Discard without a reply', 'تجاهل الرسالة دون رد')
                : bi(locale, 'Reject', 'رفض الرسالة')}
          </dd>
        </div>
      </dl>
    ))}
    <div className="grid gap-2 md:grid-cols-2">
      {[true, false].map(choice => (
        <label key={String(choice)} className="flex min-h-[44px] items-center gap-2">
          <input type="radio" name="importMailRouting" checked={choice === selection} onChange={() => onChange(choice)} />
          {choice
            ? bi(locale, 'Apply these mail rules', 'تطبيق قواعد البريد هذه')
            : bi(locale, 'Skip these rules and reject unknown recipients', 'تخطّي القواعد ورفض الرسائل الموجّهة إلى عناوين غير موجودة')}
        </label>
      ))}
    </div>
  </fieldset>
}
