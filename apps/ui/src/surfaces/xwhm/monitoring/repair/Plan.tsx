import { Eraser, RefreshCw, TriangleAlert, Wrench } from 'lucide-react'
import { useId, useState } from 'react'
import { Link } from 'react-router'
import { Bdi, Button, Card, CardBody, CardFooter, CardHeader, ConfirmDialog, EmptyState, ScrollRegion, ShareBar } from '../../../../components/index.ts'
import { apiPost } from '../../../../lib/api-client.ts'
import { formatNumber } from '../../../../lib/formatters.ts'
import { useI18n } from '../../../../lib/i18n.tsx'
import '../messages.ts'
import type { Change } from '../../security/protection/firewall.ts'
import { goesForGood, numberOf, rowsOf, sumOf, type AreaView, type Row } from './repair.ts'
import { useRepairWords } from './words.ts'

/** From this many lines on, a list scrolls and has a search. */
const LONG = 10

/** What will be done in one area. Every line can be left out before it starts. */
export function Plan({ area, change, locked }: {
  readonly area: AreaView
  readonly change: Change
  readonly locked: boolean
}) {
  const { t, locale } = useI18n()
  const words = useRepairWords()
  const [picks, setPicks] = useState<Readonly<Record<string, boolean>>>({})
  const [query, setQuery] = useState('')
  const [asking, setAsking] = useState(false)
  const rows = rowsOf(area.steps)
  const isPicked = (row: Row) => row.can && (picks[row.key] ?? row.chosen)
  const picked = rows.filter(isPicked)
  const wanted = query.trim().toLowerCase()
  const shown = wanted ? rows.filter(row => `${words.title(row)} ${row.what} ${row.names?.join(' ') ?? ''}`.toLowerCase().includes(wanted)) : rows
  const space = area.id === 'space'
  const freed = sumOf(picked, 'bytes')
  const largest = Math.max(1, ...rows.map(row => row.bytes ?? 0))
  const forGood = picked.filter(goesForGood)
  const name = words.areas[area.id]
  const heading = `${space ? t('xwhmMonitoring.repairCenter.whatCanBeFreed') : t('xwhmMonitoring.repairCenter.whatWillBeDone')} · ${name}`
  const verb = space ? t('xwhmMonitoring.repairCenter.freeSpace') : t('xwhmMonitoring.repairCenter.repair')
  const run = async () => {
    await change(() => apiPost('/api/server/repair/apply', { area: area.id, steps: picked.flatMap(row => row.ids) }),
      t('xwhmMonitoring.repairCenter.repairStarted'))
  }
  const [calm, calmHint] = words.summary(area)
  const list = (
    <ul className="ds-plan">
      {shown.map(row => (
        <PlanRow key={row.key} row={row} picked={isPicked(row)} locked={locked} percent={space ? (row.bytes ?? 0) / largest * 100 : null}
          onPick={on => setPicks(before => ({ ...before, [row.key]: on }))} />
      ))}
    </ul>
  )

  return (
    <Card>
      <CardHeader title={heading} actions={
        <Button variant="ghost" size="sm" disabled={locked} leadingIcon={<RefreshCw className="size-4" aria-hidden="true" />}
          onClick={() => void change(() => apiPost('/api/server/repair/check', { area: area.id }), t('xwhmMonitoring.repairCenter.checkStarted'))}>
          <span className="max-sm:sr-only">{t('xwhmMonitoring.repairCenter.checkAgain')}</span>
        </Button>
      } />
      {space && <CardBody className="border-b border-line pb-4"><DiskMeter facts={area.facts} freed={freed} /></CardBody>}
      {rows.length === 0 ? (
        <CardBody>
          <EmptyState title={area.state === 'good' ? t('xwhmMonitoring.repairCenter.nothingToRepair') : calm} description={calmHint} />
        </CardBody>
      ) : (
        <>
          {rows.length < LONG ? list : <CardBody><ScrollRegion label={heading} count={shown.length} query={query} onQuery={setQuery}>{list}</ScrollRegion></CardBody>}
          {rows.some(row => row.can) && (
            <CardFooter className="mt-0!">
              <p className="min-w-0 flex-1 text-[14px] leading-(--ds-lh-14) text-text-2">
                {space ? t('xwhmMonitoring.repairCenter.frees', { size: words.size(freed) })
                  : picked.length > 0 && picked.every(row => row.undo) ? t('xwhmMonitoring.repairCenter.canBeUndone')
                  : t('xwhmMonitoring.repairCenter.linesPicked', { count: formatNumber(picked.length, locale) })}
              </p>
              <Button variant="primary" disabled={locked || picked.length === 0}
                leadingIcon={space ? <Eraser className="size-4" aria-hidden="true" /> : <Wrench className="size-4" aria-hidden="true" />}
                onClick={() => forGood.length > 0 ? setAsking(true) : void run()}>
                {verb}
              </Button>
            </CardFooter>
          )}
        </>
      )}
      <ConfirmDialog open={asking} onOpenChange={setAsking} destructive reversible={false} confirmLabel={verb}
        title={t('xwhmMonitoring.repairCenter.removeForGood')}
        description={space ? t('xwhmMonitoring.repairCenter.removeForGoodHint') : t('xwhmMonitoring.repairCenter.removesPackages')}
        targetLabel={forGood.map(row => space ? words.title(row) : row.names?.join(', ') ?? '').join(' · ')}
        onConfirm={async () => { setAsking(false); await run() }} />
    </Card>
  )
}

