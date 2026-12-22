import type { ReactNode } from 'react'

export type ColumnSplit = '6:6' | '7:5' | '5:7' | '8:4' | '4:8'

export interface ColumnsProps {
  /** The widths of the two columns, in twelfths. */
  readonly split?: ColumnSplit
  /**
   * The cards have one role: a comparison, options, plans, a pair of settings. They get one width, one height, and their
   * headers, contents and footers each stand on one line. Give them the same fields first; this closes the last pixels.
   */
  readonly peers?: boolean
  readonly children: ReactNode
}

/**
 * One band of cards side by side, each as tall as its content; one column on a narrow page. Each child is a column: a
 * card on its own, or a `Column` of several. A child without a neighbour is a band of the full width.
 */
export function Columns({ split = '6:6', peers = false, children }: ColumnsProps) {
  return <div className="ds-columns" data-split={peers ? undefined : split} data-peers={peers || undefined}>{children}</div>
}

/** Related short cards, one under the other, beside a taller neighbour in `Columns`. */
export function Column({ children }: { readonly children: ReactNode }) {
  return <div className="ds-column">{children}</div>
}
