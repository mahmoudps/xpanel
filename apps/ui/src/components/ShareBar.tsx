/** A part of a whole as a thin bar, beside the number it draws. It fills from the start of the line. */
export function ShareBar({ percent, className = '' }: { readonly percent: number; readonly className?: string }) {
  return (
    <svg className={`ds-share ${className}`.trim()} aria-hidden="true">
      <rect width={`${percent.toFixed(1)}%`} height="100%" rx="2" />
    </svg>
  )
}
