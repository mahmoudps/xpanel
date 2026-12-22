import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { bi, extractErrorMessage } from './shared.tsx'

interface CatalogScan {
  readonly catalog: 'read' | 'absent'
  readonly stanzas: number
  readonly duplicates: readonly string[]
  readonly orphanStanzas: readonly string[]
  readonly orphanFiles: readonly string[]
  readonly truncated: boolean
}

interface HostnameRecord {
  readonly hostname: string
  readonly ip: string
  readonly zone: string
  readonly verified: boolean | null
}

/** Gives the server's own name an address record in a zone this server answers. */
export function HostnameRecordCard({ onSaved }: { readonly onSaved: () => Promise<void> }) {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [ip, setIp] = useState('')
  const [busy, setBusy] = useState(false)
  const [saved, setSaved] = useState<HostnameRecord | null>(null)

  const save = async () => {
    setBusy(true)
    try {
      setSaved(await apiPost<HostnameRecord>('/api/server/dns-ops/hostname-a-record', ip.trim() ? { ip: ip.trim() } : {}))
      await onSaved()
    } catch (err) {
      pushToast({ title: bi(locale, 'The hostname record was not saved', 'لم يُحفظ سجل اسم المضيف'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Server hostname record', 'سجل اسم مضيف الخادم')}
        subtitle={bi(locale, 'Add or correct the A record of the server hostname.', 'إضافة سجل A لاسم مضيف الخادم أو تصحيحه.')}
      />
      <CardBody>
        <div className="ds-form">
          <Field
            label={bi(locale, 'IPv4 address', 'عنوان IPv4')}
            hint={bi(locale, 'Leave empty to use the primary address of the server.', 'اتركه فارغاً لاستخدام العنوان الأساسي للخادم.')}
          >
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} technicalLtr value={ip} onChange={event => setIp(event.target.value)} />
            )}
          </Field>
          {saved && (
            <p className="text-[13px] text-text-2" role="status">
              <Bdi className="font-mono">{saved.hostname}</Bdi> · <Bdi className="font-mono">{saved.ip}</Bdi> ·{' '}
              {saved.verified === true
                ? bi(locale, 'this server answers with it', 'يجيب هذا الخادم به')
                : saved.verified === false
                  ? bi(locale, 'saved, but this server does not answer with it yet', 'حُفظ، لكن هذا الخادم لا يجيب به بعد')
                  : bi(locale, 'saved, but the answer could not be checked', 'حُفظ، لكن تعذر فحص الإجابة')}
            </p>
          )}
        </div>
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={busy} onClick={() => void save()}>{bi(locale, 'Save record', 'حفظ السجل')}</Button>
      </CardFooter>
    </Card>
  )
}

/** Compares the name server's zone list and files with the saved zones, and removes what is left over. */
export function ZoneCatalogCard() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [scan, setScan] = useState<CatalogScan | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirming, setConfirming] = useState(false)

  const read = async () => {
    setBusy(true)
    try {
      setScan(await apiGet<CatalogScan>('/api/server/dns-ops/cleanup'))
    } catch (err) {
      pushToast({ title: bi(locale, 'The zone list could not be read', 'تعذرت قراءة قائمة المناطق'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  const groups: readonly (readonly [string, readonly string[]])[] = scan
    ? [
        [bi(locale, 'Listed twice', 'مدرجة مرتين'), scan.duplicates],
        [bi(locale, 'Listed without a saved zone', 'مدرجة بلا منطقة محفوظة'), scan.orphanStanzas],
        [bi(locale, 'Zone files without a saved zone', 'ملفات مناطق بلا منطقة محفوظة'), scan.orphanFiles],
      ]
    : []
  const leftovers = groups.reduce((sum, [, names]) => sum + names.length, 0)

  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Name server configuration', 'إعدادات خادم الأسماء')}
        subtitle={bi(locale, 'Find duplicate entries and zone files that no saved zone uses.', 'البحث عن الإدخالات المكررة وملفات المناطق التي لا تستخدمها أي منطقة محفوظة.')}
      />
      <CardBody>
        {!scan ? (
          <p className="text-[13px] text-muted">{bi(locale, 'Scan the configuration to see what is left over.', 'افحص الإعدادات لمعرفة ما تبقى فيها.')}</p>
        ) : (
          <div className="space-y-4 text-[13px]">
            <p className="text-text">
              {scan.catalog === 'absent'
                ? bi(locale, 'The name server has no zone list on this server.', 'لا توجد قائمة مناطق لخادم الأسماء على هذا الخادم.')
                : leftovers === 0
                  ? bi(locale, `Nothing is left over in ${formatNumber(scan.stanzas, locale)} listed zones.`, `لا توجد بقايا في المناطق المدرجة، وعددها ${formatNumber(scan.stanzas, locale)}.`)
                  : bi(locale, `Left over: ${formatNumber(leftovers, locale)}`, `البقايا: ${formatNumber(leftovers, locale)}`)}
            </p>
            {groups.filter(([, names]) => names.length > 0).map(([label, names]) => (
              <div key={label} className="space-y-1">
                <p className="font-medium text-text">{label}</p>
                <p className="wrap-anywhere font-mono text-text-2"><Bdi>{names.join(', ')}</Bdi></p>
              </div>
            ))}
            {scan.truncated && <p className="text-muted">{bi(locale, 'The folder holds more files than one scan reads.', 'يحتوي المجلد على ملفات أكثر مما يقرأه فحص واحد.')}</p>}
          </div>
        )}
      </CardBody>
      <CardFooter>
        <Button variant="secondary" loading={busy} onClick={() => void read()}>{bi(locale, 'Scan configuration', 'فحص الإعدادات')}</Button>
        {leftovers > 0 && <Button variant="danger" onClick={() => setConfirming(true)}>{bi(locale, 'Remove leftovers', 'إزالة البقايا')}</Button>}
      </CardFooter>
      <ConfirmDialog
        targetLabel={groups.flatMap(([, names]) => names).join('\n')}
        reversible={false}
        open={confirming}
        onOpenChange={setConfirming}
        title={bi(locale, 'Remove name server leftovers', 'إزالة بقايا خادم الأسماء')}
        description={bi(locale, 'The zone list is written again from the saved zones, and the unused zone files are deleted.', 'تُكتب قائمة المناطق من جديد من المناطق المحفوظة، وتُحذف ملفات المناطق غير المستخدمة.')}
        destructive
        confirmLabel={bi(locale, 'Remove leftovers', 'إزالة البقايا')}
        onConfirm={async () => {
          await apiPost('/api/server/dns-ops/cleanup', {})
          await read()
        }}
      />
    </Card>
  )
}
