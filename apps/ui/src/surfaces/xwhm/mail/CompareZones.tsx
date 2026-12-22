import { SearchCheck } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, DataTable, Dialog, ErrorState, Skeleton, StatusBadge, type StatusTone } from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorInfo } from '../server/shared.tsx'
import './messages.ts'

type ZoneState = 'in_sync' | 'behind' | 'ahead' | 'not_served' | 'refused' | 'unreachable' | 'local_unavailable'

interface Verification {
  readonly zones: readonly { readonly zone: string; readonly localSerial: number | null; readonly peerSerial: number | null; readonly state: ZoneState }[]
  readonly truncated: boolean
}

function zoneState(state: ZoneState, locale: LocaleCode): { tone: StatusTone; label: string } {
  switch (state) {
    case 'in_sync': return { tone: 'ok', label: translate(locale, 'xwhmMail.compareZones.sameVersion') }
    case 'behind': return { tone: 'warn', label: translate(locale, 'xwhmMail.compareZones.peerBehind') }
    case 'ahead': return { tone: 'warn', label: translate(locale, 'xwhmMail.compareZones.peerAhead') }
    case 'not_served': return { tone: 'bad', label: translate(locale, 'xwhmMail.compareZones.notPeer') }
    case 'refused': return { tone: 'bad', label: translate(locale, 'xwhmMail.compareZones.peerRefusedQuestion') }
    case 'unreachable': return { tone: 'bad', label: translate(locale, 'xwhmMail.compareZones.peerDidNotAnswer') }
    case 'local_unavailable': return { tone: 'bad', label: translate(locale, 'xwhmMail.compareZones.serverDoesNotServe') }
  }
}

/** Compares the version of every zone here with the one a secondary name server answers. */
export function CompareZones({ peer }: { readonly peer: string }) {
  const { locale } = useI18n()
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button variant="secondary" size="sm" aria-label={`${translate(locale, 'xwhmMail.compareZones.compareZones')}: ${peer}`} onClick={() => setOpen(true)}>
        <SearchCheck className="size-4" aria-hidden="true" />
        {translate(locale, 'xwhmMail.compareZones.compareZones')}
      </Button>
      {open && <ZoneComparison peer={peer} onClose={() => setOpen(false)} />}
    </>
  )
}

function ZoneComparison({ peer, onClose }: { readonly peer: string; readonly onClose: () => void }) {
  const { locale, t } = useI18n()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<Verification>(`/api/server/sec/dns-cluster/verify?peer=${encodeURIComponent(peer)}`, { signal }),
    { deps: [peer, locale] },
  )
  return (
    <Dialog
      open
      onOpenChange={(next) => { if (!next) onClose() }}
      title={peer}
      description={translate(locale, 'xwhmMail.compareZones.versionEachZoneHerePeer')}
      footer={
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="secondary" onClick={() => void reload()}>{t('common.refresh')}</Button>
          <Button variant="primary" onClick={onClose}>{t('common.close')}</Button>
        </div>
      }
    >
      <div className="grid gap-4">
        {error && <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />}
        {!data && !error && <Skeleton heightClass="h-40" />}
        {data?.truncated && <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.compareZones.onlyFirstZonescountZones', { zonesCount: data.zones.length })} />}
        {data && (
          <DataTable
            rows={data.zones}
            getRowId={(row) => row.zone}
            getRowLabel={(row) => row.zone}
            searchable
            emptyTitle={translate(locale, 'xwhmMail.compareZones.serverHasNoZones')}
            columns={[
              { id: 'zone', header: translate(locale, 'xwhmMail.common.zone'), mobileRole: 'primary', sortValue: (row) => row.zone, cell: (row) => <Bdi className="font-mono">{row.zone}</Bdi> },
              { id: 'serial', header: translate(locale, 'xwhmMail.compareZones.herePeer'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[12px]">{row.localSerial ?? '—'} / {row.peerSerial ?? '—'}</Bdi> },
              { id: 'state', header: t('common.status'), mobileRole: 'metric', sortValue: (row) => row.state, cell: (row) => <StatusBadge {...zoneState(row.state, locale)} /> },
            ]}
          />
        )}
        {data && data.zones.length > 0 && (
          <p className="text-[13px] text-text-2">
            {translate(locale, 'xwhmMail.compareZones.zonesChecked')} {formatNumber(data.zones.length, locale)}
          </p>
        )}
      </div>
    </Dialog>
  )
}
