import type { RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export interface DomainItem {
  readonly id: string
  readonly name: string
  readonly kind?: string
  readonly suspended?: boolean
}

export interface ServiceUserItem {
  readonly id: string
  readonly accountId: string
  readonly login: string
  readonly services: {
    readonly email: boolean
    readonly ftp: boolean
    readonly webdisk: boolean
  }
  readonly mailboxQuotaMb: number | 'unlimited'
  readonly ftpDir: string
  readonly webdiskReadOnly?: boolean
}

export interface DnsRecordItem {
  readonly id: string
  readonly zone: string
  readonly name: string
  readonly type: string
  readonly ttl: number
  readonly content: string
  readonly priority: number | null
}

export interface DnsZoneItem {
  readonly id: string
  readonly name: string
  readonly accountId: string | null
  readonly serial: number
  readonly records: readonly DnsRecordItem[]
  readonly revision?: string
}
