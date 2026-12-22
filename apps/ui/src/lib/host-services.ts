import type { StatusTone } from '../components/StatusBadge.tsx'

/** A service as every page reads it from the one host reader. */
export interface HostServiceRow {
  readonly id: string
  readonly label: string
  /** The systemd unit, or the pattern systemctl reads when one PHP version runs several. */
  readonly unit: string | null
  /** `active`, `inactive`, `failed`, `unused` (a PHP version no site uses), `not-installed` or `unchecked`. */
  readonly state: string
  readonly fpm?: {
    readonly version: string
    readonly masters: number
    readonly running: number
    readonly failed: number
  }
}

export function hostServiceTone(state: string): StatusTone {
  if (state === 'active') return 'ok'
  if (state === 'failed') return 'bad'
  if (state === 'inactive') return 'warn'
  return 'neutral'
}

/** The services that should run here. One that is not installed or that no site uses is not expected to. */
export function expectedServices(rows: readonly HostServiceRow[]): readonly HostServiceRow[] {
  return rows.filter(row => ['active', 'inactive', 'failed'].includes(row.state))
}
