import { Activity, ArchiveRestore, BarChart3, Boxes, CalendarDays, ChevronDown, Code, Database, FolderOpen, Globe, HardDrive, Inbox, Languages, LayoutDashboard, ListFilter, LogOut, Mail, Menu, Moon, PanelLeftClose, PanelLeftOpen, Search, Server, ServerCog, ShieldCheck, SlidersHorizontal, Sun, UserCog, Users, Wrench, X } from 'lucide-react'
import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation, useNavigate } from 'react-router'
import { useAuth } from '../lib/auth-context.tsx'
import { passwordSettingsRoute } from '../lib/password-settings.ts'
import { useI18n } from '../lib/i18n.tsx'
import type { RouteSectionDef } from '../lib/types.ts'
import { getDefaultHomeRoute, getSurfaceManifest } from '../surfaces/manifests.ts'
import { HeaderAlerts } from '../surfaces/alerting/HeaderAlerts.tsx'
import { ActionMenu } from './ActionMenu.tsx'
import { Bdi, IsolatedText } from './Bdi.tsx'
import { Button } from './Button.tsx'
import { CommandPalette } from './CommandPalette.tsx'
import { surfaceIcon, useSurfaceName } from './surface-brand.ts'
import { NavigationDrawer, useNavigationDrawer } from './NavigationDrawer.tsx'

const SECTION_ICONS: Readonly<Record<string, ReactNode>> = {
  LayoutDashboard: <LayoutDashboard className="size-4 shrink-0" aria-hidden="true" />,
  Mail: <Mail className="size-4 shrink-0" aria-hidden="true" />,
  FolderOpen: <FolderOpen className="size-4 shrink-0" aria-hidden="true" />,
  Database: <Database className="size-4 shrink-0" aria-hidden="true" />,
  Globe: <Globe className="size-4 shrink-0" aria-hidden="true" />,
  BarChart3: <BarChart3 className="size-4 shrink-0" aria-hidden="true" />,
  ShieldCheck: <ShieldCheck className="size-4 shrink-0" aria-hidden="true" />,
  Code: <Code className="size-4 shrink-0" aria-hidden="true" />,
  Wrench: <Wrench className="size-4 shrink-0" aria-hidden="true" />,
  UserCog: <UserCog className="size-4 shrink-0" aria-hidden="true" />,
  Users: <Users className="size-4 shrink-0" aria-hidden="true" />,
  Boxes: <Boxes className="size-4 shrink-0" aria-hidden="true" />,
  ServerCog: <ServerCog className="size-4 shrink-0" aria-hidden="true" />,
  ArchiveRestore: <ArchiveRestore className="size-4 shrink-0" aria-hidden="true" />,
  Activity: <Activity className="size-4 shrink-0" aria-hidden="true" />,
  Server: <Server className="size-4 shrink-0" aria-hidden="true" />,
  SlidersHorizontal: <SlidersHorizontal className="size-4 shrink-0" aria-hidden="true" />,
  Inbox: <Inbox className="size-4 shrink-0" aria-hidden="true" />,
  CalendarDays: <CalendarDays className="size-4 shrink-0" aria-hidden="true" />,
  ListFilter: <ListFilter className="size-4 shrink-0" aria-hidden="true" />,
  HardDrive: <HardDrive className="size-4 shrink-0" aria-hidden="true" />,
}

export interface AppShellProps {
  readonly children: ReactNode
  // Offered by the theme seam: switches to the tools interface from the account menu.
  readonly onUseToolsInterface?: () => void
}

