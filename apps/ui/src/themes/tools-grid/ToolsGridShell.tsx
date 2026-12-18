import { ChevronDown, LayoutGrid, LogOut, Menu, Moon, Search, Sun, UserRound, X } from 'lucide-react'
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { Link, useLocation, useNavigate } from 'react-router'
import { ActionMenu } from '../../components/ActionMenu.tsx'
import { Bdi } from '../../components/Bdi.tsx'
import { CommandPalette } from '../../components/CommandPalette.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'
import type { RouteSectionDef } from '../../lib/types.ts'
import { getSurfaceManifest } from '../../surfaces/manifests.ts'
import type { UiThemeId } from '../registry.ts'
import { AccountInfo } from './AccountInfo.tsx'
import { OVERVIEW_VIEW, TOOLS_HOME_LINK, TOOLS_HOME_ROUTES } from './catalog.ts'
import { MailboxInfo } from './MailboxInfo.tsx'
import { ToolsHome } from './ToolsHome.tsx'
import { useToolGroups } from './tools.ts'
import { WhmTree } from './WhmTree.tsx'
import './tools-grid.css'

export interface ToolsGridShellProps {
  readonly children: ReactNode
  readonly onSelectUiTheme: (id: UiThemeId) => void
}

export default function ToolsGridShell({ children, onSelectUiTheme }: ToolsGridShellProps) {
  const { pathname, search, hash } = useLocation()
  const navigate = useNavigate()
  const { locale, t } = useI18n()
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
    canAccessRoles,
  } = useAuth()
  const groups = useToolGroups()
  const [navOpen, setNavOpen] = useState(false)
  const [paletteOpen, setPaletteOpen] = useState(false)

  const authorizedSections = useMemo<RouteSectionDef[]>(() => (
    getSurfaceManifest(surface).sections
      .map(section => ({ ...section, pages: section.pages.filter(page => canAccessRoles(page.roles)) }))
      .filter(section => section.pages.length > 0)
  ), [surface, canAccessRoles])

  // A link to a group on the tools page changes only the hash; it closes the drawer too.
  useEffect(() => {
    setNavOpen(false)
  }, [pathname, search, hash])

  useEffect(() => {
    if (!navOpen) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setNavOpen(false)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [navOpen])

  const homeLink = TOOLS_HOME_LINK[surface]
  const onToolsHome = TOOLS_HOME_ROUTES[surface].includes(pathname)
    && new URLSearchParams(search).get('view') !== OVERVIEW_VIEW
  const productTitle = context.branding.productName || (
    surface === 'xwhm' ? t('shell.surfaceXwhm') : surface === 'xmail' ? t('shell.surfaceXmail') : t('shell.surfaceXpanel')
  )
  const accountDisplay = mailbox ?? principal?.login ?? principal?.username ?? ''
  const wsLabel = wsStatus === 'connected'
    ? t('shell.wsConnected')
    : wsStatus === 'reconnecting' ? t('shell.wsReconnecting') : t('shell.wsOffline')

  let home: ReactNode = null
  if (onToolsHome) {
    if (surface === 'xwhm') home = <ToolsHome title={t('toolsGrid.whm.homeTitle')} layout="list" />
    else if (surface === 'xmail') home = <ToolsHome title={t('toolsGrid.mail.homeTitle')} aside={<MailboxInfo />} />
    else home = <ToolsHome title={t('toolsGrid.homeTitle')} aside={<AccountInfo />} />
  }

  return (
    <div className="tg-shell" data-surface={surface} data-nav-open={navOpen ? 'true' : 'false'}>
      <a href="#main-content" className="tg-skip-link">{t('common.skipToContent')}</a>

      <header className="tg-header">
        <button
          type="button"
          className="tg-icon-button tg-header__menu"
          onClick={() => setNavOpen(true)}
          aria-label={t('shell.openMenu')}
          aria-expanded={navOpen}
          aria-controls="tg-nav"
        >
          <Menu aria-hidden="true" />
        </button>

        <Link to={homeLink} className="tg-brand">
          {context.branding.logoUrl ? (
            <img src={context.branding.logoUrl} alt="" className="tg-brand__logo" />
          ) : (
            <span className="tg-brand__mark" aria-hidden="true">xP</span>
          )}
          <span className="tg-brand__name">{productTitle}</span>
        </Link>

        <button
          type="button"
          className="tg-header__search"
          onClick={() => setPaletteOpen(true)}
          aria-keyshortcuts="Control+K"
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
          <button
            type="button"
            className="tg-text-button"
            onClick={() => setLanguage(locale === 'en' ? 'ar' : 'en')}
            aria-label={`${locale === 'en' ? 'العربية' : 'English'} — ${t('shell.switchLanguage')}`}
          >
            {locale === 'en' ? 'العربية' : 'English'}
          </button>
          <button
            type="button"
            className="tg-icon-button"
            onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
            aria-label={t('shell.switchTheme')}
            title={theme === 'dark' ? t('shell.themeLight') : t('shell.themeDark')}
          >
            {theme === 'dark' ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
          </button>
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
              { id: 'password', label: t('toolsGrid.tools.passwordSecurity'), onSelect: () => void navigate('/account/password') },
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

      {navOpen ? <div className="tg-backdrop" onClick={() => setNavOpen(false)} aria-hidden="true" /> : null}

      <div className="tg-body">
        <nav id="tg-nav" className="tg-nav" data-open={navOpen ? 'true' : 'false'} aria-label={t('shell.primaryNav')}>
          <div className="tg-nav__head">
            <button type="button" className="tg-icon-button" onClick={() => setNavOpen(false)} aria-label={t('shell.closeMenu')}>
              <X aria-hidden="true" />
            </button>
          </div>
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

        <main id="main-content" className="tg-main" tabIndex={-1}>
          {me?.impersonation ? (
            <div className="tg-banner" role="status">
              {t('shell.impersonatingBanner', { target: me.impersonation.target, issuer: me.impersonation.issuer })}
            </div>
          ) : null}
          {home ?? children}
        </main>
      </div>

      <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} surface={surface} sections={authorizedSections} />
    </div>
  )
}
