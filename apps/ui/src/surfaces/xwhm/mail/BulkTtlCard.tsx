import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardFooter, CardHeader, Field, Input, ScrollRegion, StatusBadge, useToast } from '../../../components/index.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { TTL_MAX } from '../../xpanel/domains/types.ts'
import { applyTtl, changing, previewTtl, ttlToast, type TtlPreview } from './bulk.ts'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

export interface BulkTtlCardProps {
  /** Every zone of the server. */
  readonly zones: readonly string[]
  /** The list is long and takes the height of the cards beside it. */
  readonly beside: boolean
  readonly loading: boolean
  readonly onRefresh: () => void
  readonly onApplied: () => Promise<unknown>
}

/** One TTL for the zones chosen here: a preview of exactly these zones and this TTL, then the change. */
export function BulkTtlCard({ zones, beside, loading, onRefresh, onApplied }: BulkTtlCardProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [ttl, setTtl] = useState('3600')
  const [query, setQuery] = useState('')
  const [picked, setPicked] = useState<ReadonlySet<string>>(() => new Set())
  const [preview, setPreview] = useState<TtlPreview | null>(null)
  const [busy, setBusy] = useState(false)

  const chosen = zones.filter(zone => picked.has(zone))
  const shown = zones.filter(zone => zone.includes(query.trim().toLowerCase()))
  const allShown = shown.length > 0 && shown.every(zone => picked.has(zone))
  const seconds = Number(ttl)
  const valid = Number.isSafeInteger(seconds) && seconds >= 1 && seconds <= TTL_MAX
  const outcome = new Map(preview?.rows.map(row => [row.zone, row]))
  const title = translate(locale, 'xwhmMail.dnsZones.bulkTtlUpdate')

  // A preview is of one TTL and one choice of zones: a change of either ends it.
  const pick = (names: readonly string[], on: boolean) => {
    setPreview(null)
    setPicked((before) => {
      const next = new Set(before)
      for (const name of names) {
        if (on) next.add(name)
        else next.delete(name)
      }
      return next
    })
  }

  const run = async (failure: string, work: () => Promise<void>) => {
    setBusy(true)
    try {
      await work()
    } catch (err) {
      pushToast({ title: failure, description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setBusy(false)
    }
  }
  const showPreview = () => run(translate(locale, 'xwhmMail.dnsZones.ttlPreviewFailed'), async () => setPreview(await previewTtl(seconds, chosen)))
  const apply = (agreed: TtlPreview) => run(translate(locale, 'xwhmMail.dnsZones.ttlUpdateFailed'), async () => {
    const result = await applyTtl(agreed)
    setPreview(null)
    pushToast(ttlToast(result, locale))
    await onApplied()
  })

  return (
    <Card held={beside}>
      <CardHeader
        title={
          <span className="flex flex-wrap items-center gap-2">
            <span>{title}</span>
            <StatusBadge tone={chosen.length ? 'info' : 'neutral'} label={translate(locale, 'xwhmMail.bulk.chosenOfAll', { chosen: formatNumber(chosen.length, locale), all: formatNumber(zones.length, locale) })} />
          </span>
        }
        subtitle={translate(locale, 'xwhmMail.bulk.chooseZonesPreviewApply')}
        actions={
          <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={onRefresh} loading={loading}>
            {t('common.refresh')}
          </Button>
        }
      />
      <CardBody className="space-y-4">
        <div className="grid grid-cols-1 items-end gap-4 sm:grid-cols-2">
          <Field label={translate(locale, 'xwhmMail.dnsZones.targetTtlSeconds')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                type="number"
                min={1}
                max={TTL_MAX}
                step={1}
                technicalLtr
                disabled={busy}
                value={ttl}
                onChange={(event) => { setPreview(null); setTtl(event.target.value) }}
              />
            )}
          </Field>
          <label className="flex min-h-11 cursor-pointer items-center gap-2 text-[14px] leading-(--ds-lh-14) font-medium text-text sm:min-h-10">
            <input
              type="checkbox"
              className="size-4 accent-accent"
              checked={allShown}
              disabled={busy || !shown.length}
              ref={(box) => { if (box) box.indeterminate = !allShown && shown.some(zone => picked.has(zone)) }}
              onChange={event => pick(shown, event.target.checked)}
            />
            {translate(locale, shown.length < zones.length ? 'xwhmMail.bulk.allShown' : 'xwhmMail.bulk.allZones', { count: formatNumber(shown.length, locale) })}
          </label>
        </div>
        {zones.length === 0 ? (
          <p className="text-[13px] text-muted">{translate(locale, 'xwhmMail.dnsZones.noDnsZonesFound')}</p>
        ) : (
          <ScrollRegion label={title} count={shown.length} query={query} onQuery={setQuery}>
            <ul className="list-none p-0">
              {shown.map((zone) => {
                const row = outcome.get(zone)
                return (
                  <li key={zone} className="min-w-0">
                    <label className="flex min-h-11 cursor-pointer items-center gap-2 text-[14px] leading-(--ds-lh-14) text-text sm:min-h-9">
                      <input type="checkbox" className="size-4 shrink-0 accent-accent" disabled={busy} checked={picked.has(zone)} onChange={event => pick([zone], event.target.checked)} />
                      <span className="min-w-0 wrap-anywhere">
                        <Bdi className="font-mono text-[13px]">{zone}</Bdi>
                        {row && <span className="text-[13px] text-text-2"> — {stateLabel(locale, row.state)} ({formatNumber(row.changes, locale)})</span>}
                      </span>
                    </label>
                  </li>
                )
              })}
            </ul>
          </ScrollRegion>
        )}
      </CardBody>
      <CardFooter>
        {preview && (
          <p role="status" className="text-[13px] text-text-2">
            {translate(locale, 'xwhmMail.bulk.zonesThatChange', { count: formatNumber(changing(preview).length, locale) })}
          </p>
        )}
        <Button variant="secondary" loading={busy && !preview} disabled={busy || !valid || !chosen.length} onClick={() => void showPreview()}>
          {translate(locale, 'xwhmMail.dnsZones.previewTtlChanges')}
        </Button>
        {preview && (
          <Button variant="primary" loading={busy} disabled={busy || !changing(preview).length} onClick={() => void apply(preview)}>
            {t('common.apply')}
          </Button>
        )}
      </CardFooter>
    </Card>
  )
}
