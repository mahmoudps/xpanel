import { lazy, Suspense, useEffect } from 'react'
import { Navigate, Route, Routes, useLocation } from 'react-router'
import { Card } from './components/Card.tsx'
import { ErrorState } from './components/ErrorState.tsx'
import { PageHeader } from './components/PageHeader.tsx'
import { RenderErrorBoundary } from './components/RenderErrorBoundary.tsx'
import { Skeleton, TableSkeleton } from './components/Skeleton.tsx'
import { StatusBadge } from './components/StatusBadge.tsx'
import { useAuth } from './lib/auth-context.tsx'
import { ACCOUNT_PASSWORD_ROUTE, passwordSettingsRoute } from './lib/password-settings.ts'
import { useI18n } from './lib/i18n.tsx'
import { useSurfaceName } from './components/surface-brand.ts'
import { findRouteMatch, getDefaultHomeRoute, getSurfaceManifest } from './surfaces/manifests.ts'
import { OPS_ASSISTANT_TITLE, opsAssistantRoute } from './surfaces/xwhm/monitoring/ops-assistant-route.ts'
import { UiThemeShell } from './themes/UiThemeShell.tsx'

const WorkspaceView = lazy(() => import('./surfaces/WorkspaceView.tsx'))
const OpsAssistantPage = lazy(() => import('./surfaces/xwhm/monitoring/OpsAssistantPage.tsx'))
const LoginPage = lazy(() => import('./surfaces/login/LoginPage.tsx'))
const PasswordChangeForm = lazy(() => import('./surfaces/login/PasswordChangeForm.tsx'))
const TeamPasswordForm = lazy(() => import('./surfaces/login/TeamPasswordForm.tsx'))
const HandoffLanding = lazy(() => import('./surfaces/login/HandoffLanding.tsx'))
const OfflineState = lazy(() => import('./surfaces/login/OfflineState.tsx'))
const NotFoundState = lazy(() => import('./surfaces/login/NotFoundState.tsx'))

function BootFallback() {
  return (
    <div className="min-h-dvh bg-bg flex items-center justify-center p-6" aria-busy="true">
      <div className="w-full max-w-md space-y-4">
        <Skeleton heightClass="h-10" widthClass="w-40" />
        <Skeleton heightClass="h-64" />
      </div>
    </div>
  )
}

function WorkspaceFallback() {
  return (
    <div className="space-y-6" aria-busy="true">
      <Skeleton heightClass="h-12" widthClass="w-72 max-w-full" />
      <TableSkeleton rows={5} columns={4} />
    </div>
  )
}

function ForbiddenView({ title }: { readonly title: string }) {
  const { t } = useI18n()
  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={[{ label: title }]}
        statusPill={<StatusBadge tone="bad" label="403" />}
      />
      <Card>
        <ErrorState title={t('states.accessRequired')} message={t('states.accessReview')} />
      </Card>
    </div>
  )
}

/** The browser tab names the page and its panel: "Accounts · xWHM". */
function usePageTitle(pathname: string) {
  const { loading, authenticated, me, surface } = useAuth()
  const { t, tPage } = useI18n()
  const panel = useSurfaceName()
  const page = findRouteMatch(surface, pathname)?.page
  const name = loading
    ? null
    : !authenticated
      ? t('auth.signInButton')
      : pathname === ACCOUNT_PASSWORD_ROUTE
        ? t('shell.changePassword')
        : page
          ? tPage(surface, page.id, page.name)
          : pathname === opsAssistantRoute(surface, me)
            ? OPS_ASSISTANT_TITLE
            : t('auth.notFoundTitle')
  useEffect(() => {
    document.title = name && name !== panel ? `${name} · ${panel}` : panel
  }, [name, panel])
}

export function AppRouter() {
  const { pathname, search } = useLocation()
  const { loading, offline, authenticated, me, surface, canAccessPage } = useAuth()
  const { t, tPage } = useI18n()
  usePageTitle(pathname)

  if (loading) {
    return <BootFallback />
  }

  if (offline) {
    return (
      <Suspense fallback={<BootFallback />}>
        <OfflineState />
      </Suspense>
    )
  }

  if (!authenticated) {
    return (
      <Suspense fallback={<BootFallback />}>
        <Routes>
          <Route path="/login" element={<LoginPage />} />
          <Route path="/login/handoff" element={<HandoffLanding />} />
          <Route path="/login/team-password" element={<TeamPasswordForm />} />
          <Route path="/team-password" element={<TeamPasswordForm />} />
          <Route path="*" element={<Navigate to={`/login${search}`} replace />} />
        </Routes>
      </Suspense>
    )
  }

  const passwordForm = passwordSettingsRoute(surface, me) === ACCOUNT_PASSWORD_ROUTE
    ? <PasswordChangeForm />
    : <ForbiddenView title={t('shell.changePassword')} />
  if (me?.passwordChangeRequired) {
    return (
      <Suspense fallback={<BootFallback />}>
        <Routes>
          <Route path={ACCOUNT_PASSWORD_ROUTE} element={passwordForm} />
          <Route path="*" element={<Navigate to={ACCOUNT_PASSWORD_ROUTE} replace />} />
        </Routes>
      </Suspense>
    )
  }

  const manifest = getSurfaceManifest(surface)
  const homeRoute = getDefaultHomeRoute(surface)
  const assistantRoute = opsAssistantRoute(surface, me)

  return (
    <UiThemeShell>
      <RenderErrorBoundary key={pathname}>
        <Suspense fallback={<WorkspaceFallback />}>
          <Routes>
            <Route path="/" element={<Navigate to={`${homeRoute}${search}`} replace />} />
            <Route path="/panel" element={<Navigate to={`${homeRoute}${search}`} replace />} />
            <Route path="/mail" element={<Navigate to={`${homeRoute}${search}`} replace />} />
            <Route path="/login" element={<Navigate to={`${homeRoute}${search}`} replace />} />
            <Route path={ACCOUNT_PASSWORD_ROUTE} element={passwordForm} />
            {assistantRoute && <Route path={assistantRoute} element={<OpsAssistantPage />} />}

            {manifest.sections.flatMap(section =>
              section.pages.map((page) => {
                const allowed = canAccessPage(page)
                const pageTitle = tPage(surface, page.id, page.name)
                return (
                  <Route
                    key={page.id}
                    path={page.route}
                    element={
                      allowed ? (
                        <WorkspaceView surface={surface} section={section} page={page} />
                      ) : (
                        <ForbiddenView title={pageTitle} />
                      )
                    }
                  />
                )
              }),
            )}

            {manifest.aliases.map((alias) => {
              const parentSection = manifest.sections.find(sec => sec.pages.some(p => p.route === alias.parentRoute))
              const parentPage = parentSection?.pages.find(p => p.route === alias.parentRoute)
              if (!parentSection || !parentPage) return null
              const allowed = canAccessPage(parentPage)
              const pageTitle = tPage(surface, parentPage.id, parentPage.name)
              return (
                <Route
                  key={alias.route}
                  path={alias.route}
                  element={
                    allowed ? (
                      <WorkspaceView surface={surface} section={parentSection} page={parentPage} />
                    ) : (
                      <ForbiddenView title={pageTitle} />
                    )
                  }
                />
              )
            })}

            <Route path="*" element={<NotFoundState />} />
          </Routes>
        </Suspense>
      </RenderErrorBoundary>
    </UiThemeShell>
  )
}
