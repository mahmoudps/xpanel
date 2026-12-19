import { Bdi, IsolatedText } from '../../../components/index.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { bi } from './shared.tsx'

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
    file: bi(locale, 'Move to Trash', 'نقل إلى سلة المهملات'),
    'dns-record': bi(locale, 'Exclude record', 'استبعاد السجل'),
    'htaccess-block': bi(locale, 'Remove the old PHP handler', 'إزالة معالج PHP السابق'),
  }
  return <fieldset disabled={disabled} className="grid min-w-0 gap-4">
    <legend className="font-semibold mb-2">{bi(locale, 'Clean up after transfer', 'تنظيف ما بعد النقل')}</legend>
    <p className="text-sm text-muted">
      <IsolatedText text={bi(locale,
        'Clear an item to keep it. Selected files, original .htaccess files and excluded DNS records are saved together in the account’s Trash.',
        'أزل علامة الاختيار للاحتفاظ بالعنصر. تُحفظ الملفات المحددة ونسخ ملفات .htaccess الأصلية وسجلات DNS المستبعدة معًا في سلة مهملات الحساب.',
      )} tokens={['.htaccess', 'DNS']} />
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
