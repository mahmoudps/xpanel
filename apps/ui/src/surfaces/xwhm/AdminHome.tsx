import { useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../components/Card.tsx'
import { Dialog } from '../../components/Dialog.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Input } from '../../components/Input.tsx'
import { Switch } from '../../components/Switch.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiGet, apiPut } from '../../lib/api-client.ts'
import { useAuth } from '../../lib/auth-context.tsx'
import { formatNumber } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { useLiveResource } from '../../lib/live-resource.ts'
import type { RoutePageDef } from '../../lib/types.ts'
import { getSurfaceManifest } from '../manifests.ts'

const FAVORITES = '/api/admin/favorites'
const MAX_FAVORITES = 24

type PanelProps = {
  readonly id: string
  readonly title: string
  readonly actions?: ReactNode
  /** The content shares the title's row. */
  readonly inline?: boolean
  readonly children: ReactNode
}

/** The tools-grid panel and the standard card hold the same content. */
function ToolsPanel({ id, title, actions, inline = false, children }: PanelProps) {
  return (
    <section className="tg-panel" aria-labelledby={id}>
      <div className="tg-panel__head">
        <h2 id={id} className="tg-panel__title">{title}</h2>
        {inline && <div className="min-w-0 grow basis-32">{children}</div>}
        {actions}
      </div>
      {!inline && children}
    </section>
  )
}

function CardPanel({ title, actions, inline = false, children }: PanelProps) {
  if (inline) {
    return (
      <Card className="ds-card--row">
        <h2 className="text-[16px] leading-[24px] font-semibold text-text">{title}</h2>
        <div className="min-w-0 grow basis-32">{children}</div>
        {actions}
      </Card>
    )
  }
  return <Card><CardHeader title={title} actions={actions} /><CardBody>{children}</CardBody></Card>
}

const LINKS = 'flex flex-wrap gap-x-4 gap-y-2'
const LINK = 'inline-flex min-h-10 items-center font-medium text-accent'

/** A panel of the home whose read failed. */
function Unread({ Panel, id, title, error, onRetry }: {
  readonly Panel: (props: PanelProps) => ReactNode
  readonly id: string
  readonly title: string
  readonly error: unknown
  readonly onRetry: () => Promise<unknown>
}) {
  const { t } = useI18n()
  return (
    <Panel id={id} title={title}>
      <ErrorState message={error instanceof ApiError ? error.message : t('states.errorDefaultBody')} onRetry={() => void onRetry()} />
    </Panel>
  )
}

function Favorites({ Panel }: { readonly Panel: (props: PanelProps) => ReactNode }) {
  const { locale, t, tPage } = useI18n()
  const { canAccessPage } = useAuth()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(signal => apiGet<{ routes: readonly string[] }>(FAVORITES, { signal }))
  const [draft, setDraft] = useState<readonly string[] | null>(null)
  const [query, setQuery] = useState('')
  const [busy, setBusy] = useState(false)
  if (!data && error) return <Unread Panel={Panel} id="home-favorites" title={t('adminHome.favourites')} error={error} onRetry={reload} />

  const pages = getSurfaceManifest('xwhm').sections.flatMap(section => section.pages).filter(canAccessPage)
  const byRoute = new Map(pages.map(page => [page.route, page]))
  const name = (page: RoutePageDef) => tPage('xwhm', page.id, page.name)
  const saved = (data?.routes ?? []).flatMap(route => byRoute.get(route) ?? [])
  const needle = query.trim().toLowerCase()
  const listed = pages.filter(page => !needle || name(page).toLowerCase().includes(needle))

  const save = async () => {
    if (!draft || busy) return
    setBusy(true)
    try {
      await apiPut(FAVORITES, { routes: draft })
      setDraft(null)
      await reload()
    } catch (err) {
      pushToast({ tone: 'bad', title: err instanceof ApiError ? err.message : t('states.errorDefaultBody') })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Panel
      id="home-favorites"
      inline
      title={t('adminHome.favourites')}
      actions={<Button size="sm" variant="secondary" disabled={!data} onClick={() => { setQuery(''); setDraft(saved.map(page => page.route)) }}>{t('common.edit')}</Button>}
    >
      {saved.length > 0
        ? <ul className={LINKS}>{saved.map(page => <li key={page.route}><Link className={LINK} to={page.route}>{name(page)}</Link></li>)}</ul>
        // The text holds its place while the list is read, so the tools below never move.
        : <p className={`flex min-h-10 items-center text-[13px] leading-(--ds-lh-13) text-muted ${data ? '' : 'invisible'}`}>{t('adminHome.favouritesHint')}</p>}
      <Dialog
        open={draft !== null}
        onOpenChange={(open) => { if (!open) setDraft(null) }}
        busy={busy}
        title={t('adminHome.favouritePages')}
        description={<Bdi>{formatNumber(draft?.length ?? 0, locale)} / {formatNumber(MAX_FAVORITES, locale)}</Bdi>}
        footer={
          <>
            <Button variant="secondary" disabled={busy} onClick={() => setDraft(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={busy} onClick={() => void save()}>{t('common.save')}</Button>
          </>
        }
      >
        {draft && (
          <div className="space-y-4">
            <Input type="search" aria-label={t('common.search')} placeholder={t('common.search')} value={query} onChange={event => setQuery(event.target.value)} />
            <div className="grid max-h-80 grid-cols-1 gap-x-6 gap-y-2 overflow-y-auto pe-2 sm:grid-cols-2">
              {listed.map((page) => {
                const on = draft.includes(page.route)
                return (
                  <Switch
                    key={page.route}
                    label={name(page)}
                    checked={on}
                    disabled={!on && draft.length >= MAX_FAVORITES}
                    onCheckedChange={next => setDraft(next ? [...draft, page.route] : draft.filter(route => route !== page.route))}
                  />
                )
              })}
            </div>
          </div>
        )}
      </Dialog>
    </Panel>
  )
}

/** What an administrator keeps at hand on the xWHM home. */
export default function AdminHome({ layout }: { readonly layout: 'tools' | 'cards' }) {
  const { t } = useI18n()
  const { principal, me } = useAuth()
  const Panel = layout === 'tools' ? ToolsPanel : CardPanel
  const apps = me?.applications ?? []
  return (
    <>
      {principal?.kind === 'root' && <Favorites Panel={Panel} />}
      {apps.length > 0 && (
        <Panel id="home-applications" title={t('adminHome.applications')}>
          <ul className={LINKS}>
            {apps.map(app => <li key={app.name}><a className={LINK} href={app.url} target="_blank" rel="noopener noreferrer" dir="auto">{app.label}</a></li>)}
          </ul>
        </Panel>
      )}
    </>
  )
}
