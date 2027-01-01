import { BellRing, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Bdi, IsolatedText } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPost } from '../../lib/api-client.ts'
import { formatDateTime } from '../../lib/formatters.ts'
import { loadNamespace, useI18n } from '../../lib/i18n.tsx'
import { PushRefused, pushObstacle, subscribeBrowser, type BrowserSubscription, type PushObstacle } from './browser-push.ts'
import type { AlertChannel, ChannelBrowser } from './types.ts'

await loadNamespace('alertChannels')

const browsersOf = (c: AlertChannel | null): readonly ChannelBrowser[] => (c?.type === 'browser' ? c.settings.browsers : [])

/**
 * The browsers of a browser channel: this one is added and any of them removed at once. A channel
 * that is not saved yet keeps this browser in `pending`, for the save to add.
 */
export function ChannelBrowsers({ base, channel, pending, onPending, onChanged }: {
  readonly base: string
  readonly channel: AlertChannel | null
  readonly pending: BrowserSubscription | null
  readonly onPending: (browser: BrowserSubscription | null) => void
  readonly onChanged: () => void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [browsers, setBrowsers] = useState(() => browsersOf(channel))
  const [obstacle, setObstacle] = useState<PushObstacle | null>(() => (typeof window === 'undefined' ? null : pushObstacle()))
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  // An iPhone or iPad opens the panel from the home screen as an app, which may notify, only when the page says so.
  useEffect(() => {
    if (obstacle !== 'homeScreen') return
    const link = Object.assign(document.createElement('link'), { rel: 'manifest', href: '/alert-app.json', crossOrigin: 'use-credentials' })
    document.head.append(link)
    return () => link.remove()
  }, [obstacle])

  const act = async (what: string, failed: string, run: () => Promise<void>) => {
    setBusy(what)
    setError(null)
    try {
      await run()
    } catch (err) {
      if (err instanceof PushRefused) setObstacle(err.obstacle)
      else setError(`${failed}: ${err instanceof ApiError ? err.message : t('states.errorDefaultBody')}`)
    } finally {
      setBusy(null)
    }
  }

  const show = (saved: AlertChannel) => {
    setBrowsers(browsersOf(saved))
    onChanged()
  }

  const add = () => act('add', t('alertChannels.browsers.addFailed'), async () => {
    const browser = await subscribeBrowser(async () => (await apiGet<{ publicKey: string }>(`${base}/push-key`)).publicKey)
    setObstacle(null)
    if (!channel) {
      onPending(browser)
      return
    }
    const res = await apiPost<{ channel: AlertChannel }>(`${base}/channels/${encodeURIComponent(channel.id)}/browsers`, browser)
    pushToast({ tone: 'ok', title: t('alertChannels.browsers.added', { name: browser.label }) })
    show(res.channel)
  })

  const remove = (browser: ChannelBrowser) => act(browser.id, t('alertChannels.browsers.removeFailed'), async () => {
    const res = await apiDelete<{ channel: AlertChannel }>(`${base}/browsers/${encodeURIComponent(browser.id)}`)
    pushToast({ tone: 'ok', title: t('alertChannels.browsers.removed', { name: browser.label }) })
    show(res.channel)
  })

  const rows = [
    ...browsers.map(b => {
      const date = formatDateTime(b.addedAt, locale)
      return {
        id: b.id, label: b.label, tokens: [date, b.addedBy],
        note: t('alertChannels.browsers.addedAt', { date, who: b.addedBy }),
        remove: () => void remove(b),
      }
    }),
    ...(pending ? [{ id: 'pending', label: pending.label, tokens: [], note: t('alertChannels.browsers.pending'), remove: () => onPending(null) }] : []),
  ]
  const stopped = obstacle !== null && obstacle !== 'dismissed' && obstacle !== 'refused'

  return (
    <fieldset className="flex min-w-0 flex-col gap-4">
      <legend className="mb-2 font-medium text-text">{t('alertChannels.browsers.title')}</legend>
      {rows.length === 0 ? <p className="text-sm text-muted">{t('alertChannels.browsers.empty')}</p> : (
        <ul className="flex flex-col gap-4">
          {rows.map(row => (
            <li key={row.id} className="flex items-center gap-4">
              <div className="flex min-w-0 grow flex-col gap-1">
                <span className="text-text"><Bdi>{row.label}</Bdi></span>
                <span className="text-sm text-muted"><IsolatedText text={row.note} tokens={row.tokens} /></span>
              </div>
              <Button size="sm" variant="ghost" leadingIcon={<X className="size-4" aria-hidden="true" />}
                aria-label={t('alertChannels.browsers.removeNamed', { name: row.label })}
                loading={busy === row.id} disabled={busy !== null} onClick={row.remove}>
                {t('alertChannels.browsers.remove')}
              </Button>
            </li>
          ))}
        </ul>
      )}
      {obstacle ? (
        <div role="status"><ErrorState tone="warn" title={t(`alertChannels.cannot.${obstacle}`)} /></div>
      ) : null}
      {error ? <p className="text-sm text-bad" role="alert">{error}</p> : null}
      {pending || stopped ? null : (
        <Button className="self-start" variant="secondary" leadingIcon={<BellRing className="size-4" aria-hidden="true" />}
          loading={busy === 'add'} disabled={busy !== null} onClick={() => void add()}>
          {t('alertChannels.browsers.add')}
        </Button>
      )}
    </fieldset>
  )
}
