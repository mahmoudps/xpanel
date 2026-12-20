import { useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { getErrorDetail, useEmailTx } from './shared.tsx'

const MAX_FILE_BYTES = 1024 * 1024
const SHOWN_ROWS = 50

interface ImportResult {
  readonly dryRun: boolean
  readonly importedMailboxes: readonly { readonly email: string }[]
  readonly importedForwarders: readonly { readonly sourceAddress: string; readonly destination: string }[]
  readonly errors: readonly { readonly row: number; readonly code: string }[]
}

interface AddressImportProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly onImported: () => Promise<void>
}

/** Creates mailboxes and forwarders from a CSV table, after a check that changes nothing. */
export function AddressImport({ open, onOpenChange, onImported }: AddressImportProps) {
  const { locale, t } = useI18n()
  const { tx } = useEmailTx()
  const [csv, setCsv] = useState('')
  const [result, setResult] = useState<ImportResult | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const reasons: Readonly<Record<string, string>> = {
    INVALID_ADDRESS: tx('The address is not valid, or its domain is not on this account.', 'العنوان غير صالح، أو أن نطاقه ليس على هذا الحساب.'),
    WEAK_PASSWORD: tx('The password needs at least 8 characters.', 'يجب ألا تقل كلمة المرور عن 8 أحرف.'),
    CONFLICT: tx('This address already exists.', 'هذا العنوان موجود بالفعل.'),
    LIMIT_EXCEEDED: tx('The account limit has been reached.', 'تم بلوغ حد الحساب.'),
    FAILED: tx('The address could not be created.', 'تعذر إنشاء العنوان.'),
  }

  // Passwords sit in this text: nothing of it stays once the drawer closes.
  const close = () => {
    setCsv('')
    setResult(null)
    setError(null)
    onOpenChange(false)
  }

  const change = (text: string) => {
    setCsv(text)
    setResult(null)
    setError(null)
  }

  const readFile = async (file: File | undefined) => {
    if (!file) return
    if (file.size > MAX_FILE_BYTES) {
      setError(tx('The file is larger than 1 MiB.', 'حجم الملف أكبر من 1 MiB.'))
      return
    }
    change(await file.text())
  }

  const send = async (dryRun: boolean) => {
    if (busy) return
    setBusy(true)
    setError(null)
    try {
      setResult(await apiPost<ImportResult>('/api/mail/import-csv', { csv, dryRun }))
      if (!dryRun) {
        setCsv('')
        await onImported()
      }
    } catch (err) {
      setError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setBusy(false)
    }
  }

  const accepted = result ? result.importedMailboxes.length + result.importedForwarders.length : 0

  return (
    <Drawer
      open={open}
      onOpenChange={(next) => { if (!next && !busy) close() }}
      title={tx('Import addresses', 'استيراد العناوين')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={close}>{result?.dryRun === false ? t('common.close') : t('common.cancel')}</Button>
          {result?.dryRun && accepted > 0
            ? <Button variant="primary" loading={busy} onClick={() => void send(false)}>{tx(`Import ${formatNumber(accepted, locale)}`, `استيراد ${formatNumber(accepted, locale)}`)}</Button>
            : <Button type="submit" form="address-import-form" variant="primary" loading={busy} disabled={!csv.trim()}>{tx('Check table', 'فحص الجدول')}</Button>}
        </>
      }
    >
      <form id="address-import-form" className="ds-form" onSubmit={(event: FormEvent) => { event.preventDefault(); void send(true) }}>
        <Field label={tx('CSV file', 'ملف CSV')}>
          {({ id }) => <input id={id} type="file" accept=".csv,.txt,text/csv,text/plain" className="ds-input" onChange={event => { void readFile(event.target.files?.[0]) }} />}
        </Field>
        <Field
          label={tx('Table', 'الجدول')}
          hint={tx('One address per line. Mailbox: address, password, quota in MB. Forwarder: address, destination.', 'عنوان واحد في كل سطر. صندوق بريد: العنوان، كلمة المرور، الحصة بالميغابايت. توجيه: العنوان، الوجهة.')}
        >
          {({ id, describedBy }) => (
            <textarea
              id={id}
              aria-describedby={describedBy}
              rows={8}
              dir="ltr"
              spellCheck={false}
              autoComplete="off"
              className="ds-input font-mono text-[12px]"
              placeholder={'info@example.com,password,1024\nsales@example.com,owner@example.net'}
              value={csv}
              onChange={event => change(event.target.value)}
            />
          )}
        </Field>
        {error && <ErrorState message={error} />}
        {result && (
          <div className="space-y-4" role="status">
            <p className="font-medium text-text">
              {result.dryRun
                ? tx(`Ready: ${formatNumber(accepted, locale)}. Refused: ${formatNumber(result.errors.length, locale)}.`, `جاهز: ${formatNumber(accepted, locale)}. مرفوض: ${formatNumber(result.errors.length, locale)}.`)
                : tx(`Imported: ${formatNumber(accepted, locale)}. Refused: ${formatNumber(result.errors.length, locale)}.`, `تم استيراد: ${formatNumber(accepted, locale)}. مرفوض: ${formatNumber(result.errors.length, locale)}.`)}
            </p>
            <ul className="space-y-2 text-[13px] text-text-2">
              {result.errors.slice(0, SHOWN_ROWS).map(row => (
                <li key={`error-${row.row}`}>{tx(`Line ${formatNumber(row.row, locale)}:`, `السطر ${formatNumber(row.row, locale)}:`)} {reasons[row.code] ?? reasons.FAILED}</li>
              ))}
              {result.importedMailboxes.slice(0, SHOWN_ROWS).map(row => <li key={row.email}><Bdi>{row.email}</Bdi></li>)}
              {result.importedForwarders.slice(0, SHOWN_ROWS).map(row => <li key={`${row.sourceAddress}-${row.destination}`}><Bdi>{`${row.sourceAddress} > ${row.destination}`}</Bdi></li>)}
            </ul>
          </div>
        )}
      </form>
    </Drawer>
  )
}
