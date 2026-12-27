import { Bdi, StatusBadge } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { formatCount } from './shared.tsx'
import { SERVICE_TONE, serviceStates, type ReportNotice, type SourceService } from './transfer-report.ts'
import './messages.ts'

/** What of the account comes with the transfer, service by service, before anything is written. */
export function TransferServices({ services, notices }: {
  readonly services: readonly SourceService[]
  readonly notices: readonly ReportNotice[]
}) {
  const { locale } = useI18n()
  const text = (key: string) => translate(locale, `xwhmServer.transferServices.${key}`)
  const rows = serviceStates(services, notices)
  return (
    <section className="grid min-w-0 gap-4">
      <h3 className="text-[13px] font-semibold text-text">{text('title')}</h3>
      <dl className="grid grid-cols-2 gap-4 md:grid-cols-5">
        {rows.map(({ service, found, state }) => (
          <div key={service} className="grid min-w-0 content-start gap-2">
            <dt className="text-[13px] text-muted">
              {text(`services.${service}`)}
              {found > 0 && <>{' '}<Bdi className="tabular-nums">({formatCount(found, locale)})</Bdi></>}
            </dt>
            <dd className="min-w-0"><StatusBadge tone={SERVICE_TONE[state]} label={text(`states.${state}`)} /></dd>
          </div>
        ))}
      </dl>
      {rows.some(r => r.state === 'unknown') && <p className="text-[13px] text-muted">{text('unknownHint')}</p>}
    </section>
  )
}
