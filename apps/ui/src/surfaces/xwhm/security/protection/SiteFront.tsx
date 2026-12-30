import { Check, CloudCog, HelpCircle, TriangleAlert } from 'lucide-react'
import { useState } from 'react'
import { useNavigate } from 'react-router'
import {
  Bdi, Button, Card, CardBody, CardFooter, CardHeader, ConfirmDialog, DateCell, ErrorState, IsolatedText, Skeleton, StatusBadge, Switch,
} from '../../../../components/index.ts'
import { apiPost } from '../../../../lib/api-client.ts'
import type { LiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'
import { useNames } from './names.ts'
import type { FrontCheck, FrontView } from './site.ts'

const SHOWN_EVENTS = 5

const useFrontNames = () => {
  const { t } = useSecurityText()
  const checks: Readonly<Record<FrontCheck, readonly [string, string]>> = {
    proxied: [t('xwhmSecurity.protection.checkProxied'), t('xwhmSecurity.protection.checkProxiedHint')],
    ssl: [t('xwhmSecurity.protection.checkSsl'), t('xwhmSecurity.protection.checkSslHint')],
    always_use_https: [t('xwhmSecurity.protection.checkHttps'), t('xwhmSecurity.protection.checkHttpsHint')],
    min_tls_version: [t('xwhmSecurity.protection.checkTls'), t('xwhmSecurity.protection.checkTlsHint')],
    browser_check: [t('xwhmSecurity.protection.checkBrowser'), t('xwhmSecurity.protection.checkBrowserHint')],
    security_level: [t('xwhmSecurity.protection.checkLevel'), t('xwhmSecurity.protection.checkLevelHint')],
  }
  const reasons: Readonly<Record<string, string>> = {
    token_rights: t('xwhmSecurity.protection.tokenRights'),
    token_unavailable: t('xwhmSecurity.protection.tokenGone'),
    no_account: t('xwhmSecurity.protection.tokenGone'),
    provider_unreachable: t('xwhmSecurity.protection.cloudflareSilent'),
  }
  return { checks, reason: (reason: string) => reasons[reason] ?? t('xwhmSecurity.protection.cloudflareRefused') }
}

/** The protection of a site at Cloudflare and here as one: connected with one button, and put back with another. */
export function FrontCard({ site, front: { data, error, reload }, change, onChanged }: {
  readonly site: string
  readonly front: Pick<LiveResource<FrontView>, 'data' | 'error' | 'reload'>
  readonly change: Change
  readonly onChanged: () => void
}) {
  const { t, locale, formatNum, formatTs } = useSecurityText()
  const navigate = useNavigate()
  const names = useNames()
  const words = useFrontNames()
  const [busy, setBusy] = useState<string | null>(null)
  const [leaving, setLeaving] = useState(false)
  const send = async (what: string, body: object, done: string, mark = what) => {
    setBusy(mark)
    const ok = await change(() => apiPost(`/api/server/sec/cloudflare-waf/${what}`, { site, ...body }), done)
    await reload()
    if (ok) onChanged()
    setBusy(null)
    return ok
  }
  const connected = data?.state === 'connected'
  const badge = !data || data.state === 'no_account' || data.state === 'no_zone' ? null
    : data.reason || data.blocking?.error ? <StatusBadge tone="bad" label={t('xwhmSecurity.protection.needsAttention')} />
    : connected ? <StatusBadge tone="ok" label={t('xwhmSecurity.protection.connected')} />
    : <StatusBadge tone="neutral" label={t('xwhmSecurity.protection.notConnected')} />
  const accounts = () => navigate('/whm/dns/providers')
  const elsewhere = data?.elsewhere ?? []
  const events = data?.events

  return (
    <Card>
      <CardHeader title="Cloudflare" actions={badge}
        subtitle={data?.zone ? <IsolatedText tokens={[data.zone]} text={t('xwhmSecurity.protection.inZone', { zone: data.zone })} /> : t('xwhmSecurity.protection.cloudflareHint')} />
      <CardBody className="space-y-6">
        {error && !data ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : !data ? <Skeleton heightClass="h-48" /> : <>
          {data.state === 'no_account' && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.noCloudflareAccount')}</p>}
          {data.state === 'no_zone' && <p className="text-[14px] leading-(--ds-lh-14) text-text-2"><IsolatedText tokens={[site]} text={t('xwhmSecurity.protection.noCloudflareZone', { site })} /></p>}
          {(data.reason ?? data.blocking?.error) && (
            <p role="status" className="rounded-control border border-line bg-subtle px-4 py-3 text-[14px] leading-(--ds-lh-14) text-bad">
              {words.reason(data.reason ?? data.blocking!.error!)}
            </p>
          )}
          {data.state === 'found' && !data.reason && (
            <ul className="space-y-3 text-[14px] leading-(--ds-lh-14) text-text">
              {[
                t('xwhmSecurity.protection.connectBlocks'), t('xwhmSecurity.protection.connectAttack'), t('xwhmSecurity.protection.connectAddress'),
                elsewhere.length > 0 ? t('xwhmSecurity.protection.connectKeeps') : t('xwhmSecurity.protection.connectSettings'),
              ].map(line => (
                <li key={line} className="flex gap-3"><Check className="mt-0.5 size-4 shrink-0 text-ok" aria-hidden="true" /><span>{line}</span></li>
              ))}
            </ul>
          )}
          {data.blocking && (
            <dl className="grid grid-cols-2 gap-4">
              {[
                [t('xwhmSecurity.protection.addressesThere'), formatNum(data.blocking.addresses)],
                [t('xwhmSecurity.protection.countriesThere'), formatNum(data.blocking.countries)],
              ].map(([name, value]) => (
                <div key={name} className="min-w-0 space-y-2">
                  <dt className="text-[13px] leading-(--ds-lh-13) text-text-2">{name}</dt>
                  <dd className="text-[20px] leading-(--ds-lh-20) font-bold tabular-nums text-text">{value}</dd>
                </div>
              ))}
              {data.blocking.leftOut > 0 && (
                <p className="col-span-full text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.leftOut', { count: data.blocking.leftOut })}</p>
              )}
            </dl>
          )}
          {data.checks && (
            <section>
              <h3 className="mb-2 text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('xwhmSecurity.protection.checksAtCloudflare')}</h3>
              {elsewhere.length > 0 && (
                <p className="mb-2 text-[13px] leading-(--ds-lh-13) text-warn">
                  <IsolatedText tokens={elsewhere} text={t('xwhmSecurity.protection.zoneElsewhere', { count: elsewhere.length, names: elsewhere.slice(0, 3).join(', ') })} />
                </p>
              )}
              <ul className="divide-y divide-line">
                {data.checks.map(check => (
                  <li key={check.id} className="flex items-start gap-3 py-3 last:pb-0">
                    <span className={`mt-0.5 shrink-0 ${check.state === 'good' ? 'text-ok' : check.state === 'unknown' ? 'text-muted' : 'text-warn'}`}>
                      {check.state === 'good' ? <Check className="size-4" aria-hidden="true" />
                        : check.state === 'unknown' ? <HelpCircle className="size-4" aria-hidden="true" /> : <TriangleAlert className="size-4" aria-hidden="true" />}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block text-[14px] leading-(--ds-lh-14) font-medium text-text">
                        {words.checks[check.id][0]}
                        <span className="sr-only"> · {check.state === 'good' ? t('xwhmSecurity.protection.checkGood') : check.state === 'unknown' ? t('xwhmSecurity.protection.checkUnknown') : t('xwhmSecurity.protection.checkWeak')}</span>
                      </span>
                      {check.state !== 'good' && (
                        <span className="mt-1 block text-[13px] leading-(--ds-lh-13) text-text-2">
                          {check.state === 'unknown' ? t('xwhmSecurity.protection.checkUnknown') : check.state === 'missing' ? t('xwhmSecurity.protection.noRecord') : words.checks[check.id][1]}
                        </span>
                      )}
                    </span>
                    {connected && check.state === 'weak' && (
                      <Button variant="secondary" size="sm" loading={busy === check.id} disabled={busy !== null}
                        aria-label={t('xwhmSecurity.protection.fixNamed', { name: words.checks[check.id][0] })}
                        onClick={() => void send('fix', { check: check.id }, t('xwhmSecurity.protection.fixed'), check.id)}>
                        {t('xwhmSecurity.protection.fix')}
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
            </section>
          )}
          {connected && (
            <Switch className="border-t border-line pt-4" checked={data.only ?? false} disabled={busy !== null || (!data.only && !data.proxied)}
              label={t('xwhmSecurity.protection.onlyThrough')}
              description={data.only || data.proxied ? t('xwhmSecurity.protection.onlyThroughHint') : t('xwhmSecurity.protection.onlyThroughWaits')}
              onCheckedChange={on => void send('only', { on }, t('xwhmSecurity.protection.onlyThroughSaved'))} />
          )}
          {connected && events && (
            <section className="border-t border-line pt-4">
              <h3 className="mb-2 text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('xwhmSecurity.protection.stoppedThere')}</h3>
              {events.state === 'unavailable' ? <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.eventsNeedRight')}</p>
                : events.count === 0 ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.nothingThere')}</p>
                : <>
                  <p className="text-[14px] leading-(--ds-lh-14) text-text-2">
                    {events.more ? t('xwhmSecurity.protection.eventsAtLeast', { count: events.count ?? 0 }) : t('xwhmSecurity.protection.eventsCount', { count: events.count ?? 0 })}
                  </p>
                  <ul className="mt-2 divide-y divide-line">
                    {events.rows?.slice(0, SHOWN_EVENTS).map(row => (
                      <li key={`${row.at} ${row.address} ${row.path}`} className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1 py-2 text-[13px] leading-(--ds-lh-13)">
                        <span className="min-w-0 text-text wrap-anywhere"><Bdi className="font-mono">{row.address}</Bdi> · {names.country(row.country)}</span>
                        <DateCell>{formatTs(row.at)}</DateCell>
                        <Bdi className="basis-full font-mono text-text-2 wrap-anywhere">{row.path}</Bdi>
                      </li>
                    ))}
                  </ul>
                </>}
            </section>
          )}
        </>}
      </CardBody>
      {data && (
        <CardFooter>
          {data.state === 'no_account' || data.state === 'no_zone' || data.reason === 'token_rights' || data.blocking?.error === 'token_rights'
            ? <Button variant={data.state === 'no_account' ? 'primary' : 'secondary'} onClick={accounts}>
                {data.state === 'no_account' ? t('xwhmSecurity.protection.addCloudflareAccount') : t('xwhmSecurity.protection.cloudflareAccounts')}
              </Button> : null}
          {data.state === 'found' && !data.reason && (
            <Button variant="primary" loading={busy === 'connect'} disabled={busy !== null || data.active === false}
              leadingIcon={<CloudCog className="size-4" aria-hidden="true" />}
              onClick={() => void send('connect', {}, t('xwhmSecurity.protection.connectedNow'))}>
              {t('xwhmSecurity.protection.connect')}
            </Button>
          )}
          {connected && (
            <Button variant="ghost" disabled={busy !== null} onClick={() => setLeaving(true)}>{t('xwhmSecurity.protection.disconnect')}</Button>
          )}
        </CardFooter>
      )}
      <ConfirmDialog open={leaving} onOpenChange={setLeaving} destructive reversible title={t('xwhmSecurity.protection.disconnectTitle')}
        description={t('xwhmSecurity.protection.disconnectHint')} targetLabel={data?.zone ?? site} confirmLabel={t('xwhmSecurity.protection.disconnect')}
        onConfirm={async () => { await send('disconnect', {}, t('xwhmSecurity.protection.disconnectedNow')) }} />
    </Card>
  )
}
