export interface BarMeterProps {
  readonly value: number | null
  readonly label: string
  readonly warnAt?: number
  readonly badAt?: number
  readonly className?: string
}

export function BarMeter({
  value,
  label,
  warnAt = 80,
  badAt = 95,
  className = '',
}: BarMeterProps) {
  const clamped = value === null || !Number.isFinite(value) ? 0 : Math.min(100, Math.max(0, value))
  const fillClass =
    value === null
      ? 'fill-muted'
      : clamped >= badAt
        ? 'fill-bad'
        : clamped >= warnAt
          ? 'fill-warn'
          : 'fill-accent'

  return (
    <svg
      className={`ds-chart w-full h-2 block ${className}`.trim()}
      viewBox="0 0 100 8"
      preserveAspectRatio="none"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(clamped)}
    >
      <rect x="0" y="0" width="100" height="8" rx="4" className="fill-sunken" />
      {clamped > 0 && <rect x="0" y="0" width={clamped.toFixed(1)} height="8" rx="4" className={fillClass} />}
    </svg>
  )
}
