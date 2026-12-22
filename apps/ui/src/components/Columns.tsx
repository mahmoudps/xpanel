import type { ReactNode } from 'react'

/** The bands of a page under its header, from the most important down, with one distance between them. */
export function Bands({ children }: { readonly children: ReactNode }) {
  return <div className="ds-bands">{children}</div>
}

export type ColumnSplit = '6:6' | '7:5' | '5:7' | '8:4' | '4:8'

export interface ColumnsProps {
  /** The widths of the two columns, in twelfths. */
  readonly split?: ColumnSplit
  readonly children: ReactNode
}

/**
 * One band of cards side by side, each as tall as its content; one column on a narrow page. Each child is a column: a
 * card on its own, or a `Column` of several. A child without a neighbour is a band of the full width.
 */
export function Columns({ split = '6:6', children }: ColumnsProps) {
  return <div className="ds-columns" data-split={split}>{children}</div>
}

/** Related short cards, one under the other, beside a taller neighbour in `Columns`. */
export function Column({ children }: { readonly children: ReactNode }) {
  return <div className="ds-column">{children}</div>
}
