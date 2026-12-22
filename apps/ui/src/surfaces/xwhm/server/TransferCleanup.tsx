import { Bdi, IsolatedText } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface CleanupRow {
  readonly kind: 'file' | 'dns-record' | 'htaccess-block'
  readonly target: string
  readonly selected: boolean
}

export function cleanupIndices(rows: readonly CleanupRow[], selected?: readonly number[]) {
  return rows.flatMap((row, i) => (selected ? selected.includes(i) : row.selected) ? [i] : [])
}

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
  return <fieldset disabled={disabled} className="grid min-w-0 gap-4">
    <legend className="font-semibold mb-2">{translate(locale, 'xwhmServer.transferCleanup.cleanUpAfterTransfer')}</legend>
    <p className="text-sm text-muted">
      <IsolatedText text={translate(locale, 'xwhmServer.transferCleanup.clearItemKeepSelectedFiles')} tokens={['.htaccess', 'DNS']} />
    </p>
    <div className="grid gap-4 md:grid-cols-2">
      {rows.map((row, index) => <label key={index} className="flex items-start gap-2 min-w-0 min-h-[44px]">
        <input type="checkbox" className="mt-1" checked={chosen.includes(index)}
          onChange={event => onChange(event.target.checked ? [...chosen, index] : chosen.filter(i => i !== index))} />
        <span className="grid min-w-0 gap-2">
          <span><IsolatedText text={labels[row.kind]} tokens={['PHP']} /></span>
          <Bdi className="font-mono text-sm wrap-anywhere">{row.target}</Bdi>
        </span>
      </label>)}
    </div>
  </fieldset>
}
