import { Cookie, Plus, RotateCcw } from 'lucide-react'
import { useId, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardHeader, Field, Form, Input, Skeleton, StatusBadge, Switch,
} from '../../../../components/index.ts'
import { apiGet, apiPut } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { useSecurityText } from '../i18n.ts'
import { AiCrawlerNames } from '../../../AiCrawlers.tsx'
import '../messages.ts'
import type { Change } from './firewall.ts'
import type { CookiesView } from './site.ts'
import { isField, type Exception, type SitesView } from './waf.ts'

interface SiteCardProps {
  readonly site: string
  readonly sites: SitesView
  readonly change: Change
}

export const saveSite = (site: string, sites: SitesView, body: object) =>
  apiPut('/api/server/sec/waf/site', { site, ...body, expectedRevision: sites.revision })

/** The rules a site does without, each with the way back, and a form for one more. */
export function ExceptionsCard({ site, sites, change, exceptions, locked }: SiteCardProps & {
  readonly exceptions: readonly Exception[]
  readonly locked: boolean
}) {
  const { t } = useSecurityText()
  const id = useId()
  const [adding, setAdding] = useState(false)
  const [values, setValues] = useState({ rule: '', path: '', field: '' })
  const [busy, setBusy] = useState(false)
  const wrong = {
    rule: /^[1-9]\d{0,8}$/.test(values.rule) ? null : t('xwhmSecurity.protection.ruleNumberNeeded'),
    path: !values.path || /^\/[^\s"'`;{}\\]*$/.test(values.path) ? null : t('xwhmSecurity.protection.pathWrong'),
    field: !values.field || isField(values.field) ? null : t('xwhmSecurity.protection.fieldWrong'),
  }
  const close = () => {
    setAdding(false)
    setValues({ rule: '', path: '', field: '' })
  }
  const add = async () => {
    setBusy(true)
    const done = await change(
      () => saveSite(site, sites, { rule: Number(values.rule), ...(values.path && { path: values.path }), ...(values.field && { field: values.field }) }),
      t('xwhmSecurity.protection.exceptionAdded'),
    )
    setBusy(false)
    if (done) close()
  }
  const field = (name: keyof typeof values, label: string, hint: string, placeholder: string) => (
    <Field label={label} hint={hint} problem={wrong[name]} required={name === 'rule'}>
      {({ id: input }) => (
        <Input id={input} technicalLtr value={values[name]} placeholder={placeholder}
          inputMode={name === 'rule' ? 'numeric' : undefined} maxLength={name === 'rule' ? 9 : 200}
          onChange={event => setValues({ ...values, [name]: event.target.value.trim() })} />
      )}
    </Field>
  )
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.exceptions')} subtitle={t('xwhmSecurity.protection.exceptionsHint')}
        actions={!adding && (
          <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<Plus className="size-4" aria-hidden="true" />} onClick={() => setAdding(true)}>
            {t('xwhmSecurity.protection.addException')}
          </Button>
        )} />
      <CardBody>
        {adding && (
          <Form id={id} className="ds-form mb-4 border-b border-line pb-6" onSubmit={event => { event.preventDefault(); void add() }}>
            {field('rule', t('xwhmSecurity.protection.ruleNumber'), t('xwhmSecurity.protection.ruleNumberHint'), '942100')}
            {field('path', t('xwhmSecurity.protection.onlyOnPage'), t('xwhmSecurity.protection.onlyOnPageHint'), '/checkout')}
            {field('field', t('xwhmSecurity.protection.onlyInField'), t('xwhmSecurity.protection.onlyInFieldHint'), 'ARGS:comment')}
            <div className="flex flex-wrap gap-2">
              <Button variant="primary" type="submit" loading={busy} disabled={locked}>{t('xwhmSecurity.protection.addException')}</Button>
              <Button variant="secondary" disabled={busy} onClick={close}>{t('common.cancel')}</Button>
            </div>
          </Form>
        )}
        {exceptions.length === 0
          ? !adding && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.everyRuleHolds')}</p>
          : (
            <ul className="divide-y divide-line">
              {exceptions.map(one => (
                <li key={`${one.rule} ${one.path ?? ''} ${one.field ?? ''}`} className="flex items-center gap-4 py-3 first:pt-0 last:pb-0">
                  <div className="min-w-0 flex-1 space-y-1">
                    <p className="font-medium text-text">{t('xwhmSecurity.protection.ruleNumber')} <Bdi className="font-mono">{String(one.rule)}</Bdi></p>
                    <p className="text-[13px] leading-(--ds-lh-13) text-text-2 wrap-anywhere">
                      {one.path ? <Bdi className="font-mono">{one.path}</Bdi> : t('xwhmSecurity.protection.wholeWebsite')}
                      {one.field && <> · <Bdi className="font-mono">{one.field}</Bdi></>}
                    </p>
                  </div>
                  <Button variant="secondary" size="sm" disabled={locked} leadingIcon={<RotateCcw className="size-4" aria-hidden="true" />}
                    onClick={() => void change(() => saveSite(site, sites, { ...one, remove: true }), t('xwhmSecurity.protection.ruleBack'))}>
                    {t('xwhmSecurity.protection.putBack')}
                  </Button>
                </li>
              ))}
            </ul>
          )}
      </CardBody>
    </Card>
  )
}

