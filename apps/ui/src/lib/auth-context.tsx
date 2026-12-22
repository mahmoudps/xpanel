import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { applyAccountFeatures, watchAccountFeatures } from './account-features.ts'
import { ApiError, apiGet, apiPost, apiPut, onListenerMismatch, onUnauthorizedSession, setCsrfToken } from './api-client.ts'
import { bootLocale, interfaceLocales, LOCALE_STORAGE_KEY, useI18n } from './i18n.tsx'
import type {
  AuthContextResponse,
  AuthMeResponse,
  AuthPrincipal,
  DensityMode,
  LocaleCode,
  LoginSuccessResponse,
  NavRole,
  RoutePageDef,
  Surface,
  ThemeMode,
} from './types.ts'
import { liveWsClient, type WsConnectionStatus } from './ws-client.ts'

const THEME_STORAGE_KEY = 'xpanel_ui_theme'
const DENSITY_STORAGE_KEY = 'xpanel_ui_density'

/** The panel this page was served for, from its shell: known before the server answers. */
const SHELL_SURFACE = ((surface?: string): Surface => (surface === 'xwhm' || surface === 'xmail' ? surface : 'xpanel'))(
  typeof document === 'undefined' ? undefined : document.documentElement.dataset.surface,
)

export const DEFAULT_AUTH_CONTEXT: AuthContextResponse = {
  surface: SHELL_SURFACE,
  entryPoint: SHELL_SURFACE,
  mfaMode: 'disabled',
  supportEmail: null,
  supportUrl: null,
  publicOrigin: null,
  defaultLocale: 'en',
  externalProviders: [],
  branding: {
    companyName: '',
    productName: '',
    footerText: '',
    hidePoweredBy: false,
    primaryColor: '',
    accentColor: '',
    defaultTheme: 'light',
    defaultDensity: 'comfortable',
    logoUrl: null,
    faviconUrl: null,
  },
  offlineMode: false,
  offlineMessage: null,
  handoffFailed: false,
}

function resolveInitialTheme(): ThemeMode {
  if (typeof window !== 'undefined') {
    const queryTheme = new URLSearchParams(window.location.search).get('theme')?.trim().toLowerCase()
    if (queryTheme === 'light' || queryTheme === 'dark') return queryTheme
    try {
      const saved = window.localStorage.getItem(THEME_STORAGE_KEY)?.trim().toLowerCase()
      if (saved === 'light' || saved === 'dark') return saved
    } catch {
      // Ignore storage errors.
    }
    if (window.matchMedia?.('(prefers-color-scheme: dark)').matches) return 'dark'
  }
  return 'light'
}

function resolveInitialDensity(): DensityMode {
  if (typeof window !== 'undefined') {
    try {
      const saved = window.localStorage.getItem(DENSITY_STORAGE_KEY)?.trim().toLowerCase()
      if (saved === 'comfortable' || saved === 'compact') return saved
    } catch {
      // Ignore storage errors.
    }
  }
  return 'comfortable'
}

// Single-flight bootstrap promise ensures at most 1 GET /api/auth/me per initial page load even under React StrictMode.
let initialBootstrapPromise: Promise<{
  context: AuthContextResponse
  me: AuthMeResponse | null
  offline: boolean
}> | null = null

async function loadInitialAuthState(): Promise<{
  context: AuthContextResponse
  me: AuthMeResponse | null
  offline: boolean
}> {
  if (!initialBootstrapPromise) {
    initialBootstrapPromise = (async () => {
      let context = DEFAULT_AUTH_CONTEXT
      try {
        context = await apiGet<AuthContextResponse>('/api/auth/context', { silentAuth: true })
      } catch (err) {
        if (err instanceof ApiError && err.status === 503) {
          return { context, me: null, offline: true }
        }
      }

      try {
        const me = await apiGet<AuthMeResponse>('/api/auth/me', { silentAuth: true })
        return { context, me, offline: false }
      } catch (err) {
        if (err instanceof ApiError && err.status === 503) {
          return { context, me: null, offline: true }
        }
        return { context, me: null, offline: false }
      }
    })()
  }
  return initialBootstrapPromise
}

/** Maintenance mode closes the panels for everyone but root, who signs in on xWHM to end it. */
export function closedForMaintenance(context: AuthContextResponse, me: AuthMeResponse | null): boolean {
  return context.offlineMode && (me ? me.principal.kind !== 'root' : context.surface !== 'xwhm')
}

