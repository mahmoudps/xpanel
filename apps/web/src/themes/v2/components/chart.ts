import { escapeHtml } from '../html.ts'

// Small inline SVG charts. Paths are computed here deterministically; axis labels are HTML outside the SVG and the
// time axis keeps data order (dir="ltr") in every locale, like other technical values. The
// legend never relies on color alone (solid vs dashed line plus text).

const round = (value: number): number => Math.round(value * 100) / 100
const ratio = (value: number, max: number): number => (max > 0 && Number.isFinite(value) ? Math.min(1, Math.max(0, value / max)) : 0)
const validSample = (value: number | null | undefined): value is number =>
  value !== null && value !== undefined && Number.isFinite(value)

/** Line and area paths of a series scaled into a width x height box (0 at the bottom), preserving null-bucket gaps. */
export function seriesPaths(
  values: readonly (number | null)[],
  width: number,
  height: number,
  max = Math.max(...values.filter(validSample), 0),
): { line: string; area: string } {
  const step = values.length > 1 ? width / (values.length - 1) : 0
  const runs: { x: number; y: number }[][] = []
  let current: { x: number; y: number }[] = []
  values.forEach((value, index) => {
    if (validSample(value)) {
      current.push({ x: round(index * step), y: round(height - ratio(value, max) * height) })
    } else if (current.length) {
      runs.push(current)
      current = []
    }
  })
  if (current.length) runs.push(current)
  const lines: string[] = []
  const areas: string[] = []
  for (const run of runs) {
    if (run.length === 1) {
      const point = run[0]!
      lines.push(`M${point.x} ${point.y}L${point.x} ${point.y}`)
    } else {
      const seg = `M${run.map(point => `${point.x} ${point.y}`).join('L')}`
      lines.push(seg)
      areas.push(`${seg}L${run[run.length - 1]!.x} ${height}L${run[0]!.x} ${height}Z`)
    }
  }
  return { line: lines.join(''), area: areas.join('') }
}

export const sparklinePaths = (values: readonly (number | null)[], width: number, height: number): { line: string; area: string } =>
  seriesPaths(values, width, height - 2)

export interface LineSeries {
  label: string
  values: readonly (number | null)[]
  /** The second series is dashed so it reads without color. */
  dashed?: boolean
}

export interface LineChartProps {
  /** Text summary of what the chart shows (role="img"). */
  label: string
  series: readonly LineSeries[]
  max: number
  /** Y axis labels from top to bottom, such as 100% .. 0%. */
  yTicks?: readonly string[]
  xTicks?: readonly string[]
  height?: number
}

const PRESET_HEIGHTS = new Set([120, 150, 230, 240])
const heightModifier = (explicit: number | undefined, fallback: number): { height: number; cls: string } => {
  const height = explicit ?? fallback
  if (explicit === undefined || height === fallback) return { height, cls: '' }
  return { height, cls: PRESET_HEIGHTS.has(height) ? ` v2-chart--h${height}` : ' v2-chart--custom' }
}