/** Whether the cookies of a site are guarded, and how those of its start page come now. */
export function CookiesCard({ site, sites, change, own, available }: SiteCardProps & {
  /** The choice of the site; undefined where it does what every site does. */
  readonly own: boolean | undefined
  readonly available: boolean
}) {
  const { t } = useSecurityText()
  const [busy, setBusy] = useState(false)
  const seen = useLiveResource(signal => apiGet<CookiesView>(`/api/server/sec/site-cookies?site=${encodeURIComponent(site)}`, { signal }))
  const usual = sites.policy?.cookies ?? false
  const on = available && (own ?? usual)
  const save = async (cookies: 'on' | 'off' | 'server') => {
    setBusy(true)
    await change(() => saveSite(site, sites, { cookies }), t('xwhmSecurity.protection.cookiesSaved'))
    await seen.reload()
    setBusy(false)
  }
  const { data } = seen
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.cookies')} subtitle={t('xwhmSecurity.protection.cookiesHint')} />
      <CardBody className="space-y-4">
        <Switch checked={on} disabled={!available || busy} onCheckedChange={next => void save(next ? 'on' : 'off')}
          label={t('xwhmSecurity.protection.guardCookies')}
          description={available ? t('xwhmSecurity.protection.guardCookiesHint') : t('xwhmSecurity.protection.cookiesUnavailable')} />
        {available && own !== undefined && (
          <button type="button" className="ds-range__back" disabled={busy} onClick={() => void save('server')}>
            <RotateCcw className="size-3.5" aria-hidden="true" />{t('xwhmSecurity.protection.likeEveryWebsite')}
          </button>
        )}
        <div className="border-t border-line pt-4">
          <h3 className="mb-2 text-[14px] leading-(--ds-lh-14) font-semibold text-text">{t('xwhmSecurity.protection.cookiesOfStartPage')}</h3>
          {!data ? <Skeleton heightClass="h-16" />
            : data.state === 'unavailable' ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.siteDidNotAnswer')}</p>
            : data.cookies.length === 0 ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.noCookies')}</p>
            : (
              <ul className="divide-y divide-line">
                {data.cookies.map(cookie => (
                  <li key={cookie.name} className="flex flex-wrap items-center gap-x-4 gap-y-2 py-3 first:pt-0 last:pb-0">
                    <span className="flex min-w-0 grow basis-32 items-center gap-2">
                      <Cookie className="size-4 shrink-0 text-muted" aria-hidden="true" />
                      <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) text-text wrap-anywhere">{cookie.name}</Bdi>
                    </span>
                    <span className="flex flex-wrap gap-2">
                      <StatusBadge tone={cookie.httpOnly ? 'ok' : 'neutral'} label={cookie.httpOnly ? t('xwhmSecurity.protection.hiddenFromScripts') : t('xwhmSecurity.protection.seenByScripts')} />
                      <StatusBadge tone={cookie.secure ? 'ok' : 'neutral'} label={cookie.secure ? t('xwhmSecurity.protection.onlyHttps') : t('xwhmSecurity.protection.httpToo')} />
                    </span>
                  </li>
                ))}
              </ul>
            )}
        </div>
      </CardBody>
    </Card>
  )
}

