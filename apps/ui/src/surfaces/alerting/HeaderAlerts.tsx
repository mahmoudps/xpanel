import { Bell } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { Drawer } from '../../components/Drawer.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Skeleton } from '../../components/Skeleton.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { useLiveResource, type LiveResource } from '../../lib/live-resource.ts'
import { getSurfaceManifest } from '../manifests.ts'
import { ruleTitle, severityTone } from './labels.ts'
import type { AlertsView } from './types.ts'

const NOTIFICATIONS = '/api/admin/notifications'
const AUDIT_LOG = '/whm/audit'

interface InboxItem {
  readonly id: string
  readonly at: string
  readonly title: string
  readonly target: string | null
  readonly read: boolean
}

interface Inbox {
  readonly items: readonly InboxItem[]
  readonly unread: number
}

/**
 * The header's alerts button: the open alerts of the reader's Alerts page and, for a server
 * administrator, the failed jobs and changes not read yet. One count on the button, both lists in
 * a drawer. Each theme gives the button its class.
 */
export function HeaderAlerts({ className }: { readonly className: string }) {
  const { surface, principal, canAccessPage } = useAuth()
  const page = getSurfaceManifest(surface).sections.flatMap(section => section.pages).find(p => p.id === 'alerts')
  const alertsRoute = page && canAccessPage(page) ? page.route : null
  const failed = surface === 'xwhm' && principal?.kind === 'root'
  if (!alertsRoute && !failed) return null
  return (
    <Alerts
      className={className}
      alertsRoute={alertsRoute}
      failed={failed}
      base={surface === 'xwhm' ? '/api/alerting' : '/api/account/alerting'}
    />
  )
}

