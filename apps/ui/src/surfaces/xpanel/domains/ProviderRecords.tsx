import { Bdi, Button, Drawer, ErrorState, Skeleton, StatusBadge } from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { useI18n, type MessageValues } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { introOf, messageOf, mindsProxy, partsOf, serversOf, shortName, type ProviderRecords as Provider } from './provider-records.ts'
import { CopyTextButton, parseApiError } from './shared.tsx'
import './messages.ts'

/** Says when another server answers for a zone, and lists what its DNS provider needs, ready to send. */
export function ProviderRecords({ zone, open, onOpenChange }: {
  readonly zone: string
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
}) {
  const { locale, t } = useI18n()
  const say = (key: string, values?: MessageValues) => t(`xpanelDomains.providerRecords.${key}`, values)
  const { data, loading, error, reload } = useLiveResource(
    signal => apiGet<Provider>(`/api/dns/zones/${encodeURIComponent(zone)}/provider-records`, { signal }),
    { deps: [zone], topics: ['state'] },
  )
  const missing = data?.records.filter(set => set.when === 'now').length ?? 0
  const there = data?.records.filter(set => set.state === 'same').length ?? 0
  const parts = data ? partsOf(data) : []
  return (
    <>
      {data?.elsewhere && (
        <ErrorState
          tone="warn"
          title={say('title')}
          message={[
            say('body', { servers: serversOf(data, locale) }),
            missing > 0 && say('missing', { count: missing }),
            data.connected && say('connected'),
          ].filter(Boolean).join(' ')}
          action={<Button size="sm" onClick={() => onOpenChange(true)}>{say('show')}</Button>}
        />
      )}
      <Drawer
        open={open}
        onOpenChange={onOpenChange}
        title={say('drawer')}
        description={<Bdi className="font-mono wrap-anywhere">{zone}</Bdi>}
        footer={
          <>
            <Button onClick={() => void reload()} disabled={loading}>{say('again')}</Button>
            {data && parts.length > 0 && <CopyTextButton value={messageOf(data, say, locale)} label={say('copyAll')} size="md" variant="primary" />}
          </>
        }
      >
        {error ? (
          <ErrorState message={parseApiError(error, t('states.errorDefaultBody')).message} onRetry={() => void reload()} />
        ) : !data ? (
          <div className="space-y-4" aria-busy="true"><Skeleton heightClass="h-10" /><Skeleton heightClass="h-24" /><Skeleton heightClass="h-24" /></div>
        ) : (
          <div className="space-y-6">
            <div className="space-y-2 text-[14px] leading-(--ds-lh-14) text-text-2">
              <p>{introOf(data, say, locale)}</p>
              {parts.length > 0 && mindsProxy(data) && <p>{say('proxyNote')}</p>}
              {there > 0 && <p>{say(parts.length ? 'there' : 'allThere', { count: there })}</p>}
            </div>
            {parts.map(([part, sets]) => (
              <section key={part} className="space-y-2">
                <h3 className="text-[16px] leading-(--ds-lh-16) font-semibold">{say(`part.${part}`)}</h3>
                <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{say(`partNote.${part}`)}</p>
                <ul className="divide-y divide-line">
                  {sets.flatMap(set => set.records.map(({ priority, content }, index) => (
                    <li key={`${set.name} ${set.type} ${content}`} className="flex items-start gap-3 py-4">
                      <div className="min-w-0 flex-1 space-y-2">
                        <div className="flex flex-wrap items-center gap-2">
                          <StatusBadge tone="info" label={set.type} />
                          <Bdi className="font-mono font-medium wrap-anywhere">{shortName(set.name, data)}</Bdi>
                          {priority !== null && (
                            <span className="text-[13px] leading-(--ds-lh-13) text-text-2">
                              {say('priority')} <Bdi className="tabular-nums">{String(priority)}</Bdi>
                            </span>
                          )}
                        </div>
                        <Bdi className="block font-mono text-[13px] leading-(--ds-lh-13) wrap-anywhere">{content}</Bdi>
                        {index === 0 && set.published.length > 0 && (
                          <div className="text-[13px] leading-(--ds-lh-13) text-text-2">
                            {say('published')}:
                            {set.published.map(value => <Bdi key={value} className="block font-mono wrap-anywhere">{value}</Bdi>)}
                          </div>
                        )}
                      </div>
                      <CopyTextButton value={content} what={`${set.type} ${set.name}`} />
                    </li>
                  )))}
                </ul>
              </section>
            ))}
          </div>
        )}
      </Drawer>
    </>
  )
}