/** Whether AI crawlers read a site, and who they are. */
export function CrawlersCard({ site, sites, change, own }: SiteCardProps & {
  /** The choice of the site; undefined where it does what every site does. */
  readonly own: boolean | undefined
}) {
  const { t } = useSecurityText()
  const [busy, setBusy] = useState(false)
  const save = async (aiCrawlers: 'block' | 'allow' | 'server') => {
    setBusy(true)
    await change(() => saveSite(site, sites, { aiCrawlers }), t('xwhmSecurity.protection.crawlersSaved'))
    setBusy(false)
  }
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.crawlers')} subtitle={t('xwhmSecurity.protection.crawlersHint')} />
      <CardBody className="@container/crawlers space-y-4">
        <Switch checked={own ?? sites.policy?.blockAiCrawlers ?? false} disabled={busy} onCheckedChange={next => void save(next ? 'block' : 'allow')}
          label={t('xwhmSecurity.protection.blockCrawlers')} description={t('xwhmSecurity.protection.blockCrawlersHint')} />
        {own !== undefined && (
          <button type="button" className="ds-range__back" disabled={busy} onClick={() => void save('server')}>
            <RotateCcw className="size-3.5" aria-hidden="true" />{t('xwhmSecurity.protection.likeEveryWebsite')}
          </button>
        )}
        <div className="border-t border-line pt-4"><AiCrawlerNames list={sites.aiCrawlers} /></div>
      </CardBody>
    </Card>
  )
}

/** What every website without a choice of its own does. */
export function EveryWebsite({ sites, cookiesAvailable, locked, change }: {
  readonly sites: SitesView
  readonly cookiesAvailable: boolean
  readonly locked: boolean
  readonly change: Change
}) {
  const { t } = useSecurityText()
  const [busy, setBusy] = useState(false)
  const save = async (body: object, done: string) => {
    setBusy(true)
    await change(() => apiPut('/api/server/sec/waf/site', { ...body, expectedRevision: sites.revision }), done)
    setBusy(false)
  }
  return (
    <Card>
      <h2 className="mb-2 text-[16px] leading-(--ds-lh-16) font-semibold text-text">{t('xwhmSecurity.protection.everyWithoutChoice')}</h2>
      <div className="grid items-start gap-x-12 gap-y-4 @min-[44rem]/page:grid-cols-2">
        <Switch checked={sites.policy?.adaptive ?? false} disabled={locked || busy} label={t('xwhmSecurity.protection.adaptiveForAll')}
          description={t('xwhmSecurity.protection.adaptiveForAllHint')}
          onCheckedChange={on => void save({ level: on ? 'adaptive' : 'server' }, t('xwhmSecurity.protection.everySaved'))} />
        <Switch checked={cookiesAvailable && (sites.policy?.cookies ?? false)} disabled={!cookiesAvailable || busy} label={t('xwhmSecurity.protection.cookiesForAll')}
          description={cookiesAvailable ? t('xwhmSecurity.protection.guardCookiesHint') : t('xwhmSecurity.protection.cookiesUnavailable')}
          onCheckedChange={on => void save({ cookies: on ? 'on' : 'off' }, t('xwhmSecurity.protection.everySaved'))} />
        <Switch checked={sites.policy?.blockAiCrawlers ?? false} disabled={busy} label={t('xwhmSecurity.protection.blockCrawlers')}
          description={t('xwhmSecurity.protection.blockCrawlersHint')}
          onCheckedChange={on => void save({ aiCrawlers: on ? 'block' : 'allow' }, t('xwhmSecurity.protection.everySaved'))} />
      </div>
    </Card>
  )
}