function Alerts({ className, alertsRoute, failed, base }: {
  readonly className: string
  readonly alertsRoute: string | null
  readonly failed: boolean
  readonly base: string
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const alerts = useLiveResource(
    signal => (alertsRoute ? apiGet<AlertsView>(`${base}/alerts`, { signal }) : Promise.resolve(null)),
    { deps: [alertsRoute, base] },
  )
  const inbox = useLiveResource(
    signal => (failed ? apiGet<Inbox>(NOTIFICATIONS, { signal }) : Promise.resolve(null)),
    { deps: [failed] },
  )
  const [open, setOpen] = useState(false)
  const [busy, setBusy] = useState(false)

  const firing = alerts.data?.alerts.filter(alert => alert.state === 'firing') ?? []
  const unread = inbox.data?.items.filter(item => !item.read) ?? []
  const count = (alerts.data?.counts.firing ?? 0) + (inbox.data?.unread ?? 0)
  // A list that could not be read never counts as empty.
  const alertsUnknown = alertsRoute !== null && !alerts.data
  const inboxUnknown = failed && !inbox.data
  const failedRead = (alertsUnknown && alerts.error !== null) || (inboxUnknown && inbox.error !== null)
  let label = t('headerAlerts.buttonNone')
  if (count > 0) label = t('headerAlerts.button', { count: formatNumber(count, locale) })
  else if (failedRead) label = t('headerAlerts.buttonUnread')
  else if (alertsUnknown || inboxUnknown) label = t('headerAlerts.title')

  const markRead = async () => {
    if (busy || unread.length === 0) return
    setBusy(true)
    try {
      await apiPost(`${NOTIFICATIONS}/read`, { ids: unread.map(item => item.id) })
      await inbox.reload()
    } catch (err) {
      pushToast({ tone: 'bad', title: err instanceof ApiError ? err.message : t('states.errorDefaultBody') })
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <button
        type="button"
        className={`relative ${className}`}
        aria-label={label}
        title={label}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(true)}
      >
        <Bell aria-hidden="true" className="size-4" />
        {count > 0 && (
          <span
            aria-hidden="true"
            className="pointer-events-none absolute -top-1 -end-1 min-w-5 h-5 px-1 rounded-pill bg-[var(--bad-fill)] text-on-accent text-[11px] leading-5 font-semibold text-center tabular-nums"
          >
            {count > 99 ? `${formatNumber(99, locale)}+` : formatNumber(count, locale)}
          </span>
        )}
      </button>
      <Drawer open={open} onOpenChange={setOpen} busy={busy} title={t('headerAlerts.title')}>
        <div className="space-y-8">
          {alertsRoute && (
            <Group
              id="header-alerts-open"
              heading={t('headerAlerts.open', { count: formatNumber(alerts.data?.counts.firing ?? 0, locale) })}
              resource={alerts}
              empty={t('headerAlerts.openEmpty')}
              action={<Link className="ds-btn ds-btn--ghost ds-btn--sm" to={alertsRoute} onClick={() => setOpen(false)}>{t('headerAlerts.openAll')}</Link>}
              rows={firing.map(alert => ({
                id: alert.id,
                title: ruleTitle(t, alert.rule),
                meta: <><Bdi>{alert.account?.username ?? alert.subject}</Bdi> · <Bdi>{formatDateTime(alert.lastSeenAt, locale)}</Bdi></>,
                badge: <StatusBadge tone={severityTone[alert.severity]} label={t(`alerting.severity.${alert.severity}`)} />,
              }))}
            />
          )}
          {failed && (
            <Group
              id="header-alerts-failed"
              heading={t('headerAlerts.failed', { count: formatNumber(inbox.data?.unread ?? 0, locale) })}
              resource={inbox}
              empty={t('headerAlerts.failedEmpty')}
              action={(
                <>
                  <Link className="ds-btn ds-btn--ghost ds-btn--sm" to={AUDIT_LOG} onClick={() => setOpen(false)}>{t('headerAlerts.auditLog')}</Link>
                  {unread.length > 0 && <Button size="sm" variant="secondary" loading={busy} onClick={() => void markRead()}>{t('headerAlerts.markAllRead')}</Button>}
                </>
              )}
              rows={unread.map(item => ({
                id: item.id,
                title: item.title,
                meta: <>{item.target && <><Bdi>{item.target}</Bdi> · </>}<Bdi>{formatDateTime(item.at, locale)}</Bdi></>,
              }))}
            />
          )}
        </div>
      </Drawer>
    </>
  )
}

interface Row {
  readonly id: string
  readonly title: string
  readonly meta: ReactNode
  readonly badge?: ReactNode
}

/** One list of the drawer, under its heading and actions. */
function Group({ id, heading, resource, empty, action, rows }: {
  readonly id: string
  readonly heading: string
  readonly resource: Omit<LiveResource<unknown>, 'apply'>
  readonly empty: string
  readonly action: ReactNode
  readonly rows: readonly Row[]
}) {
  const { t } = useI18n()
  let body: ReactNode
  if (!resource.data) {
    body = resource.error
      ? <ErrorState message={resource.error instanceof ApiError ? resource.error.message : t('states.errorDefaultBody')} onRetry={() => void resource.reload()} />
      : <div className="space-y-2" aria-busy="true"><Skeleton heightClass="h-12" /><Skeleton heightClass="h-12" /></div>
  } else if (rows.length === 0) {
    body = <p className="text-[14px] leading-(--ds-lh-14) text-muted">{empty}</p>
  } else {
    body = (
      <ul className="divide-y divide-line">
        {rows.map(row => (
          <li key={row.id} className="flex items-start justify-between gap-4 py-3 first:pt-0">
            <div className="min-w-0">
              <p className="wrap-anywhere text-[14px] leading-(--ds-lh-14) font-medium text-text" dir="auto">{row.title}</p>
              <p className="mt-2 wrap-anywhere text-[13px] leading-(--ds-lh-13) text-muted">{row.meta}</p>
            </div>
            {row.badge && <span className="shrink-0">{row.badge}</span>}
          </li>
        ))}
      </ul>
    )
  }
  return (
    <section aria-labelledby={id} className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 id={id} className="text-[16px] leading-(--ds-lh-16) font-semibold text-text">{heading}</h3>
        <div className="flex flex-wrap items-center gap-2">{action}</div>
      </div>
      {body}
    </section>
  )
}