export function lineChart(props: LineChartProps): string {
  const W = 288, H = 100
  const grid = (props.yTicks ?? []).length > 1
    ? `<path d="${props.yTicks!.map((_, i, all) => `M0 ${round((i / (all.length - 1)) * H)}H${W}`).join('')}" stroke="var(--line)" stroke-width="1" vector-effect="non-scaling-stroke" fill="none"/>` : ''
  // Later series are drawn first so the primary series stays on top.
  const layers = [...props.series].reverse().filter(series => series.values.length > 1 && series.values.some(validSample)).map(series => {
    const { line, area } = seriesPaths(series.values, W, H, props.max)
    const color = series.dashed ? 'var(--chart-2)' : 'var(--accent)'
    const areaPath = area ? `<path d="${area}" fill="${color}" opacity="${series.dashed ? '0.10' : '0.14'}"/>` : ''
    return `${areaPath}<path d="${line}" fill="none" stroke="${color}" stroke-width="2"${series.dashed ? ' stroke-dasharray="5 4"' : ''} vector-effect="non-scaling-stroke" stroke-linecap="round" stroke-linejoin="round"/>`
  }).join('')
  const { height, cls: heightCls } = heightModifier(props.height, 240)
  const plotCls = props.yTicks?.length ? 'v2-chart__plot' : 'v2-chart__plot v2-chart__plot--no-y'
  const legend = props.series.map(series => `<li><svg aria-hidden="true" width="20" height="8" viewBox="0 0 20 8"><path d="M0 4h20" stroke="${series.dashed ? 'var(--chart-2)' : 'var(--accent)'}" stroke-width="2.5"${series.dashed ? ' stroke-dasharray="5 3"' : ''}/></svg>${escapeHtml(series.label)}</li>`).join('')
  return `<figure class="v2-chart${heightCls}">
<div class="${plotCls}" dir="ltr">${props.yTicks?.length ? `<div class="v2-chart__y v2-num" aria-hidden="true">${props.yTicks.map(tick => `<span>${escapeHtml(tick)}</span>`).join('')}</div>` : ''}
<div class="v2-chart__area"><svg role="img" aria-label="${escapeHtml(props.label)}" height="${height}" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none">${grid}${layers}</svg>${props.xTicks?.length ? `<div class="v2-chart__x v2-num" aria-hidden="true">${props.xTicks.map(tick => `<span>${escapeHtml(tick)}</span>`).join('')}</div>` : ''}</div></div>
<ul class="v2-chart__legend">${legend}</ul>
</figure>`
}

export interface BarChartProps {
  label: string
  bars: readonly { label: string; value: number }[]
  max: number
  height?: number
}

export function barChart(props: BarChartProps): string {
  const n = Math.max(props.bars.length, 1), H = 100, slot = 10
  const { height, cls: heightCls } = heightModifier(props.height, 120)
  const rects = props.bars.map((bar, i) => {
    const h = round(ratio(bar.value, props.max) * H)
    return `<rect x="${i * slot + 2}" y="${round(H - h)}" width="${slot - 4}" height="${h}" rx="1.5" fill="var(--accent-fill)"/>`
  }).join('')
  return `<figure class="v2-chart v2-chart--bars${heightCls}" dir="ltr"><svg role="img" aria-label="${escapeHtml(props.label)}" height="${height}" viewBox="0 0 ${n * slot} ${H}" preserveAspectRatio="none"><path d="M0 ${H}H${n * slot}" stroke="var(--line)" vector-effect="non-scaling-stroke"/>${rects}</svg><div class="v2-chart__x v2-num" aria-hidden="true">${props.bars.map(bar => `<span>${escapeHtml(bar.label)}</span>`).join('')}</div></figure>`
}

export const CHART_CSS = `.v2-chart{--v2-chart-h:240px;display:flex;flex-direction:column;gap:var(--space-2);min-width:0}
.v2-chart--bars{--v2-chart-h:120px}
.v2-chart--h120{--v2-chart-h:120px}.v2-chart--h150{--v2-chart-h:150px}.v2-chart--h230{--v2-chart-h:230px}.v2-chart--h240{--v2-chart-h:240px}
.v2-chart__plot{display:grid;grid-template-columns:auto minmax(0,1fr);gap:var(--space-1);grid-template-areas:"y plot" ". x"}
.v2-chart__plot--no-y{grid-template-columns:minmax(0,1fr);grid-template-areas:"plot" "x"}
.v2-chart__y{grid-area:y;display:flex;flex-direction:column;justify-content:space-between;align-self:stretch;font-size:11px;color:var(--muted);text-align:end}
.v2-chart__area{display:contents}
.v2-chart svg[role=img]{display:block;inline-size:100%}
.v2-chart__plot svg[role=img]{grid-area:plot}
.v2-chart:not(.v2-chart--custom) svg[role=img]{block-size:var(--v2-chart-h)}
.v2-chart__x{display:flex;justify-content:space-between;gap:4px;font-size:11px;color:var(--muted)}
.v2-chart__plot .v2-chart__x{grid-area:x}
.v2-chart--bars .v2-chart__x>span{flex:1 1 0;text-align:center}
.v2-chart__legend{list-style:none;margin:0;padding:0;display:flex;flex-wrap:wrap;gap:var(--space-1) var(--space-3);font-size:13px;color:var(--text-2)}
.v2-chart__legend li{display:inline-flex;align-items:center;gap:var(--space-1)}
`
