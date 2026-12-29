import { ChevronDown, Languages, LayoutGrid, LogOut, Menu, Moon, Search, Sun, UserRound, X } from 'lucide-react'
import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation, useNavigate } from 'react-router'
import { ActionMenu } from '../../components/ActionMenu.tsx'
import { Bdi } from '../../components/Bdi.tsx'
import { CommandPalette } from '../../components/CommandPalette.tsx'
import { surfaceIcon, useSurfaceName } from '../../components/surface-brand.ts'
import { NavigationDrawer, revealCurrentEntry, useNarrowLayout, useNavigationDrawer, usePageStart } from '../../components/NavigationDrawer.tsx'
import { PanelFooter } from '../../components/PanelFooter.tsx'
import { ReturnLink } from '../../components/ReturnLink.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { passwordSettingsRoute } from '../../lib/password-settings.ts'
import { useI18n } from '../../lib/i18n.tsx'
import type { RouteSectionDef } from '../../lib/types.ts'
import { getSurfaceManifest } from '../../surfaces/manifests.ts'
import AdminHome from '../../surfaces/xwhm/AdminHome.tsx'
import { HeaderAlerts } from '../../surfaces/alerting/HeaderAlerts.tsx'
import type { UiThemeId } from '../registry.ts'
import { AccountHome } from './AccountInfo.tsx'
import { OVERVIEW_VIEW, TOOLS_HOME_LINK, TOOLS_HOME_ROUTES } from './catalog.ts'
import { MAILBOX_INFO_HEIGHT, MailboxInfo } from './MailboxInfo.tsx'
import { ToolsHome } from './ToolsHome.tsx'
import { toolRoute, useToolGroups } from './tools.ts'
import { WhmTree } from './WhmTree.tsx'
import './tools-grid.css'

export interface ToolsGridShellProps {
  readonly children: ReactNode
  readonly onSelectUiTheme: (id: UiThemeId) => void
}

