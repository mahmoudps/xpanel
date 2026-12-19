import { useId } from 'react'
import { formatNumber } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'

export interface SparklineProps {
  readonly values: readonly number[]
  readonly label: string
  readonly height?: number
  readonly width?: number
  readonly tone?: 'accent' | 'ok' | 'warn' | 'bad'
  readonly className?: string
}

const COLORS: Record<NonNullable<SparklineProps['tone']>, string> = {
  accent: 'text-accent',
  ok: 'text-ok',
  warn: 'text-warn',
  bad: 'text-bad',
}

export function Sparkline({
  values,
  label,
  height = 32,
  width = 112,
  tone = 'accent',
  className = '',
}: SparklineProps) {
  const { t, locale } = useI18n()
  const description = useId()
  const first = values[0]
  const last = values.at(-1)
  let low = Infinity
  let high = -Infinity
  for (const value of values) {
    low = Math.min(low, value)
    high = Math.max(high, value)
  }
  // Neither bridge a missing sample nor imply that a flat series sits at zero.
  const range = high - low
  if (first === undefined || last === undefined || !Number.isFinite(range)) {
    return (
      <span className={`ds-chart inline-flex items-center text-muted ${className}`.trim()}
        role="img" aria-label={`${label} · ${t('states.unavailable')}`}>—</span>
    )
  }

  const pad = 3
  const y = (value: number) => range ? height - pad - ((value - low) / range) * (height - 2 * pad) : height / 2
  const x = (index: number) => values.length > 1 ? pad + index / (values.length - 1) * (width - 2 * pad) : width / 2
  const format = (value: number) => formatNumber(value, locale, { maximumSignificantDigits: 6 })
  return (
    <svg
      className={`ds-chart min-w-0 max-w-full ${COLORS[tone]} ${className}`.trim()}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      role="img"
      aria-label={label}
      aria-describedby={description}
    >
      <desc id={description}>{t('states.trendRange', {
        first: format(first), last: format(last), low: format(low), high: format(high),
      })}</desc>
      {values.length > 1 && <polyline
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
        vectorEffect="non-scaling-stroke"
        points={values.map((value, i) => `${x(i).toFixed(1)},${y(value).toFixed(1)}`).join(' ')}
      />}
      <circle cx={x(values.length - 1)} cy={y(last)} r="2.5" fill="currentColor" />
    </svg>
  )
}
