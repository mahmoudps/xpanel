import { useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { getErrorDetail } from './shared.tsx'
import './messages.ts'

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
  const [csv, setCsv] = useState('')
  const [result, setResult] = useState<ImportResult | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const reasons: Readonly<Record<string, string>> = {
    INVALID_ADDRESS: t('xpanelEmail.addressImport.addressNotValidDomainNot'),
    WEAK_PASSWORD: t('xpanelEmail.addressImport.passwordNeedsLeast8Characters'),
    CONFLICT: t('xpanelEmail.addressImport.addressAlreadyExists'),
    LIMIT_EXCEEDED: t('xpanelEmail.addressImport.accountLimitHasBeenReached'),
    FAILED: t('xpanelEmail.addressImport.addressCouldNotCreated'),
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
      setError(t('xpanelEmail.addressImport.fileLarger1Mib'))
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
      title={t('xpanelEmail.common.importAddresses')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={close}>{result?.dryRun === false ? t('common.close') : t('common.cancel')}</Button>
          {result?.dryRun && accepted > 0
            ? <Button variant="primary" loading={busy} onClick={() => void send(false)}>{t('xpanelEmail.addressImport.importAccepted', { accepted: formatNumber(accepted, locale) })}</Button>
            : <Button type="submit" form="address-import-form" variant="primary" loading={busy} disabled={!csv.trim()}>{t('xpanelEmail.addressImport.checkTable')}</Button>}
        </>
      }
    >
      <Form id="address-import-form" className="ds-form" onSubmit={(event: FormEvent) => { event.preventDefault(); void send(true) }}>
        <Field label={t('xpanelEmail.addressImport.csvFile')}>
          {({ id }) => <input id={id} type="file" accept=".csv,.txt,text/csv,text/plain" className="ds-input" onChange={event => { void readFile(event.target.files?.[0]) }} />}
        </Field>
        <Field
          label={t('xpanelEmail.addressImport.table')}
          hint={t('xpanelEmail.addressImport.oneAddressPerLineMailbox')}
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
                ? t('xpanelEmail.addressImport.readyAcceptedRefusedErrorscount', { accepted: formatNumber(accepted, locale), errorsCount: formatNumber(result.errors.length, locale) })
                : t('xpanelEmail.addressImport.importedAcceptedRefusedErrorscount', { accepted: formatNumber(accepted, locale), errorsCount: formatNumber(result.errors.length, locale) })}
            </p>
            <ul className="space-y-2 text-[13px] text-text-2">
              {result.errors.slice(0, SHOWN_ROWS).map(row => (
                <li key={`error-${row.row}`}>{t('xpanelEmail.addressImport.lineRow', { row: formatNumber(row.row, locale) })} {reasons[row.code] ?? reasons.FAILED}</li>
              ))}
              {result.importedMailboxes.slice(0, SHOWN_ROWS).map(row => <li key={row.email}><Bdi>{row.email}</Bdi></li>)}
              {result.importedForwarders.slice(0, SHOWN_ROWS).map(row => <li key={`${row.sourceAddress}-${row.destination}`}><Bdi>{`${row.sourceAddress} > ${row.destination}`}</Bdi></li>)}
            </ul>
          </div>
        )}
      </Form>
    </Drawer>
  )
}