export function AppShell({ children, onUseToolsInterface }: AppShellProps) {
  const { pathname } = useLocation()
  const navigate = useNavigate()
  const { locale, offeredLocales, t, tPage, tSection } = useI18n()
  const {
    surface,
    context,
    principal,
    mailbox,
    me,
    theme,
    density,
    wsStatus,
    setTheme,
    setDensity,
    setLanguage,
    logout,
    canAccessPage,
  } = useAuth()

  const [railCollapsed, setCollapsed] = useState(false)
  const { open: mobileOpen, setOpen: setMobileOpen, mobile, trigger } = useNavigationDrawer()
  const collapsed = railCollapsed && !mobile
  const nextLanguage = locale === 'en' ? 'ar' : 'en'
  const language = offeredLocales.find(item => item.tag === nextLanguage)
  const switchTheme = () => setTheme(theme === 'dark' ? 'light' : 'dark')
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [signingOut, setSigningOut] = useState(false)
  const navigation = useRef<HTMLElement>(null)
  const requestedGroup = useRef<string | null>(null)

  const manifest = useMemo(() => getSurfaceManifest(surface), [surface])

  const authorizedSections = useMemo<RouteSectionDef[]>(() => {
    return manifest.sections
      .map(section => ({
        ...section,
        pages: section.pages.filter(page => canAccessPage(page)),
      }))
      .filter(section => section.pages.length > 0)
  }, [manifest, canAccessPage])

  const canonicalPath = useMemo(() => {
    const alias = manifest.aliases.find(item => item.route === pathname)
    return alias ? alias.parentRoute : pathname
  }, [manifest, pathname])

  const passwordRoute = passwordSettingsRoute(surface, me)
  const surfaceName = useSurfaceName()
  const productTitle = context.branding.productName || surfaceName
  const Icon = surfaceIcon[surface]

  const homeRoute = getDefaultHomeRoute(surface)
  const accountDisplay = mailbox ?? principal?.login ?? principal?.username ?? ''
  const signOut = () => {
    if (signingOut) return
    setSigningOut(true)
    void logout().then(() => navigate('/login'))
  }

  useLayoutEffect(() => {
    const nav = navigation.current
    if (!nav || (mobile && !mobileOpen)) return
    if (!collapsed && requestedGroup.current) {
      const group = document.getElementById(requestedGroup.current)
      requestedGroup.current = null
      const link = group?.querySelector('a[aria-current]') ?? group?.querySelector('a')
      if (link instanceof HTMLElement) link.focus()
      return
    }
    // Reveal the current destination inside a long rail without moving the document.
    const item = nav.querySelector<HTMLElement>('[aria-current]')
    if (!item) return
    const bounds = nav.getBoundingClientRect()
    const current = item.getBoundingClientRect()
    if (current.top < bounds.top || current.bottom > bounds.bottom) {
      nav.scrollTop += current.top - bounds.top - (bounds.height - current.height) / 2
    }
  }, [canonicalPath, collapsed, mobile, mobileOpen, locale])

  const wsLabel =
    wsStatus === 'connected'
      ? t('shell.wsConnected')
      : wsStatus === 'reconnecting'
        ? t('shell.wsReconnecting')
        : t('shell.wsOffline')

  const wsDotClass =
    wsStatus === 'connected'
      ? 'bg-ok'
      : wsStatus === 'reconnecting'
        ? 'bg-warn'
        : 'bg-muted'

  return (
    <div
      className="ds-shell"
      data-surface={surface}
      data-sidebar-collapsed={collapsed ? 'true' : 'false'}
    >
      <a
        href="#main-content"
        className="sr-only focus:not-sr-only focus:fixed focus:inset-bs-3 focus:inset-s-3 focus:z-[200] ds-btn ds-btn--primary"
      >
        {t('common.skipToContent')}
      </a>

      <NavigationDrawer id="panel-navigation" className="ds-sidebar" open={mobileOpen} onOpenChange={setMobileOpen} trigger={trigger} backdrop="ds-sidebar-backdrop">
        <div className="h-[64px] shrink-0 flex items-center justify-between gap-2 px-4 border-b border-nav-line">
          <Link
            to={homeRoute}
            aria-label={productTitle}
            onClick={() => setMobileOpen(false)}
            className="flex items-center gap-2 min-w-0 min-h-11 text-[var(--nav-strong)] no-underline font-mono font-semibold text-[16px] focus-visible:outline-[var(--nav-focus)]"
          >
            {context.branding.logoUrl ? (
              <img src={context.branding.logoUrl} alt="" className="h-7 w-7 rounded-control object-contain shrink-0" />
            ) : (
              <span className="size-7 rounded-control bg-accent-fill text-on-accent inline-flex items-center justify-center text-[13px] font-bold shrink-0">
                <Icon className="size-4" aria-hidden="true" />
              </span>
            )}
            {!collapsed && <bdi className="line-clamp-2 wrap-anywhere">{productTitle}</bdi>}
          </Link>

          {mobile && (
            <button
              type="button"
              onClick={() => setMobileOpen(false)}
              aria-label={t('shell.closeMenu')}
              className="ds-nav-link shrink-0 justify-center cursor-pointer"
            >
              <X className="size-4" aria-hidden="true" />
            </button>
          )}
        </div>

        <nav ref={navigation} id="panel-sections" className={`min-h-0 flex-1 overflow-y-auto overscroll-contain p-3 ${collapsed ? 'space-y-2' : 'space-y-5'}`} aria-label={t('shell.primaryNav')}>
          {authorizedSections.map((section) => {
            const sectionLabel = tSection(surface, section.id, section.name)
            const groupId = `panel-section-${section.id}`
            const current = section.pages.some(page => canonicalPath === page.route)
            const icon = SECTION_ICONS[section.icon] ?? <Icon className="size-4 shrink-0" aria-hidden="true" />
            return (
              <div key={section.id} className="space-y-1">
                {collapsed ? (
                  <button
                    type="button"
                    title={sectionLabel}
                    aria-label={sectionLabel}
                    aria-controls={groupId}
                    aria-expanded={false}
                    aria-current={current ? 'true' : undefined}
                    onClick={() => {
                      requestedGroup.current = groupId
                      setCollapsed(false)
                    }}
                    className="ds-nav-link relative w-full h-11 justify-center cursor-pointer"
                  >
                    {icon}
                    {current && <span className="absolute inset-s-0 h-5 w-1 rounded-pill bg-[var(--nav-accent)]" aria-hidden="true" />}
                  </button>
                ) : (
                  <div className="px-3 py-1 flex items-center gap-2 text-[12px] leading-[var(--ds-lh-12)] font-semibold ltr:uppercase ltr:tracking-wide text-[var(--nav-muted)]">
                    {icon}
                    <span className="min-w-0 wrap-anywhere">{sectionLabel}</span>
                  </div>
                )}
                <ul hidden={collapsed} id={groupId} aria-label={sectionLabel} className="p-0 list-none space-y-0.5">
                  {section.pages.map((page) => {
                    const pageLabel = tPage(surface, page.id, page.name)
                    // The shell decides the current page (aliases resolve to their parent);
                    // NavLink's own prefix match would mark /whm on every xWHM page and miss aliases.
                    const isCurrent = canonicalPath === page.route
                    return (
                      <li key={page.id}>
                        <Link
                          to={page.route}
                          onClick={() => setMobileOpen(false)}
                          aria-current={isCurrent ? 'page' : undefined}
                          className="ds-nav-link"
                        >
                          <span className="min-w-0 wrap-anywhere">{pageLabel}</span>
                        </Link>
                      </li>
                    )
                  })}
                </ul>
              </div>
            )
          })}
        </nav>

        <div className="hidden min-[960px]:flex shrink-0 items-center justify-between px-3 py-2 border-t border-nav-line">
          <button
            type="button"
            onClick={() => setCollapsed(prev => !prev)}
            aria-label={collapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')}
            aria-expanded={!collapsed}
            aria-controls="panel-sections"
            className="ds-nav-link w-full justify-center"
          >
            {collapsed ? (
              <PanelLeftOpen className="size-4 rtl:-scale-x-100" aria-hidden="true" />
            ) : (
              <>
                <PanelLeftClose className="size-4 rtl:-scale-x-100" aria-hidden="true" />
                <span>{t('shell.collapseSidebar')}</span>
              </>
            )}
          </button>
        </div>
      </NavigationDrawer>

      <div className="ds-main-column">
        <header data-topbar="true" className="ds-topbar">
          <div className="flex items-center gap-1 sm:gap-2 min-w-0">
            {mobile && (
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                ref={trigger}
                aria-expanded={mobileOpen}
                aria-haspopup="dialog"
                aria-controls="panel-navigation"
                onClick={() => setMobileOpen(true)}
                aria-label={t('shell.openMenu')}
              >
                <Menu className="size-5" aria-hidden="true" />
              </Button>
            )}

            <button
              type="button"
              onClick={() => setPaletteOpen(true)}
              aria-haspopup="dialog"
              aria-expanded={paletteOpen}
              disabled={signingOut}
              aria-keyshortcuts="Control+K Meta+K"
              title={t('shell.searchShortcut')}
              className="ds-btn ds-btn--secondary ds-btn--sm min-w-[44px] sm:min-w-[220px] justify-center sm:justify-between px-0 sm:px-3 text-muted font-normal"
            >
              <span className="inline-flex items-center gap-2 truncate">
                <Search className="size-4 shrink-0" aria-hidden="true" />
                <span className="hidden sm:inline truncate">{t('common.search')}</span>
                <span className="sr-only sm:hidden">{t('shell.searchShortcut')}</span>
              </span>
              <kbd dir="ltr" aria-hidden="true" className="hidden md:inline-block rounded border border-line bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-muted">
                Ctrl+K
              </kbd>
              <span className="sr-only hidden sm:inline"> ({t('shell.searchShortcut')})</span>
            </button>
          </div>

          <div className="flex items-center gap-1 sm:gap-2 min-w-0 shrink-0">
            <span
              role="status"
              className="sr-only sm:not-sr-only sm:inline-flex items-center gap-2 rounded-pill border border-line bg-subtle sm:px-2 sm:py-1 text-[12px] leading-[var(--ds-lh-12)] text-text-2"
              title={wsLabel}
            >
              <span className={`size-2 rounded-pill ${wsDotClass}`} aria-hidden="true" />
              <Bdi className="hidden lg:inline">{surfaceName}</Bdi>
              <span className="sr-only xl:not-sr-only">{wsLabel}</span>
            </span>

            <HeaderAlerts className="ds-btn ds-btn--ghost ds-btn--sm ds-btn--icon" />

            {/* A phone's header keeps room for the alerts: language and theme are in the account menu. */}
            {language && !mobile && (
              <Button
                variant="ghost"
                size="sm"
                data-lang-toggle="true"
                onClick={() => setLanguage(nextLanguage)}
                aria-label={`${language.nativeName} — ${t('shell.switchLanguage')}`}
                className="px-2 sm:px-3"
              >
                <bdi lang={language.tag} dir={language.dir}>{language.nativeName}</bdi>
              </Button>
            )}

            {!mobile && (
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                onClick={switchTheme}
                aria-label={t('shell.switchTheme')}
                title={theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark')}
              >
                {theme === 'dark' ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />}
              </Button>
            )}

            <ActionMenu
              label={t('shell.accountMenu')}
              trigger={
                <Button
                  variant="secondary"
                  size="sm"
                  loading={signingOut}
                  aria-label={`${accountDisplay || productTitle} — ${t('shell.accountMenu')}`}
                  title={accountDisplay || productTitle}
                >
                  {!signingOut && (
                    <>
                      <Bdi className="min-w-0 max-w-9 min-[360px]:max-w-14 sm:max-w-28 truncate">{accountDisplay || productTitle}</Bdi>
                      <ChevronDown className="hidden min-[360px]:inline-block size-3.5 shrink-0" aria-hidden="true" />
                    </>
                  )}
                </Button>
              }
              items={[
                ...(mobile && language ? [{
                  id: 'language',
                  label: language.nativeName,
                  icon: <Languages className="size-4" />,
                  onSelect: () => setLanguage(nextLanguage),
                }] : []),
                ...(mobile ? [{
                  id: 'theme',
                  label: theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark'),
                  icon: theme === 'dark' ? <Sun className="size-4" /> : <Moon className="size-4" />,
                  onSelect: switchTheme,
                }] : []),
                {
                  id: 'density',
                  label: density === 'compact' ? t('shell.densityComfortable') : t('shell.densityCompact'),
                  onSelect: () => setDensity(density === 'compact' ? 'comfortable' : 'compact'),
                },
                ...(passwordRoute ? [{
                  id: 'password',
                  label: t('shell.changePassword'),
                  onSelect: () => void navigate(passwordRoute),
                }] : []),
                ...(onUseToolsInterface
                  ? [{ id: 'interface', label: t('shell.useToolsInterface'), onSelect: onUseToolsInterface }]
                  : []),
                {
                  id: 'logout',
                  label: t('shell.signOut'),
                  icon: <LogOut className="size-4" />,
                  destructive: true,
                  onSelect: signOut,
                },
              ]}
            />
          </div>
        </header>

        <main id="main-content" className="ds-main" tabIndex={-1}>
          {signingOut && <div role="status">{t('common.loading')}</div>}
          {me?.impersonation && (
            <div className="mb-4 rounded-card border border-warn-line bg-warn-soft px-4 py-3 text-[13px] leading-[20px] text-text" role="status">
              <IsolatedText
                text={t('shell.impersonatingBanner', { target: me.impersonation.target, issuer: me.impersonation.issuer })}
                tokens={[me.impersonation.target, me.impersonation.issuer]}
              />
            </div>
          )}
          {me?.qualificationMode && (
            <div className="mb-4 rounded-card border border-warn-line bg-warn-soft px-4 py-3 text-[13px] leading-[20px] text-text" role="status">
              {t('shell.qualificationBanner')}
            </div>
          )}
          {children}
        </main>
      </div>

      {!signingOut && (
        <CommandPalette
          open={paletteOpen}
          onOpenChange={setPaletteOpen}
          surface={surface}
          sections={authorizedSections}
          onSignOut={signOut}
        />
      )}
    </div>
  )
}
