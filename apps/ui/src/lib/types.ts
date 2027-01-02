export type Surface = 'xpanel' | 'xwhm' | 'xmail'

export type ThemeMode = 'light' | 'dark'

export type DensityMode = 'comfortable' | 'compact'

export type LocaleCode = 'en' | 'ar'

export type PrincipalKind = 'root' | 'reseller' | 'user' | 'team'

export type NavRole = 'owner' | 'root' | 'reseller' | `reseller:${string}`

export type PageTemplate =
  | 'custom'
  | 'list'
  | 'settings'
  | 'wizard'
  | 'log'
  | 'matrix'
  | 'dashboard'
  | 'editor'

export type CapabilityState = 'verified' | 'host-gated' | 'unavailable'

export interface OfferedLocale {
  readonly tag: string
  readonly name: string
  readonly nativeName: string
  readonly dir: 'ltr' | 'rtl'
  readonly script: string
}

export interface ExternalAuthProvider {
  readonly id: string
  readonly label: string
}

export interface BrandingConfig {
  readonly companyName: string
  readonly productName: string
  readonly footerText: string
  readonly defaultTheme: ThemeMode
  readonly defaultDensity: DensityMode
  readonly logoUrl: string | null
  readonly faviconUrl: string | null
}

export interface AuthContextResponse {
  readonly surface: Surface
  readonly entryPoint: Surface
  readonly mfaMode: 'disabled' | 'optional' | 'enforced' | string
  readonly supportEmail: string | null
  readonly supportUrl?: string | null
  readonly publicOrigin: string | null
  readonly defaultLocale?: string
  readonly offeredLocales?: readonly OfferedLocale[]
  readonly externalProviders: readonly ExternalAuthProvider[]
  /** Whether the panel is open under a name that passkeys can belong to. */
  readonly passkeys?: boolean
  readonly branding: BrandingConfig
  readonly offlineMode: boolean
  readonly offlineMessage: string | null
  readonly handoffFailed: boolean
}

export interface AuthPrincipal {
  readonly kind: PrincipalKind
  readonly id: string
  readonly username: string
  readonly accountId?: string
  readonly login?: string
  readonly roles?: readonly string[]
  readonly resellerAcl?: readonly string[]
}

export interface PersonalPreferencesData {
  readonly locale: string | null
  readonly notifications: { readonly announcements: boolean }
  readonly timeZone?: string | null
  readonly revision?: string
}

export interface AdminPreferencesData {
  readonly language: LocaleCode
  readonly theme: ThemeMode
  readonly density: DensityMode
  readonly revision?: string
}

export type MissingService = 'mail' | 'ftp' | 'dns'

export interface AuthMeResponse {
  readonly disabledPages?: readonly string[]
  readonly disabledFeatures?: readonly string[] | null
  /** The services this server was installed without. */
  readonly missingServices?: readonly MissingService[]
  readonly entryPoint?: Surface
  readonly surface?: Surface
  readonly home?: string
  readonly principal: AuthPrincipal
  readonly mailbox?: string
  readonly totpEnabled: boolean
  readonly mfaMode: string
  readonly passwordChangeRequired: boolean
  readonly mfaEnrollmentRequired: boolean
  readonly csrfToken: string | null
  /** The last live event before this answer; the page's event stream starts after it. */
  readonly eventSeq?: number
  readonly impersonation?: {
    readonly target: string
    readonly issuer: string
    readonly teamMemberId?: string
    /** The page of the other panel this session was opened from; null for a support link. */
    readonly returnUrl?: string | null
  } | null
  /** xPanel: the address of xMail; null on a server without one. */
  readonly webmailUrl?: string | null
  readonly personalPreferences?: PersonalPreferencesData | null
  readonly adminPreferences?: AdminPreferencesData | null
  readonly qualificationMode?: boolean
  /** The installed release; null on a server that runs a build outside an installation. */
  readonly release?: string | null
  readonly opsAssistant?: boolean
  /** xWHM: the registered applications this administrator may open. */
  readonly applications?: readonly { readonly name: string; readonly label: string; readonly url: string }[]
  readonly activeGeneration?: { readonly id: string; readonly activatedAt: string | null } | string | null
}

export interface LoginSuccessResponse {
  readonly principal: AuthPrincipal
  readonly mailbox?: string
  readonly entryPoint?: Surface
  readonly home?: string
  readonly session: {
    readonly id: string
    readonly expiresAt: string
    readonly mfaVerified: boolean
  }
  readonly csrfToken: string
  readonly totpEnabled?: boolean
  readonly mfaMode: string
  readonly passwordChangeRequired: boolean
  readonly mfaEnrollmentRequired: boolean
}

export interface RoutePageDef {
  readonly id: string
  readonly name: string
  readonly route: string
  readonly template: PageTemplate
  readonly primaryAction: string | null
  readonly roles: readonly NavRole[]
  readonly disposition?: CapabilityState
  readonly aliases?: readonly string[]
  readonly summaryKey: string
}

export interface RouteSectionDef {
  readonly id: string
  readonly name: string
  readonly icon: string
  readonly pages: readonly RoutePageDef[]
}

export interface SurfaceRouteManifest {
  readonly surface: Surface
  readonly sections: readonly RouteSectionDef[]
}
