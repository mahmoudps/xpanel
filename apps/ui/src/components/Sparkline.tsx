export interface SparklineProps {
  readonly values: readonly number[]
  readonly label: string
  readonly height?: number
  readonly width?: number
  readonly tone?: 'accent' | 'ok' | 'warn' | 'bad'
  readonly className?: string
}

const STROKE_CLASSES: Record<NonNullable<SparklineProps['tone']>, string> = {
  accent: 'stroke-accent',
  ok: 'stroke-ok',
  warn: 'stroke-warn',
  bad: 'stroke-bad',
}

export function Sparkline({
  values,
  label,
  height = 32,
  width = 112,
  tone = 'accent',
  className = '',
}: SparklineProps) {
  if (values.length === 0) {
    return (
      <div className={`ds-chart inline-flex items-center text-[12px] text-muted ${className}`.trim()} aria-label={label}>
        —
      </div>
    )
  }

  const min = Math.min(...values)
  const max = Math.max(...values)
  const span = max - min || 1
  const pad = 2
  const innerW = width - pad * 2
  const innerH = height - pad * 2

  const points = values
    .map((val, idx) => {
      const x = values.length === 1 ? pad + innerW / 2 : pad + (idx / (values.length - 1)) * innerW
      const y = pad + innerH - ((val - min) / span) * innerH
      return `${x.toFixed(1)},${y.toFixed(1)}`
    })
    .join(' ')

  return (
    <svg
      className={`ds-chart shrink-0 ${className}`.trim()}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      role="img"
      aria-label={label}
    >
      <polyline
        fill="none"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        className={STROKE_CLASSES[tone]}
        points={points}
      />
    </svg>
  )
}
