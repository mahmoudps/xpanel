import type { ReactNode } from 'react'

export interface ScrollRegionProps {
  /** Names the region for screen readers: the title of its card. */
  readonly label: string
  readonly children: ReactNode
}

/**
 * The records of a log, an activity list or another long list, straight in a `CardBody`. It is as long as its records
 * and scrolls from 640 pixels on; in a `held` card it scrolls from the height of the card's neighbour on. On a phone
 * nothing scrolls inside a card, so give it the newest records and a link to the rest.
 */
export function ScrollRegion({ label, children }: ScrollRegionProps) {
  return <div className="ds-scroll" role="region" aria-label={label} tabIndex={0}>{children}</div>
}