function PlanRow({ row, picked, locked, percent, onPick }: {
  readonly row: Row
  readonly picked: boolean
  readonly locked: boolean
  readonly percent: number | null
  readonly onPick: (on: boolean) => void
}) {
  const words = useRepairWords()
  const id = useId()
  const target = words.target(row)
  const help = words.help(row)
  const amount = words.amount(row)
  const more = (row.names?.length ?? 0) - 3
  return (
    <li>
      {row.can
        ? <input id={id} type="checkbox" checked={picked} disabled={locked} aria-describedby={`${id}-note`} onChange={event => onPick(event.target.checked)}
            className="size-4 accent-accent cursor-pointer disabled:cursor-not-allowed" />
        : <TriangleAlert className="size-4 text-warn" aria-hidden="true" />}
      <label htmlFor={row.can ? id : undefined}>
        <span className="block text-[14px] leading-(--ds-lh-14) text-text">{words.title(row)}</span>
        {target && (
          <Bdi className="block font-mono text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">
            {target}{more > 0 && row.kind !== 'files-owner' && row.kind !== 'files-open' ? ' …' : ''}
          </Bdi>
        )}
        <span id={`${id}-note`} className="block text-[13px] leading-(--ds-lh-13) text-text-2">{words.note(row)}</span>
      </label>
      {help ? <Link to={help.to} className="text-[14px] leading-(--ds-lh-14) font-medium text-accent underline">{help.label}</Link>
        : amount && <strong><Bdi>{amount}</Bdi></strong>}
      {percent !== null && <ShareBar percent={percent} />}
    </li>
  )
}

/** The disk as one bar: what stays in use, what goes, and what is free. */
function DiskMeter({ facts, freed }: { readonly facts: AreaView['facts']; readonly freed: number }) {
  const { t } = useI18n()
  const { size } = useRepairWords()
  const total = numberOf(facts, 'total') ?? 0
  const used = Math.min(numberOf(facts, 'used') ?? 0, total)
  if (total === 0) return null
  const gone = Math.min(freed, used)
  const parts = [
    ['used', t('xwhmMonitoring.repairCenter.inUse'), used - gone],
    ['freed', t('xwhmMonitoring.repairCenter.willBeFreed'), gone],
    ['free', t('xwhmMonitoring.repairCenter.free'), total - used],
  ] as const
  return (
    <div className="space-y-2">
      <svg className="ds-disk" aria-hidden="true">
        <rect data-part="freed" width={`${(used / total * 100).toFixed(1)}%`} height="100%" />
        <rect data-part="used" width={`${((used - gone) / total * 100).toFixed(1)}%`} height="100%" />
      </svg>
      <dl className="flex flex-wrap gap-x-4 gap-y-1 text-[13px] leading-(--ds-lh-13) text-text-2">
        {parts.map(([part, label, bytes]) => (
          <div key={part} className="flex items-center gap-2">
            <dt className="flex items-center gap-2"><i className="ds-disk__key" data-part={part} aria-hidden="true" />{label}</dt>
            <dd className="font-medium text-text"><Bdi>{size(bytes)}</Bdi></dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
