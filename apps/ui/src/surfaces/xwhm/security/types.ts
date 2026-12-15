import type { RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export interface SecurityCheckItem {
  readonly id: string
  readonly title: string
  readonly category: 'ssh' | 'firewall' | 'waf' | 'flood' | 'access' | 'isolation' | 'antivirus' | 'config'
  readonly status: 'ok' | 'warn' | 'bad' | 'info'
  readonly summary: string
  readonly observed?: string | null
  readonly route?: string
}
