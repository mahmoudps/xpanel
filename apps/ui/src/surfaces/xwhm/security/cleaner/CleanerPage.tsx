import { FileCode, Moon, ScanSearch } from 'lucide-react'
import { useCallback, useState } from 'react'
import { useSearchParams } from 'react-router'
import { Bdi, Button, Card, Columns, Dialog, ErrorState, Skeleton, StatusBadge, Switch } from '../../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../../lib/api-client.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { AtWork } from '../protection/AtWork.tsx'
import { useChange } from '../protection/change.ts'
import { SecurityPageShell } from '../shared.tsx'
import type { WorkspacePageProps } from '../types.ts'
import { counted, inOrder, type CleanerView, type SiteFiles } from './cleaner.ts'
import { OwnRules } from './OwnRules.tsx'
import { SiteCard } from './SiteCard.tsx'
import { TraceCard } from './TraceCard.tsx'
import { FoundChart, WebsiteMap } from './Websites.tsx'

const PATH = '/api/server/sec/cleaner'

export function CleanerPage(props: WorkspacePageProps) {
  const { t, locale, formatNum, formatTs } = useSecurityText()
  const [query, setQuery] = useSearchParams()
  const [night, setNight] = useState(false)
  const [rules, setRules] = useState(false)
  const [atWork, setAtWork] = useState(false)
  const { data, loading, error, reload } = useLiveResource(async signal => {
    const view = await apiGet<CleanerView>(PATH, { signal })
    setAtWork(view.work !== null)
    return view
  }, { everyMs: atWork ? 3000 : 30_000 })
  // The website of the address, or else the one that needs a hand most.
  const asked = query.get('site')
  const open = data?.sites.find(site => site.domain === asked)?.domain ?? (data ? inOrder(data.sites)[0]?.domain : undefined) ?? null
  const site = useLiveResource(
    async signal => open === null ? null : apiGet<SiteFiles>(`${PATH}/site?domain=${encodeURIComponent(open)}`, { signal }),
    { everyMs: atWork ? 3000 : 30_000, deps: [open] })
  const reloadAll = useCallback(async () => { await Promise.all([reload(), site.reload()]) }, [reload, site])
  const { saving, change } = useChange(reloadAll)
  const locked = saving || atWork
  const counts = data && counted(data.sites)
  const work = data?.work ?? null
  const save = (policy: Partial<CleanerView['policy']>) => void change(
    () => apiPut(PATH, { policy: { ...data?.policy, ...policy }, expectedRevision: data?.revision }), t('xwhmSecurity.cleaner.nightSaved'))
  const { arrival } = data ?? {}
  const arrivalNote = arrival?.state === 'unavailable'
    ? t(arrival.reason === 'kernel' ? 'xwhmSecurity.cleaner.arrivalNoKernel' : 'xwhmSecurity.cleaner.arrivalRefused')
    : arrival?.missedAt ? t('xwhmSecurity.cleaner.arrivalMissed', { at: formatTs(arrival.missedAt) })
    : arrival?.state === 'watching' ? t('xwhmSecurity.cleaner.arrivalWatching', { count: arrival.files })
    : t('xwhmSecurity.cleaner.checkArrivalHint')
  const doing = work && {
    check: t('xwhmSecurity.cleaner.workCheck', { done: formatNum(work.done), total: formatNum(work.total) }),
    clean: t('xwhmSecurity.cleaner.workClean', { done: formatNum(work.done), total: formatNum(work.total) }),
    update: t('xwhmSecurity.cleaner.workUpdate'),
  }[work.kind]

  return (
    <SecurityPageShell {...props} loading={loading && !data} error={data ? null : error} onRetry={() => void reload()}
      statusPill={!counts ? <></>
        : counts.infected > 0 ? <StatusBadge tone="bad" label={t('xwhmSecurity.cleaner.websitesInfected', { count: counts.infected })} />
        : counts.look > 0 ? <StatusBadge tone="warn" label={t('xwhmSecurity.cleaner.websitesToLookAt', { count: counts.look })} />
        : counts.unchecked === data.sites.length ? <StatusBadge tone="neutral" label={t('xwhmSecurity.cleaner.stateUnchecked')} />
        : <StatusBadge tone="ok" label={t('xwhmSecurity.cleaner.allClean')} />}
      tools={data && <>
        <span className="text-[13px] leading-(--ds-lh-13) text-text-2">
          {data.nextAt ? <>{t('xwhmSecurity.cleaner.nextCheck')} <Bdi className="whitespace-nowrap">{formatTs(data.nextAt)}</Bdi></> : t('xwhmSecurity.cleaner.noNightly')}
        </span>
        <Button variant="secondary" leadingIcon={<Moon className="size-4" aria-hidden="true" />} onClick={() => setNight(true)}>{t('xwhmSecurity.cleaner.whenChecked')}</Button>
        <Button variant="secondary" leadingIcon={<FileCode className="size-4" aria-hidden="true" />} onClick={() => setRules(true)}>{t('xwhmSecurity.cleaner.ownRules')}</Button>
      </>}
      primaryAction={{
        label: t('xwhmSecurity.cleaner.checkNow'), icon: <ScanSearch className="size-4" />, disabled: locked || !data?.sites.length,
        onClick: () => void change(() => apiPost(`${PATH}/check`, {}), t('xwhmSecurity.cleaner.checkStarted')),
      }}>
      {data && <>
        {work && doing && (
          <AtWork doing={doing} at={work.at} percent={work.kind === 'update' ? undefined : work.done / Math.max(work.total, 1) * 100} />
        )}
        <Columns split="7:5">
          <WebsiteMap sites={data.sites} open={open} onOpen={domain => setQuery({ site: domain })} />
          {data.days.some(day => day.found > 0) && <FoundChart days={data.days} />}
        </Columns>
        {open && (site.data?.domain === open ? <>
          <SiteCard key={open} site={site.data} change={change} locked={locked} />
          <TraceCard key={`${open} trace`} domain={open} change={change} locked={locked} />
        </> : site.error ? <Card><ErrorState message={describeApiError(site.error, locale).message} onRetry={() => void site.reload()} /></Card>
          : <Skeleton heightClass="h-64" />)}
        <Dialog open={night} onOpenChange={setNight} title={t('xwhmSecurity.cleaner.whenChecked')} description={t('xwhmSecurity.cleaner.nightHint')}>
          <div className="space-y-4">
            <Switch checked={data.policy.arrival} disabled={saving} onCheckedChange={arrival => save({ arrival })}
              label={t('xwhmSecurity.cleaner.checkArrival')} description={arrivalNote} />
            <Switch checked={data.policy.nightly} disabled={saving} onCheckedChange={nightly => save({ nightly })}
              label={t('xwhmSecurity.cleaner.checkNightly')} description={t('xwhmSecurity.cleaner.checkNightlyHint')} />
            <Switch checked={data.policy.clean} disabled={saving || !data.policy.nightly} onCheckedChange={clean => save({ clean })}
              label={t('xwhmSecurity.cleaner.cleanNightly')} description={t('xwhmSecurity.cleaner.cleanNightlyHint')} />
          </div>
        </Dialog>
        {rules && <OwnRules onClose={() => setRules(false)} />}
      </>}
    </SecurityPageShell>
  )
}
