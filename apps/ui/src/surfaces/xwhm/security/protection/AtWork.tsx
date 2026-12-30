import { Bdi, Card } from '../../../../components/index.ts'
import { ProgressBar } from '../../../../components/ProgressMeter.tsx'

/** Work that runs on the server while the page is open: what it does, where it is and how far it came. */
export function AtWork({ doing, at, percent }: {
  readonly doing: string
  readonly at?: string | null
  /** Left out when nobody can say how far it is. */
  readonly percent?: number
}) {
  return (
    <Card>
      <div className="space-y-2" role="status">
        <p className="text-[14px] leading-(--ds-lh-14) text-text">{doing} {at && <Bdi className="text-text-2">{at}</Bdi>}</p>
        <ProgressBar percent={percent} label={doing} valueText={doing} />
      </div>
    </Card>
  )
}
