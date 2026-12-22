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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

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
      pushToast({ title: translate(locale, 'xwhmMail.dnsUpkeep.hostnameRecordNotSaved'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmMail.dnsUpkeep.serverHostnameRecord')}
        subtitle={translate(locale, 'xwhmMail.dnsUpkeep.addCorrectRecordServerHostname')}
      />
      <CardBody>
        <div className="ds-form">
          <Field
            label={translate(locale, 'xwhmMail.dnsUpkeep.ipv4Address')}
            hint={translate(locale, 'xwhmMail.dnsUpkeep.leaveEmptyUsePrimaryAddress')}
          >
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} technicalLtr value={ip} onChange={event => setIp(event.target.value)} />
            )}
          </Field>
          {saved && (
            <p className="text-[13px] text-text-2" role="status">
              <Bdi className="font-mono">{saved.hostname}</Bdi> · <Bdi className="font-mono">{saved.ip}</Bdi> ·{' '}
              {saved.verified === true
                ? translate(locale, 'xwhmMail.dnsUpkeep.serverAnswers')
                : saved.verified === false
                  ? translate(locale, 'xwhmMail.dnsUpkeep.savedButServerDoesNot')
                  : translate(locale, 'xwhmMail.dnsUpkeep.savedButAnswerCouldNot')}
            </p>
          )}
        </div>
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={busy} onClick={() => void save()}>{translate(locale, 'xwhmMail.dnsUpkeep.saveRecord')}</Button>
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsUpkeep.zoneListCouldNotRead'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }

  const groups: readonly (readonly [string, readonly string[]])[] = scan
    ? [
        [translate(locale, 'xwhmMail.dnsUpkeep.listedTwice'), scan.duplicates],
        [translate(locale, 'xwhmMail.dnsUpkeep.listedWithoutSavedZone'), scan.orphanStanzas],
        [translate(locale, 'xwhmMail.dnsUpkeep.zoneFilesWithoutSavedZone'), scan.orphanFiles],
      ]
    : []
  const leftovers = groups.reduce((sum, [, names]) => sum + names.length, 0)

  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmMail.dnsUpkeep.nameServerConfiguration')}
        subtitle={translate(locale, 'xwhmMail.dnsUpkeep.findDuplicateEntriesZoneFiles')}
      />
      <CardBody>
        {!scan ? (
          <p className="text-[13px] text-muted">{translate(locale, 'xwhmMail.dnsUpkeep.scanConfigurationSeeWhatLeft')}</p>
        ) : (
          <div className="space-y-4 text-[13px]">
            <p className="text-text">
              {scan.catalog === 'absent'
                ? translate(locale, 'xwhmMail.dnsUpkeep.nameServerHasNoZone')
                : leftovers === 0
                  ? translate(locale, 'xwhmMail.dnsUpkeep.nothingLeftOverStanzasListed', { stanzas: formatNumber(scan.stanzas, locale) })
                  : translate(locale, 'xwhmMail.dnsUpkeep.leftOverLeftovers', { leftovers: formatNumber(leftovers, locale) })}
            </p>
            {groups.filter(([, names]) => names.length > 0).map(([label, names]) => (
              <div key={label} className="space-y-1">
                <p className="font-medium text-text">{label}</p>
                <p className="wrap-anywhere font-mono text-text-2"><Bdi>{names.join(', ')}</Bdi></p>
              </div>
            ))}
            {scan.truncated && <p className="text-muted">{translate(locale, 'xwhmMail.dnsUpkeep.folderHoldsMoreFilesOne')}</p>}
          </div>
        )}
      </CardBody>
      <CardFooter>
        <Button variant="secondary" loading={busy} onClick={() => void read()}>{translate(locale, 'xwhmMail.dnsUpkeep.scanConfiguration')}</Button>
        {leftovers > 0 && <Button variant="danger" onClick={() => setConfirming(true)}>{translate(locale, 'xwhmMail.dnsUpkeep.removeLeftovers')}</Button>}
      </CardFooter>
      <ConfirmDialog
        targetLabel={groups.flatMap(([, names]) => names).join('\n')}
        reversible={false}
        open={confirming}
        onOpenChange={setConfirming}
        title={translate(locale, 'xwhmMail.dnsUpkeep.removeNameServerLeftovers')}
        description={translate(locale, 'xwhmMail.dnsUpkeep.zoneListWrittenAgainSaved')}
        destructive
        confirmLabel={translate(locale, 'xwhmMail.dnsUpkeep.removeLeftovers')}
        onConfirm={async () => {
          await apiPost('/api/server/dns-ops/cleanup', {})
          await read()
        }}
      />
    </Card>
  )
}
