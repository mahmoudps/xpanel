import { AlertTriangle } from 'lucide-react'
import { useId, type ReactNode } from 'react'
import { Button, IsolatedText } from '../../../../components/index.ts'
import { apiPost, apiPut } from '../../../../lib/api-client.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'
import type { WafHit } from './history.ts'
import type { Decision } from './waf.ts'

/** Two cards beside each other are read; more wait for them. */
const AT_ONCE = 2
/** An attack this recent still goes on. */
const RECENT_MS = 30 * 60_000

export interface DecisionsProps {
  readonly waiting: readonly Decision[]
  readonly sitesRevision: string | undefined
  readonly change: Change
  /** Keeps things as they are and does not ask again. */
  readonly onSettle: (id: string) => void
  readonly onLook: (hit: WafHit) => void
  readonly onAttacks: (address: string) => void
}

/** What needs a decision, each with its reason and the usual answers. Nothing stands here on a quiet day. */
export function Decisions({ waiting, sitesRevision, change, onSettle, onLook, onAttacks }: DecisionsProps) {
  const { t, formatNum } = useSecurityText()
  if (waiting.length === 0) return null
  const shown = waiting.slice(0, AT_ONCE)
  const more = waiting.length - shown.length
  return (
    <section className="space-y-3" aria-label={t('xwhmSecurity.protection.needsDecision')}>
      <div className={shown.length > 1 ? 'grid gap-6 @min-[44rem]/page:grid-cols-2' : undefined}>
        {shown.map(one => one.kind === 'visitor' ? (
          <Ask key={one.id} title={t('xwhmSecurity.protection.visitorStopped')} actions={<>
            <Button variant="primary" size="sm" disabled={!sitesRevision}
              onClick={() => void change(
                () => apiPut('/api/server/sec/waf/site', {
                  site: one.hit.site, rule: one.hit.rule, path: one.hit.path, remove: false, expectedRevision: sitesRevision,
                }),
                t('xwhmSecurity.protection.allowedOnPage'),
              )}>
              {t('xwhmSecurity.protection.allowOnPage')}
            </Button>
            <Button variant="secondary" size="sm" onClick={() => onSettle(one.id)}>{t('xwhmSecurity.protection.itIsAttack')}</Button>
            <Button variant="ghost" size="sm" onClick={() => onLook(one.hit)}>{t('xwhmSecurity.protection.seeWhy')}</Button>
          </>}>
            <IsolatedText tokens={[one.hit.site, one.hit.path, one.hit.address]} text={one.known
              ? t('xwhmSecurity.protection.visitorKnown', { count: one.hits, hits: formatNum(one.hits), page: one.hit.path, site: one.hit.site, address: one.hit.address })
              : t('xwhmSecurity.protection.visitorSeveral', { count: one.hits, hits: formatNum(one.hits), page: one.hit.path, site: one.hit.site, visitors: formatNum(one.visitors) })} />
          </Ask>
        ) : (
          <Ask key={one.id}
            title={one.sites > 1 ? t('xwhmSecurity.protection.attacksSites', { count: one.sites }) : t('xwhmSecurity.protection.attacksOn')}
            actions={<>
              <Button variant="primary" size="sm"
                onClick={() => void change(
                  () => apiPost('/api/firewall/bans', { addresses: [one.address], hours: 24 }),
                  t('xwhmSecurity.protection.blockedForDay', { address: one.address }),
                )}>
                {t('xwhmSecurity.protection.blockForDay')}
              </Button>
              <Button variant="secondary" size="sm" onClick={() => onSettle(one.id)}>{t('xwhmSecurity.protection.ignore')}</Button>
              <Button variant="ghost" size="sm" onClick={() => onAttacks(one.address)}>{t('xwhmSecurity.protection.showAttacks')}</Button>
            </>}>
            <IsolatedText tokens={[one.address]} text={Date.now() - Date.parse(one.last) < RECENT_MS
              ? t('xwhmSecurity.protection.addressGoesOn', { address: one.address, count: one.hits, hits: formatNum(one.hits) })
              : t('xwhmSecurity.protection.addressAttacked', { address: one.address, count: one.hits, hits: formatNum(one.hits) })} />
          </Ask>
        ))}
      </div>
      {more > 0 && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.moreDecisions', { count: more })}</p>}
    </section>
  )
}

function Ask({ title, actions, children }: { readonly title: string; readonly actions: ReactNode; readonly children: ReactNode }) {
  const id = useId()
  return (
    <section className="ds-card ds-ask" aria-labelledby={id}>
      <span className="ds-ask__sign" aria-hidden="true"><AlertTriangle className="size-4" /></span>
      <h2 id={id}>{title}</h2>
      <p>{children}</p>
      <div className="ds-ask__do">{actions}</div>
    </section>
  )
}