export interface AuthStateValue {
  readonly loading: boolean
  readonly offline: boolean
  readonly context: AuthContextResponse
  readonly surface: Surface
  readonly authenticated: boolean
  readonly principal: AuthPrincipal | null
  readonly mailbox: string | null
  readonly me: AuthMeResponse | null
  readonly sessionExpiredNotice: boolean
  readonly listenerMismatchMessage: string | null
  readonly theme: ThemeMode
  readonly density: DensityMode
  readonly wsStatus: WsConnectionStatus
  readonly setTheme: (next: ThemeMode) => void
  readonly setDensity: (next: DensityMode) => void
  readonly setLanguage: (next: LocaleCode) => void
  readonly applyLoginSuccess: (res: LoginSuccessResponse) => Promise<void>
  readonly refreshSession: () => Promise<void>
  readonly refreshContext: () => Promise<void>
  readonly logout: () => Promise<void>
  readonly clearNotices: () => void
  readonly canAccessPage: (page: RoutePageDef) => boolean
  readonly canAccessRoles: (roles: readonly NavRole[]) => boolean
}

const AuthContext = createContext<AuthStateValue | null>(null)

export function AuthProvider({ children }: { readonly children: ReactNode }) {
  const { locale, setLocale, setOfferedLocales } = useI18n()
  const [loading, setLoading] = useState(true)
  const [unreachable, setUnreachable] = useState(false)
  const [context, setContext] = useState<AuthContextResponse>(DEFAULT_AUTH_CONTEXT)
  const [me, setMe] = useState<AuthMeResponse | null>(null)
  const [sessionExpiredNotice, setSessionExpiredNotice] = useState(false)
  const [listenerMismatchMessage, setListenerMismatchMessage] = useState<string | null>(null)
  const [theme, setThemeState] = useState<ThemeMode>(() => resolveInitialTheme())
  const [density, setDensityState] = useState<DensityMode>(() => resolveInitialDensity())
  const [wsStatus, setWsStatus] = useState<WsConnectionStatus>('offline')
  const themeRef = useRef(theme)
  const densityRef = useRef(density)
  themeRef.current = theme
  densityRef.current = density

  const surface: Surface = me?.surface ?? me?.entryPoint ?? context.surface ?? context.entryPoint ?? 'xpanel'

  useEffect(() => {
    document.documentElement.dataset.surface = surface
  }, [surface])

  useEffect(() => {
    document.documentElement.dataset.theme = theme
  }, [theme])

  useEffect(() => {
    document.documentElement.dataset.density = density
  }, [density])

  useEffect(() => {
    if (context.branding.faviconUrl) {
      document.querySelector('link[rel="icon"]')?.setAttribute('href', context.branding.faviconUrl)
    }
  }, [context.branding.faviconUrl])

  useEffect(() => {
    const unsubUnauth = onUnauthorizedSession(() => {
      setMe(null)
      setCsrfToken(null)
      setSessionExpiredNotice(true)
      liveWsClient.disconnect()
    })
    const unsubMismatch = onListenerMismatch((msg) => {
      setListenerMismatchMessage(msg)
    })
    const unsubWsStatus = liveWsClient.subscribeStatus(setWsStatus)
    return () => {
      unsubUnauth()
      unsubMismatch()
      unsubWsStatus()
    }
  }, [])

  const applyPreferencesFromBoot = useCallback((ctx: AuthContextResponse, userMe: AuthMeResponse | null) => {
    const params = typeof window !== 'undefined' ? new URLSearchParams(window.location.search) : null
    const queryTheme = params?.get('theme')?.toLowerCase()
    const hasQueryTheme = queryTheme === 'light' || queryTheme === 'dark'

    // Only the locales the server's language policy offers are shown or kept.
    const offered = interfaceLocales(ctx.offeredLocales)
    setOfferedLocales(offered)
    let browserLang: string | null = null
    try {
      browserLang = window.localStorage.getItem(LOCALE_STORAGE_KEY)
    } catch {
      browserLang = null
    }
    const chosen = bootLocale({
      query: params?.get('lang'),
      account: userMe?.adminPreferences?.language ?? userMe?.personalPreferences?.locale,
      browser: browserLang,
      defaultLocale: ctx.defaultLocale,
      offered,
    })
    setLocale(chosen.locale, chosen.source === 'account')

    if (!hasQueryTheme) {
      const serverTheme = userMe?.adminPreferences?.theme
      if (serverTheme === 'light' || serverTheme === 'dark') {
        setThemeState(serverTheme)
      } else if (ctx.branding.defaultTheme === 'light' || ctx.branding.defaultTheme === 'dark') {
        let hasSavedTheme = false
        try {
          const saved = window.localStorage.getItem(THEME_STORAGE_KEY)
          hasSavedTheme = saved === 'light' || saved === 'dark'
        } catch {
          hasSavedTheme = false
        }
        if (!hasSavedTheme) setThemeState(ctx.branding.defaultTheme)
      }
    }

    const serverDensity = userMe?.adminPreferences?.density
    if (serverDensity === 'comfortable' || serverDensity === 'compact') {
      setDensityState(serverDensity)
    } else if (ctx.branding.defaultDensity === 'comfortable' || ctx.branding.defaultDensity === 'compact') {
      let hasSavedDensity = false
      try {
        const saved = window.localStorage.getItem(DENSITY_STORAGE_KEY)
        hasSavedDensity = saved === 'comfortable' || saved === 'compact'
      } catch {
        hasSavedDensity = false
      }
      if (!hasSavedDensity) setDensityState(ctx.branding.defaultDensity)
    }
  }, [setLocale, setOfferedLocales])

  useEffect(() => {
    let active = true
    void loadInitialAuthState().then(({ context: ctx, me: userMe, offline: isOffline }) => {
      if (!active) return
      setContext(ctx)
      setUnreachable(isOffline)
      setMe(userMe)
      if (userMe?.csrfToken) {
        setCsrfToken(userMe.csrfToken)
      }
      applyPreferencesFromBoot(ctx, userMe)
      setLoading(false)
    })
    return () => {
      active = false
    }
  }, [applyPreferencesFromBoot])

  const persistRemotePreferences = useCallback(async (
    nextLang: LocaleCode,
    nextTheme: ThemeMode,
    nextDensity: DensityMode,
  ) => {
    if (!me) return
    try {
      if (surface === 'xwhm') {
        const current = await apiGet<{ revision: string }>('/api/admin/preferences', { silentAuth: true })
        await apiPut('/api/admin/preferences', {
          language: nextLang,
          theme: nextTheme,
          density: nextDensity,
          expectedRevision: current.revision,
        }, { silentAuth: true })
      } else if (surface === 'xpanel') {
        const current = await apiGet<{
          revision: string
          noticePosition: string
          notifications: { disk: boolean; bandwidth: boolean; announcements: boolean }
          onboardingDismissed: boolean
          timeZone?: string | null
        }>('/api/auth/personal-preferences', { silentAuth: true })
        await apiPut('/api/auth/personal-preferences', {
          locale: nextLang,
          noticePosition: current.noticePosition,
          notifications: current.notifications,
          onboardingDismissed: current.onboardingDismissed,
          ...(current.timeZone !== undefined ? { timeZone: current.timeZone } : {}),
          expectedRevision: current.revision,
        }, { silentAuth: true })
      } else if (surface === 'xmail') {
        const current = await apiGet<{
          revision: string
          preferences: {
            density: DensityMode
            messagesPerPage: number
            replyIdentityId: string | null
            dateFormat: string
          } | null
        }>('/api/webmail/preferences', { silentAuth: true })
        await apiPut('/api/webmail/preferences', {
          density: nextDensity,
          messagesPerPage: current.preferences?.messagesPerPage ?? 25,
          replyIdentityId: current.preferences?.replyIdentityId ?? null,
          dateFormat: current.preferences?.dateFormat ?? 'local',
          expectedRevision: current.revision,
        }, { silentAuth: true })
      }
    } catch {
      // Preference persistence errors do not break local display state.
    }
  }, [me, surface])

  const setTheme = useCallback((next: ThemeMode) => {
    setThemeState(next)
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, next)
    } catch {
      // Ignore storage errors.
    }
    void persistRemotePreferences(locale, next, densityRef.current)
  }, [locale, persistRemotePreferences])

  const setDensity = useCallback((next: DensityMode) => {
    setDensityState(next)
    try {
      window.localStorage.setItem(DENSITY_STORAGE_KEY, next)
    } catch {
      // Ignore storage errors.
    }
    void persistRemotePreferences(locale, themeRef.current, next)
  }, [locale, persistRemotePreferences])

  const setLanguage = useCallback((next: LocaleCode) => {
    setLocale(next, true)
    void persistRemotePreferences(next, themeRef.current, densityRef.current)
  }, [persistRemotePreferences, setLocale])

  useEffect(() => {
    if (!me || me.passwordChangeRequired) return
    if (surface !== 'xpanel' || !me.principal.accountId || me.mailbox || me.mfaEnrollmentRequired) {
      liveWsClient.reset(me.eventSeq)
      return
    }
    // Install the session listener in the same turn as opening the socket.
    const controller = new AbortController()
    const stop = watchAccountFeatures(me.principal.accountId, liveWsClient, async () => {
      const next = await apiGet<AuthMeResponse>('/api/auth/me', { signal: controller.signal })
      if (!controller.signal.aborted) setMe(current => current === me ? applyAccountFeatures(me, next) : current)
    })
    liveWsClient.reset(me.eventSeq)
    return () => {
      controller.abort()
      stop()
    }
  }, [me, surface])

  const refreshSession = useCallback(async () => {
    const nextMe = await apiGet<AuthMeResponse>('/api/auth/me', { silentAuth: true })
    setMe(nextMe)
    if (nextMe.csrfToken) setCsrfToken(nextMe.csrfToken)
    setSessionExpiredNotice(false)
  }, [])

  const refreshContext = useCallback(async () => {
    try {
      const ctx = await apiGet<AuthContextResponse>('/api/auth/context', { silentAuth: true })
      setContext(ctx)
      setUnreachable(false)
    } catch (err) {
      if (err instanceof ApiError && err.status === 503) {
        setUnreachable(true)
      }
    }
  }, [])

  const applyLoginSuccess = useCallback(async (res: LoginSuccessResponse) => {
    setCsrfToken(res.csrfToken)
    setSessionExpiredNotice(false)
    setListenerMismatchMessage(null)
    try {
      await refreshSession()
    } catch {
      setMe({
        entryPoint: res.entryPoint ?? context.entryPoint,
        surface: res.entryPoint ?? context.surface,
        home: res.home,
        principal: res.principal,
        mailbox: res.mailbox,
        totpEnabled: res.totpEnabled ?? false,
        mfaMode: res.mfaMode,
        passwordChangeRequired: res.passwordChangeRequired,
        mfaEnrollmentRequired: res.mfaEnrollmentRequired,
        csrfToken: res.csrfToken,
      })
    }
  }, [context.entryPoint, context.surface, refreshSession])

  const logout = useCallback(async () => {
    try {
      try {
        await apiPost('/api/auth/logout', {})
      } catch (err) {
        // A sign-in in another tab replaced the session this page knew: read its token once.
        if (!(err instanceof ApiError) || err.status !== 403) throw err
        await apiGet('/api/auth/me')
        await apiPost('/api/auth/logout', {})
      }
    } catch {
      // Clear local session state even if server session already ended.
    } finally {
      liveWsClient.disconnect()
      setCsrfToken(null)
      setMe(null)
    }
  }, [])

  const clearNotices = useCallback(() => {
    setSessionExpiredNotice(false)
    setListenerMismatchMessage(null)
  }, [])

  const canAccessRoles = useCallback((roles: readonly NavRole[]): boolean => {
    if (!me) return false
    const kind = me.principal.kind
    if (kind === 'team') return roles.includes('team')
    if (kind === 'user') return roles.includes('owner')
    if (kind === 'root') {
      return roles.some(role => role === 'root' || role === 'reseller' || role.startsWith('reseller:'))
    }
    if (kind === 'reseller') {
      const acl = me.principal.resellerAcl ?? []
      return roles.some(role => {
        if (role === 'reseller') return true
        if (role.startsWith('reseller:')) {
          const requiredAcl = role.slice('reseller:'.length)
          return acl.includes(requiredAcl)
        }
        return false
      })
    }
    return false
  }, [me])

  const canAccessPage = useCallback((page: RoutePageDef): boolean =>
    canAccessRoles(page.roles) && !me?.disabledPages?.includes(page.id), [canAccessRoles, me])

  const offline = unreachable || closedForMaintenance(context, me)
  const value = useMemo<AuthStateValue>(() => ({
    loading,
    offline,
    context,
    surface,
    authenticated: me !== null,
    principal: me?.principal ?? null,
    mailbox: me?.mailbox ?? null,
    me,
    sessionExpiredNotice,
    listenerMismatchMessage,
    theme,
    density,
    wsStatus,
    setTheme,
    setDensity,
    setLanguage,
    applyLoginSuccess,
    refreshSession,
    refreshContext,
    logout,
    clearNotices,
    canAccessPage,
    canAccessRoles,
  }), [
    loading,
    offline,
    context,
    surface,
    me,
    sessionExpiredNotice,
    listenerMismatchMessage,
    theme,
    density,
    wsStatus,
    setTheme,
    setDensity,
    setLanguage,
    applyLoginSuccess,
    refreshSession,
    refreshContext,
    logout,
    clearNotices,
    canAccessPage,
    canAccessRoles,
  ])

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>
}

export function useAuth(): AuthStateValue {
  const ctx = useContext(AuthContext)
  if (!ctx) {
    throw new Error('useAuth must be used within an AuthProvider')
  }
  return ctx
}