export default function ToolsGridShell({ children, onSelectUiTheme }: ToolsGridShellProps) {
  const { pathname, search, hash } = useLocation()
  const navigate = useNavigate()
  const { locale, offeredLocales, t } = useI18n()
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
  const groups = useToolGroups()
  const { open: navOpen, setOpen: setNavOpen, trigger } = useNavigationDrawer()
  const nextLanguage = locale === 'en' ? 'ar' : 'en'
  const canSwitchLanguage = offeredLocales.some(item => item.tag === nextLanguage)
  const languageName = offeredLocales.find(item => item.tag === nextLanguage)?.nativeName ?? nextLanguage
  // A phone's header keeps room for the alerts: language and theme move into the account menu.
  const compactHeader = useNarrowLayout()
  const switchTheme = () => setTheme(theme === 'dark' ? 'light' : 'dark')
  const [paletteOpen, setPaletteOpen] = useState(false)

  const authorizedSections = useMemo<RouteSectionDef[]>(() => (
    getSurfaceManifest(surface).sections
      .map(section => ({ ...section, pages: section.pages.filter(page => canAccessPage(page)) }))
      .filter(section => section.pages.length > 0)
  ), [surface, canAccessPage])

  const homeLink = TOOLS_HOME_LINK[surface]
  const onToolsHome = TOOLS_HOME_ROUTES[surface].includes(pathname)
    && new URLSearchParams(search).get('view') !== OVERVIEW_VIEW
  const passwordRoute = passwordSettingsRoute(surface, me)
  // The tools home and the overview share one address and differ in the query.
  const page = `${pathname}:${onToolsHome}`
  const navigation = useRef<HTMLElement>(null)
  usePageStart(page)
  useLayoutEffect(() => {
    const scroller = navigation.current?.parentElement
    if (scroller) revealCurrentEntry(scroller)
  }, [page, hash, navOpen, locale])
  const surfaceName = useSurfaceName()
  const productTitle = context.branding.productName || surfaceName
  const Icon = surfaceIcon[surface]
  const accountDisplay = mailbox ?? principal?.login ?? principal?.username ?? ''
  const wsLabel = wsStatus === 'connected'
    ? t('shell.wsConnected')
    : wsStatus === 'reconnecting' ? t('shell.wsReconnecting') : t('shell.wsOffline')

  let home: ReactNode = null
  if (onToolsHome) {
    if (surface === 'xwhm') home = <ToolsHome title={t('toolsGrid.whm.homeTitle')} layout="list" lead={principal?.kind === 'root' || me?.applications?.length ? <AdminHome layout="tools" /> : undefined} />
    else if (surface === 'xmail') home = <ToolsHome title={t('toolsGrid.mail.homeTitle')} aside={<MailboxInfo />} asideHeight={MAILBOX_INFO_HEIGHT} />
    else home = <AccountHome />
  }

  return (
    <div className="tg-shell" data-surface={surface} data-nav-open={navOpen ? 'true' : 'false'}>
      <a href="#main-content" className="tg-skip-link">{t('common.skipToContent')}</a>

      <header className="tg-header">
        <button
          type="button"
          ref={trigger}
          className="tg-icon-button tg-header__menu"
          onClick={() => setNavOpen(true)}
          aria-label={t('shell.openMenu')}
          aria-expanded={navOpen}
          aria-controls="tg-nav"
        >
          <Menu aria-hidden="true" />
        </button>

        <Link to={homeLink} className="tg-brand" aria-label={productTitle}>
          {context.branding.logoUrl ? (
            <img src={context.branding.logoUrl} alt="" className="tg-brand__logo" />
          ) : (
            <span className="tg-brand__mark" aria-hidden="true"><Icon className="size-4" /></span>
          )}
          <span className="tg-brand__name">{productTitle}</span>
        </Link>

        <button
          type="button"
          className="tg-header__search"
          onClick={() => setPaletteOpen(true)}
          aria-keyshortcuts="Control+K Meta+K"
        >
          <Search aria-hidden="true" />
          <span className="tg-header__search-label">{t('toolsGrid.searchTools')}</span>
          <kbd dir="ltr" aria-hidden="true">Ctrl+K</kbd>
        </button>

        <div className="tg-header__actions">
          <span className="tg-live" data-status={wsStatus} title={wsLabel}>
            <span className="tg-live__dot" aria-hidden="true" />
            <span className="tg-visually-hidden">{wsLabel}</span>
          </span>
          <HeaderAlerts className="tg-icon-button" />
          {canSwitchLanguage && !compactHeader && (
            <button
              type="button"
              className="tg-text-button"
              onClick={() => setLanguage(nextLanguage)}
              aria-label={`${languageName} — ${t('shell.switchLanguage')}`}
            >
              {languageName}
            </button>
          )}
          {!compactHeader && (
            <button
              type="button"
              className="tg-icon-button"
              onClick={switchTheme}
              aria-label={t('shell.switchTheme')}
              title={theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark')}
            >
              {theme === 'dark' ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
            </button>
          )}
          <ActionMenu
            label={t('shell.accountMenu')}
            trigger={(
              <button type="button" className="tg-user-button">
                <UserRound aria-hidden="true" className="tg-user-button__icon" />
                <Bdi className="tg-user-button__name">{accountDisplay || productTitle}</Bdi>
                <ChevronDown aria-hidden="true" />
              </button>
            )}
            items={[
              ...(compactHeader && canSwitchLanguage ? [{
                id: 'language',
                label: languageName,
                icon: <Languages className="size-4" />,
                onSelect: () => setLanguage(nextLanguage),
              }] : []),
              ...(compactHeader ? [{
                id: 'theme',
                label: theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark'),
                icon: theme === 'dark' ? <Sun className="size-4" /> : <Moon className="size-4" />,
                onSelect: switchTheme,
              }] : []),
              ...(passwordRoute ? [{
                id: 'password',
                label: t('toolsGrid.tools.passwordSecurity'),
                onSelect: () => void navigate(passwordRoute),
              }] : []),
              {
                id: 'density',
                label: density === 'compact' ? t('shell.densityComfortable') : t('shell.densityCompact'),
                onSelect: () => setDensity(density === 'compact' ? 'comfortable' : 'compact'),
              },
              { id: 'interface', label: t('toolsGrid.useStandardInterface'), onSelect: () => onSelectUiTheme('standard') },
              {
                id: 'logout',
                label: t('shell.signOut'),
                icon: <LogOut className="size-4" />,
                destructive: true,
                onSelect: () => {
                  void logout().then(() => navigate('/login'))
                },
              },
            ]}
          />
        </div>
      </header>

      <div className="tg-body">
        <NavigationDrawer id="tg-nav" className="tg-nav" open={navOpen} onOpenChange={setNavOpen} trigger={trigger} backdrop="tg-backdrop">
          <div className="tg-nav__head">
            <button type="button" className="tg-icon-button" onClick={() => setNavOpen(false)} aria-label={t('shell.closeMenu')}>
              <X aria-hidden="true" />
            </button>
          </div>
          <nav ref={navigation} aria-label={t('shell.primaryNav')} onClick={event => {
            if (event.target instanceof Element && event.target.closest('a')) setNavOpen(false)
          }}>
            {surface === 'xwhm' ? (
              <WhmTree groups={groups} homeLink={homeLink} />
            ) : (
              <ul className="tg-rail">
                <li>
                  <Link to={homeLink} className="tg-rail__link" aria-current={onToolsHome && !hash ? 'page' : undefined}>
                    <span className="tg-rail__icon" aria-hidden="true"><LayoutGrid /></span>
                    <span className="tg-rail__label">{t('toolsGrid.rail.tools')}</span>
                  </Link>
                </li>
                {groups.map((group) => {
                  const GroupIcon = group.icon
                  const current = onToolsHome
                    ? hash === `#${group.id}`
                    : group.tools.some(tool => tool.route === pathname)
                  return (
                    <li key={group.id}>
                      <Link to={`${homeLink}#${group.id}`} className="tg-rail__link" aria-current={current ? 'location' : undefined}>
                        <span className="tg-rail__icon" aria-hidden="true">{GroupIcon ? <GroupIcon /> : null}</span>
                        <span className="tg-rail__label">{group.label}</span>
                      </Link>
                    </li>
                  )
                })}
              </ul>
            )}
          </nav>
        </NavigationDrawer>

        <div className="tg-column">
          <main id="main-content" className="tg-main" tabIndex={-1}>
            {me?.impersonation ? (
              <div className="tg-banner">
                <span role="status">{t('shell.impersonatingBanner', { target: me.impersonation.target, issuer: me.impersonation.issuer })}</span>
                <ReturnLink surface={surface} />
              </div>
            ) : null}
            {me?.qualificationMode ? <div className="tg-banner" role="status">{t('shell.qualificationBanner')}</div> : null}
            {home ?? children}
          </main>
          <PanelFooter />
        </div>
      </div>

      <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} surface={surface} sections={authorizedSections} routeForPage={toolRoute} />
    </div>
  )
}
