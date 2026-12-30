import { Undo2 } from 'lucide-react'
import { Bdi, Button, Card, CardBody, CardHeader, DateCell, EmptyState, ScrollRegion } from '../../../../components/index.ts'
import { apiPost } from '../../../../lib/api-client.ts'
import { formatDateTime } from '../../../../lib/formatters.ts'
import { useI18n } from '../../../../lib/i18n.tsx'
import '../messages.ts'
import type { Change } from '../../security/protection/firewall.ts'
import { numberOf, pastOf, type Done } from './repair.ts'
import { useRepairWords } from './words.ts'

/** From this many entries on, the list scrolls. */
const LONG = 8

/** The repairs that ended, the newest first, each with its way back while there is one. */
export function DoneBefore({ done, change, locked }: { readonly done: readonly Done[]; readonly change: Change; readonly locked: boolean }) {
  const { t, locale } = useI18n()
  const words = useRepairWords()
  const heading = t('xwhmMonitoring.repairCenter.doneBefore')
  const entries = pastOf(done)
  const list = (
    <ul className="ds-plan" data-plain>
      {entries.map(entry => {
        const target = words.pastTarget(entry)
        const lost = numberOf(entry.facts, 'lostRows')
        return (
          <li key={entry.id}>
            <div>
              <p className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{words.past(entry)}</p>
              {target && (target.named
                ? <Bdi className="block font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">{target.text}</Bdi>
                : <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{target.text}</p>)}
              {entry.failed !== undefined && (
                <p className="text-[13px] leading-(--ds-lh-13) text-bad">{t('xwhmMonitoring.repairCenter.didNotWork')} {words.reason(entry.failed)}</p>
              )}
              {lost !== null && lost > 0 && <p className="text-[13px] leading-(--ds-lh-13) text-bad">{t('xwhmMonitoring.repairCenter.rowsLost', { count: lost })}</p>}
              {entry.kept && !entry.undo && (
                <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                  {t('xwhmMonitoring.repairCenter.copyIn')} <Bdi className="font-mono wrap-anywhere">{entry.kept}</Bdi>
                </p>
              )}
              <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                <DateCell>{formatDateTime(entry.at, locale)}</DateCell>
                {entry.actor === 'system' && <> · {t('xwhmMonitoring.repairCenter.atNight')}</>}
                {entry.undoneAt && <> · {t('xwhmMonitoring.repairCenter.takenBack')}</>}
              </p>
            </div>
            {entry.undo && (
              <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<Undo2 className="size-4" aria-hidden="true" />}
                aria-label={`${t('xwhmMonitoring.repairCenter.undo')}: ${words.past(entry)}${target ? ` ${target.text}` : ''}`}
                onClick={() => void change(() => apiPost('/api/server/repair/undo', { id: entry.id }), t('xwhmMonitoring.repairCenter.undone'))}>
                {t('xwhmMonitoring.repairCenter.undo')}
              </Button>
            )}
          </li>
        )
      })}
    </ul>
  )
  return (
    <Card>
      <CardHeader title={heading} />
      {done.length === 0 ? (
        <CardBody><EmptyState title={t('xwhmMonitoring.repairCenter.nothingDone')} description={t('xwhmMonitoring.repairCenter.nothingDoneHint')} /></CardBody>
      ) : (
        entries.length < LONG ? list : <ScrollRegion label={heading}>{list}</ScrollRegion>
      )}
    </Card>
  )
}
