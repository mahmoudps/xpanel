import { Database, Eraser, FolderLock, Globe, GlobeLock, Mail, Package, RefreshCw, Server, type LucideIcon } from 'lucide-react'
import { useRef, useState } from 'react'
import { useSearchParams } from 'react-router'
import { Bdi, Card, CardBody, CardHeader, Column, Columns, StatusBadge, Switch } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { AtWork } from '../security/protection/AtWork.tsx'
import { useChange } from '../security/protection/change.ts'
import { SecurityPageShell } from '../security/shared.tsx'
import './messages.ts'
import { DoneBefore } from './repair/DoneBefore.tsx'
import { Plan } from './repair/Plan.tsx'
import { mostPressing, needRepair, type AreaId, type Night, type RepairView } from './repair/repair.ts'
import { useRepairWords } from './repair/words.ts'
import type { WorkspacePageProps } from './types.ts'

const ICONS: Readonly<Record<AreaId, LucideIcon>> = {
  databases: Database, packages: Package, folders: FolderLock, dns: GlobeLock, space: Eraser, panel: Server, sites: Globe, mail: Mail,
}

export default function RepairCenterPage(props: WorkspacePageProps) {
  const { t, locale } = useI18n()
  const words = useRepairWords()
  const [query, setQuery] = useSearchParams()
  const [atWork, setAtWork] = useState(false)
  const plan = useRef<HTMLDivElement>(null)
  const { data, loading, error, reload } = useLiveResource(async signal => {
    const view = await apiGet<RepairView>('/api/server/repair/areas', { signal })
    setAtWork(view.work !== null)
    return view
  }, { everyMs: atWork ? 3000 : 30_000 })
  const { saving, change } = useChange(reload)
  const locked = saving || atWork
  const areas = data?.areas ?? []
  const open = areas.find(area => area.id === query.get('area')) ?? mostPressing(areas)
  const needs = needRepair(areas)
  const checked = areas.map(area => area.checkedAt)
  const oldest = checked.includes(null) ? null : checked.toSorted()[0]
  const work = data?.work ?? null
  const count = work && { done: formatNumber(work.done, locale), total: formatNumber(work.total, locale) }
  const night = (part: Partial<Night>) => void change(
    () => apiPost('/api/server/repair/night', { policy: { ...data?.night, ...part }, expectedRevision: data?.nightRevision }), t('xwhmMonitoring.repairCenter.nightSaved'))

  return (
    <SecurityPageShell {...props} loading={loading && !data} error={data ? null : error} onRetry={() => void reload()}
      statusPill={!data ? <></>
        : needs > 0 ? <StatusBadge tone={areas.some(area => area.state === 'now') ? 'bad' : 'warn'} label={t('xwhmMonitoring.repairCenter.needRepair', { count: needs })} />
        : areas.some(area => area.state === 'unread') ? <StatusBadge tone="neutral" label={t('xwhmMonitoring.repairCenter.notChecked')} />
        : <StatusBadge tone="ok" label={t('xwhmMonitoring.repairCenter.allHealthy')} />}
      tools={oldest && (
        <span className="text-[13px] leading-(--ds-lh-13) text-text-2">
          {t('xwhmMonitoring.repairCenter.checkedAt')} <Bdi className="whitespace-nowrap">{formatDateTime(oldest, locale)}</Bdi>
        </span>
      )}
      primaryAction={{
        label: t('xwhmMonitoring.repairCenter.checkNow'), icon: <RefreshCw className="size-4" />, disabled: locked || !data,
        onClick: () => void change(() => apiPost('/api/server/repair/check', {}), t('xwhmMonitoring.repairCenter.checkStarted')),
      }}>
      {data && open && <>
        {work && count && (
          <AtWork doing={work.kind === 'check' ? t('xwhmMonitoring.repairCenter.workCheck', count) : t('xwhmMonitoring.repairCenter.workRepair', count)}
            at={work.at && words.areas[work.at as AreaId]} percent={work.done / Math.max(work.total, 1) * 100} />
        )}
        <div className="ds-doors" data-areas role="group" aria-label={t('xwhmMonitoring.repairCenter.areas')}>
          {areas.map(area => {
            const Icon = ICONS[area.id]
            const [big, why] = words.summary(area)
            return (
              <button key={area.id} type="button" className="ds-door" aria-pressed={area.id === open.id}
                data-state={{ now: 'bad', soon: 'look', offer: 'chosen', good: undefined, unread: 'closed' }[area.state]}
                onClick={() => {
                  setQuery({ area: area.id }, { replace: true })
                  // On a phone the plan lies below the eight areas.
                  if (window.matchMedia('(max-width: 40rem)').matches) plan.current?.scrollIntoView({ block: 'start' })
                }}>
                <span aria-hidden="true"><Icon className="size-5" /></span>
                <small>{words.areas[area.id]}</small>
                <strong>{big}</strong>
                <em>{why}</em>
              </button>
            )
          })}
        </div>
        <Columns split="7:5">
          <Column>
            <div ref={plan} className="min-w-0 scroll-mt-20">
              <Plan key={open.id} area={open} change={change} locked={locked} />
            </div>
            <DoneBefore done={data.done} change={change} locked={locked} />
          </Column>
          <Card>
            <CardHeader title={t('xwhmMonitoring.repairCenter.everyNight')}
              subtitle={data.night.check || data.night.updates || data.night.folders || data.night.space
                ? <>{t('xwhmMonitoring.repairCenter.nextTime')} <Bdi className="whitespace-nowrap">{formatDateTime(data.nextNight, locale)}</Bdi></> : undefined} />
            <CardBody className="divide-y divide-line pt-0!">
              <Switch className="py-3" checked={data.night.check} disabled={saving} onCheckedChange={check => night({ check })}
                label={t('xwhmMonitoring.repairCenter.checkEverything')} description={t('xwhmMonitoring.repairCenter.checkEverythingHint')} />
              <Switch className="py-3" checked={data.night.updates} disabled={saving} onCheckedChange={updates => night({ updates })}
                label={t('xwhmMonitoring.repairCenter.installSecurity')} description={t('xwhmMonitoring.repairCenter.installSecurityHint')} />
              <Switch className="py-3" checked={data.night.folders} disabled={saving} onCheckedChange={folders => night({ folders })}
                label={t('xwhmMonitoring.repairCenter.repairFolders')} description={t('xwhmMonitoring.repairCenter.repairFoldersHint')} />
              <Switch className="py-3" checked={data.night.space} disabled={saving} onCheckedChange={space => night({ space })}
                label={t('xwhmMonitoring.repairCenter.freeSpace')} description={t('xwhmMonitoring.repairCenter.freeSpaceHint')} />
            </CardBody>
          </Card>
        </Columns>
      </>}
    </SecurityPageShell>
  )
}
