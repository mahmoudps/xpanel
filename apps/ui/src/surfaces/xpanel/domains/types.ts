import type { PhpVersionChoice } from '../../../lib/php-versions.ts'
import type { RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export type DomainKind = 'primary' | 'addon' | 'alias' | 'subdomain'
export type SiteType = 'php' | 'static' | 'proxy' | 'node' | 'python'
export type PhpHandler = 'fpm' | 'cgi' | 'suphp' | 'lsphp'
export type FpmMode = 'ondemand' | 'dynamic' | 'static'
export type LimitValue = number | 'unlimited'

export interface SiteDenyRule {
  readonly name: string
  readonly directory: string
  readonly extensions: readonly string[]
}

export interface SiteTraffic {
  readonly siteConnections: number | null
  readonly ipConnections: number | null
  readonly rateKbPerConnection: number | null
}

export interface SiteExpiryReminder {
  readonly address: string
  readonly days: number
}

export interface SiteOptions {
  readonly runDirectory?: string
  readonly isolated?: true
  readonly visitorLogOff?: true
  readonly denyRules?: readonly SiteDenyRule[]
  readonly traffic?: SiteTraffic
  readonly stoppedMessage?: string
  readonly stoppedByOwner?: true
  readonly expiryReminder?: SiteExpiryReminder
  readonly category?: string
}

export interface ProxyHeaderEntry {
  readonly name: string
  readonly value: string
}

export interface ProxyOptions {
  readonly websocket: boolean
  readonly hostHeader: 'client' | 'upstream'
  readonly headers: readonly ProxyHeaderEntry[]
}

export interface PhpSettings {
  readonly version: string
  readonly handler: PhpHandler
  readonly fpm: {
    readonly mode: FpmMode
    readonly maxChildren: number
    readonly startServers: number
    readonly minSpareServers: number
    readonly maxSpareServers: number
    readonly maxRequests: number
    readonly processIdleTimeoutSec: number
  }
  readonly ini: Readonly<Record<string, string>>
}

export interface DomainItem {
  readonly id: string
  readonly accountId: string
  readonly name: string
  readonly kind: DomainKind
  readonly parentId: string | null
  readonly docRoot: string
  readonly siteType: SiteType
  readonly upstream: string | null
  readonly redirect: { readonly to: string; readonly code: 301 | 302; readonly keepPath: boolean } | null
  readonly php: PhpSettings
  readonly wildcard: boolean
  readonly certificateId: string | null
  readonly suspended: boolean
  readonly expiresAt: string | null
  readonly pathQuotaMb: LimitValue
  readonly forceHttps?: boolean
  readonly proxy?: ProxyOptions
  readonly site?: SiteOptions
}

export interface DomainRemovalCheck {
  readonly domainId: string
  readonly childCount: number
  readonly serviceUserCount: number
  readonly canRemove: boolean
}

export interface DomainWorkspaceResponse {
  readonly context: {
    readonly accountId: string
    readonly home: string
  }
  readonly revision: string
  readonly domains: readonly DomainItem[]
  readonly phpVersions?: readonly PhpVersionChoice[]
  readonly limits: {
    readonly addonDomains: LimitValue
    readonly aliasDomains: LimitValue
    readonly subdomains: LimitValue
  }
  readonly removals: readonly DomainRemovalCheck[]
}

export interface DomainCertificateView {
  readonly domainId: string
  readonly domainName: string
  readonly forceHttps: boolean
  readonly covered: boolean
  readonly certificate: {
    readonly id: string
    readonly source: string
    readonly issuer: string | null
    readonly names: readonly string[]
    readonly notBefore: string
    readonly notAfter: string
  } | null
}

export interface DomainCustomConfig {
  readonly domainId: string
  readonly accountId: string
  readonly domainName: string
  readonly nginxInclude: string
  readonly apacheInclude: string
  readonly userIni: Readonly<Record<string, string>>
  readonly customHeaders: Readonly<Record<string, string>>
  readonly cacheBypassPaths: readonly string[]
  readonly updatedAt: string
  readonly updatedBy: string
}

export interface SiteSettingsResponse {
  readonly quota: {
    readonly state: 'ready' | 'unsupported' | 'unavailable'
    readonly reason?: 'filesystem' | 'mount_option' | 'tool'
    readonly limitMb?: number | null
    readonly usedBytes?: number | null
  }
  readonly customConfigView?: DomainCustomConfig
}

export type StagingState = 'ready' | 'incomplete' | 'unknown'

export interface StagingRecord {
  readonly domainId: string
  readonly domain: string
  readonly state: StagingState
  readonly files: number
  readonly createdAt: string
  readonly createdBy: string
  readonly promotedAt: string | null
}

export interface StagingWorkspaceResponse {
  readonly context: {
    readonly accountId: string
    readonly username: string
  }
  readonly domains: readonly {
    readonly id: string
    readonly name: string
    readonly kind: DomainKind
  }[]
  readonly records: readonly StagingRecord[]
  readonly revision: string
  readonly capabilities: {
    readonly agent: boolean
  }
}

export interface StagingReviewRow {
  readonly path: string
  readonly change: 'add' | 'change' | 'remove'
  readonly bytes: number
}

export interface StagingReviewResponse {
  readonly live: {
    readonly path: string
    readonly files: number
    readonly bytes: number
    readonly links: number
  }
  readonly staging: {
    readonly exists: boolean
    readonly path: string
    readonly files: number
    readonly bytes: number
    readonly links: number
  }
  readonly revision: string
  readonly rows: readonly StagingReviewRow[]
}

export interface RedirectRuleEntry {
  readonly status: 301 | 302
  readonly path: string
  readonly target: string
}

export interface WebDirectiveRedirectsResponse {
  readonly feature: 'redirects'
  readonly context: {
    readonly accountId: string
    readonly domainId: string
    readonly domainName: string
    readonly path: string
    readonly engine: string
  }
  readonly document: {
    readonly exists: boolean
    readonly revision: string
    readonly sizeBytes: number
    readonly unmanagedLines: number
  }
  readonly managed: boolean
  readonly model: {
    readonly entries: readonly RedirectRuleEntry[]
  }
  readonly conflict: { readonly code: string; readonly line: number } | null
  readonly capabilities: {
    readonly canSave: boolean
    readonly reason: string | null
  }
}

export interface ProxyRuleItem {
  readonly domainId: string | null
  readonly domain: string
  readonly path: string
  readonly target: string
  readonly websocket: boolean
  readonly hostHeader: 'client' | 'upstream'
  readonly headers: readonly ProxyHeaderEntry[]
  readonly refusal: string | null
}

export interface ProxyRulesResponse {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly limit: number
  readonly updatedAt: string | null
  readonly runtimePorts: readonly number[]
  readonly domains: readonly {
    readonly id: string
    readonly name: string
    readonly kind: DomainKind
    readonly siteType: SiteType
    readonly blocked: string | null
  }[]
  readonly rules: readonly ProxyRuleItem[]
}

export interface ProxyProjectRule {
  readonly id: string
  readonly path: string
  readonly target: string
  readonly websocket: boolean
  readonly hostHeader: 'client' | 'upstream'
  readonly headers: readonly ProxyHeaderEntry[]
}

export interface ProxyProjectItem {
  readonly id: string
  readonly accountId: string
  readonly name: string
  readonly domains: readonly string[]
  readonly note: string
  readonly ssl: { readonly enabled: boolean; readonly certificateId: string | null }
  readonly cache: boolean
  readonly gzip: boolean
  readonly rules: readonly ProxyProjectRule[]
  readonly createdAt: string
  readonly updatedAt: string
}

export interface ProxyProjectsResponse {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly limit: number
  readonly updatedAt: string | null
  readonly runtimePorts: readonly number[]
  readonly projects: readonly ProxyProjectItem[]
}

export type DnsRecordType =
  | 'A'
  | 'AAAA'
  | 'CNAME'
  | 'MX'
  | 'TXT'
  | 'NS'
  | 'SRV'
  | 'CAA'
  | 'PTR'
  | 'DS'
  | 'TLSA'
  | 'SSHFP'
  | 'NAPTR'

/** The longest TTL the server takes: one week. */
export const TTL_MAX = 604_800

export const RECORD_TYPES: readonly DnsRecordType[] = [
  'A',
  'AAAA',
  'CNAME',
  'MX',
  'TXT',
  'SRV',
  'CAA',
  'NS',
  'PTR',
  'DS',
  'TLSA',
  'SSHFP',
  'NAPTR',
]
/** An example value of each type, in the form the server reads it. */
export const VALUE_EXAMPLE: Readonly<Record<DnsRecordType, string>> = {
  A: '203.0.113.10',
  AAAA: '2001:db8::10',
  CNAME: 'target.example.com',
  MX: 'mail.example.com',
  TXT: 'v=spf1 a mx ~all',
  SRV: '0 5060 sip.example.com',
  CAA: '0 issue "letsencrypt.org"',
  NS: 'ns1.example.com',
  PTR: 'host.example.com',
  DS: '12345 13 2 49FD46E6C4B45C55D4AC69CBD3CD34AC1AFE51DE',
  TLSA: '3 1 1 0D6FCE13243AA7A3F2A6C0E1B1D0B8E8F2A3C4D5',
  SSHFP: '4 2 9D5E1B2C3A4F5E6D7C8B9A0F1E2D3C4B5A6F7E8D',
  NAPTR: '100 10 "S" "SIP+D2U" "" _sip._udp.example.com.',
}

export interface DnsRecordItem {
  readonly id: string
  readonly zone: string
  readonly name: string
  readonly type: DnsRecordType
  readonly ttl: number
  readonly content: string
  readonly priority: number | null
}

export interface DnsZoneItem {
  readonly id: string
  readonly accountId: string | null
  readonly name: string
  readonly serial: number
  readonly records: readonly DnsRecordItem[]
  readonly revision: string
}

export interface DynamicDnsEntry {
  readonly id: string
  readonly hostname: string
  readonly zone: string
  readonly type: 'A' | 'AAAA'
  readonly description: string
  readonly createdAt: string
  readonly updatedAt: string
  readonly lastChangedAt: string | null
  readonly pending: boolean
}

export interface DynamicDnsResponse {
  readonly context: { readonly accountId: string }
  readonly revision: string
  readonly entries: readonly DynamicDnsEntry[]
  readonly zones: readonly { readonly name: string }[]
  readonly limit: number
  readonly issued?: { readonly id: string; readonly secret: string }
}

export interface CloudflareDomainItem {
  readonly domain: string
  readonly linked: boolean
  readonly zoneId: string | null
}

export interface CloudflareComparedRecord {
  readonly name: string
  readonly type: string
  readonly local: readonly string[]
  readonly cloudflare: readonly string[]
  readonly proxied: boolean | null
  readonly state: 'match' | 'differs' | 'missing_at_cloudflare' | 'only_at_cloudflare'
}

export interface CloudflareZoneDetail {
  readonly domain: string
  readonly zoneId: string
  readonly status: string
  readonly paused: boolean
  readonly nameServers: readonly string[]
  readonly sslMode: string
  readonly localZone: boolean
  readonly records: readonly CloudflareComparedRecord[]
  readonly truncated: boolean
  readonly observedAt: string
}

export type SitePublisherTemplateId = 'coming-soon' | 'maintenance' | 'business-card'

export interface SitePublisherView {
  readonly context: {
    readonly accountId: string
    readonly domainId: string
    readonly domainName: string
    readonly path: string
  }
  readonly revision: string
  readonly files: readonly {
    readonly name: string
    readonly exists: boolean
    readonly hash: string | null
    readonly sizeBytes: number
  }[]
  readonly recovery: {
    readonly status: 'none' | 'prepared' | 'published' | 'restored'
    readonly createdAt: string | null
  }
  readonly capabilities: {
    readonly canPublish: boolean
    readonly canRollback: boolean
  }
  readonly application: {
    readonly status: 'read' | 'published' | 'rolled_back'
    readonly nativeQualified: false
  }
}
