import { Bdi, IsolatedText, ScrollRegion } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { formatCount } from './shared.tsx'
import './messages.ts'

export interface CleanupRow {
  readonly kind: 'file' | 'dns-record' | 'htaccess-block'
  readonly target: string
  readonly selected: boolean
}

export function cleanupIndices(rows: readonly CleanupRow[], selected?: readonly number[]) {
  return rows.flatMap((row, i) => (selected ? selected.includes(i) : row.selected) ? [i] : [])
}

/** A longer list scrolls inside; a few more rows than fit are shown whole. */
const SCROLL_FROM = 10

interface Props {
  readonly rows: readonly CleanupRow[]
  readonly selected?: readonly number[]
  readonly disabled: boolean
  readonly onChange: (selection: readonly number[]) => void
}

export function TransferCleanup({ rows, selected, disabled, onChange }: Props) {
  const { locale } = useI18n()
  const chosen = cleanupIndices(rows, selected)
  const labels = {
    file: translate(locale, 'xwhmServer.transferCleanup.moveTrash'),
    'dns-record': translate(locale, 'xwhmServer.transferCleanup.excludeRecord'),
    'htaccess-block': translate(locale, 'xwhmServer.transferCleanup.removeOldPhpHandler'),
  }
  return <fieldset disabled={disabled} className="@container grid min-w-0 gap-4">
    <legend className="mb-1 text-[15px] font-semibold text-text">{translate(locale, 'xwhmServer.transferCleanup.cleanUpAfterTransfer')}</legend>
    <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
      <IsolatedText text={translate(locale, 'xwhmServer.transferCleanup.clearItemKeepSelectedFiles')} tokens={['.htaccess', 'DNS']} />
    </p>
    {(Object.keys(labels) as CleanupRow['kind'][]).map(kind => ({ kind, count: rows.filter(row => row.kind === kind).length })).filter(group => group.count > 0).map(({ kind, count }) => {
      const list = (
        <div className="grid min-w-0 gap-x-4 @xl:grid-cols-2">
          {rows.map((row, index) => row.kind === kind && (
            <label key={index} className="flex min-h-11 min-w-0 cursor-pointer items-center gap-2 @min-[40rem]/wizard:min-h-8">
              <input type="checkbox" className="shrink-0" checked={chosen.includes(index)}
                onChange={event => onChange(event.target.checked ? [...chosen, index] : chosen.filter(i => i !== index))} />
              <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) wrap-anywhere">{row.target}</Bdi>
            </label>
          ))}
        </div>
      )
      return (
        <div key={kind} role="group" aria-label={labels[kind]} className="grid min-w-0 gap-1 border-t border-line pt-3">
          <p className="text-[13px] leading-(--ds-lh-13) font-medium text-text">
            <IsolatedText text={labels[kind]} tokens={['PHP']} />{' '}<Bdi className="tabular-nums">({formatCount(count, locale)})</Bdi>
          </p>
          {count > SCROLL_FROM ? <ScrollRegion label={labels[kind]}>{list}</ScrollRegion> : list}
        </div>
      )
    })}
  </fieldset>
}
