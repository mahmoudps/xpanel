import { useEffect, useRef, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { jobStatusBadge } from '../monitoring/i18n.ts'
import type { HostJobLogPayload } from '../monitoring/types.ts'
import type { JobView } from '../../../lib/jobs.ts'
import { parseApiFailure } from './shared.tsx'
import { JobProgress, ProgressBar } from '../../../components/ProgressMeter.tsx'
import './messages.ts'

export interface PackageJob {
  readonly id: string
  readonly action: 'install' | 'remove'
  readonly phase: 'queued' | 'starting' | 'download' | 'transaction' | 'verifying'
  readonly progress: number | null
  readonly cancelRequested: boolean
}

export type ReviewChange = (action: PackageJob['action'], id: string, names?: readonly string[]) => void

interface Bundle {
  readonly id: string
  readonly name: string
  readonly packages: readonly string[]
  readonly installed: readonly { readonly name: string; readonly versions: readonly string[] }[]
}

/** The two operations have separate selections. Only missing packages start selected. */
export function BundlePackages({ row, disabled, review }: {
  readonly row: Bundle
  readonly disabled: boolean
  readonly review: ReviewChange
}) {
  const { t } = useI18n()
  const versions = new Map(row.installed.map(pkg => [pkg.name, pkg.versions.join(', ')]))
  const missing = row.packages.filter(name => !versions.has(name))
  const [checked, setChecked] = useState<readonly string[]>(missing)
  const install = checked.filter(name => !versions.has(name))
  const remove = checked.filter(name => versions.has(name))
  return (
    <details className="text-start">
      <summary className="cursor-pointer rounded-control font-semibold text-accent py-2">
        {t('xwhmSoftware.softwareCenter.choose')}
      </summary>
      <fieldset className="mt-2 grid gap-4" disabled={disabled}>
        <legend className="sr-only">{row.name}</legend>
        {row.packages.map(name => (
          <label key={name} className="flex items-center gap-2 min-h-[44px] cursor-pointer">
            <input
              type="checkbox"
              className="size-4 accent-accent shrink-0"
              checked={checked.includes(name)}
              onChange={event => {
                const selected = event.currentTarget.checked
                setChecked(list => selected ? [...list, name] : list.filter(pkg => pkg !== name))
              }}
            />
            <span className="grid gap-2 min-w-0 wrap-anywhere">
              <Bdi className="font-mono">{name}</Bdi>
              <span className="text-[13px] text-muted">
                {versions.has(name) ? <>{t('xwhmSoftware.softwareCenter.installed')} <Bdi>{versions.get(name)}</Bdi></> : t('xwhmSoftware.softwareCenter.missing')}
              </span>
            </span>
          </label>
        ))}
        <div className="mt-2 flex flex-wrap gap-2">
          <Button size="sm" variant="primary" disabled={!install.length} onClick={() => review('install', row.id, install)}>
            {install.length === missing.length ? t('xwhmSoftware.softwareCenter.complete') : t('xwhmSoftware.softwareCenter.installSelected')}
          </Button>
          <Button size="sm" variant="danger" disabled={!remove.length} onClick={() => review('remove', row.id, remove)}>
            {t('xwhmSoftware.softwareCenter.removeSelected')}
          </Button>
        </div>
      </fieldset>
    </details>
  )
}

/** Pipe output can arrive between durable job notifications. Allow only one timed read in flight. */
export function usePackageRefresh(running: boolean, reload: () => Promise<void>) {
  useEffect(() => {
    if (!running) return
    let stopped = false
    const refresh = async () => {
      if (!document.hidden) await reload()
      if (!stopped) timer = window.setTimeout(refresh, 2000)
    }
    let timer = window.setTimeout(refresh, 2000)
    return () => {
      stopped = true
      window.clearTimeout(timer)
    }
  }, [running, reload])
}

export function PackageProgress({ job }: { readonly job: PackageJob }) {
  const { locale, t } = useI18n()
  const phases = {
    queued: t('common.pending'),
    starting: t('xwhmSoftware.softwareCenter.starting'),
    download: t('xwhmSoftware.softwareCenter.downloading'),
    transaction: job.action === 'install' ? t('xwhmSoftware.softwareCenter.installing') : t('xwhmSoftware.softwareCenter.removing'),
    verifying: t('xwhmSoftware.softwareCenter.verifying'),
  }
  const label = job.cancelRequested ? t('xwhmSoftware.softwareCenter.cancelling') : phases[job.phase]
  const share = job.progress !== null ? formatPercent(job.progress, locale) : null
  return (
    <div role="status" className="grid gap-2 text-[13px] font-medium text-text">
      <span>{label} {share && <Bdi className="tabular-nums">{share}</Bdi>}</span>
      <div className="max-w-36">
        <ProgressBar percent={job.progress ?? undefined} label={label} valueText={share ? `${share}, ${label}` : label} />
      </div>
    </div>
  )
}

export function PackageControls({ job, disabled, onLog, reload }: {
  readonly job: PackageJob
  readonly disabled: boolean
  readonly onLog: (jobId: string) => void
  readonly reload: () => Promise<void>
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [cancelling, setCancelling] = useState(false)
  const canCancel = !job.cancelRequested && job.phase !== 'verifying'
  const cancel = async () => {
    setCancelling(true)
    try {
      await apiPost(`/api/jobs/${encodeURIComponent(job.id)}/cancel`)
      pushToast({ title: t('xwhmSoftware.softwareCenter.cancelling'), description: t('xwhmSoftware.softwareCenter.cancelBody'), tone: 'info' })
      await reload()
    } catch (err) {
      pushToast({ title: t('xwhmSoftware.softwareCenter.cancelFailed'), description: parseApiFailure(err, locale).message, tone: 'bad' })
    } finally {
      setCancelling(false)
    }
  }
  return (
    <div className="flex flex-wrap justify-end gap-2">
      <Button size="sm" onClick={() => onLog(job.id)}>{t('xwhmSoftware.softwareCenter.logs')}</Button>
      {canCancel && (
        <Button size="sm" variant="danger" loading={cancelling} disabled={disabled} onClick={() => void cancel()}>
          {t('common.cancel')}
        </Button>
      )}
    </div>
  )
}

export function PackageLogs({ id, onClose }: { readonly id: string; readonly onClose: () => void }) {
  const { t, locale } = useI18n()
  const tail = useRef<HTMLPreElement>(null)
  const following = useRef(true)
  const { data, error, stale, reload } = useLiveResource(async signal => {
    const path = `/api/jobs/${encodeURIComponent(id)}`
    const { job } = await apiGet<{ job: JobView }>(path, { signal })
    const log = await apiGet<HostJobLogPayload>(`${path}/log`, { signal })
    return { job, text: log.text }
  }, { topics: ['job'], deps: [id, locale] })
  usePackageRefresh(!data || data.job.status === 'queued' || data.job.status === 'running', reload)
  useEffect(() => {
    if (tail.current && following.current) tail.current.scrollTop = tail.current.scrollHeight
  }, [data?.text])
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose() }} title={t('xwhmSoftware.softwareCenter.logs')} description={t('xwhmSoftware.softwareCenter.logDescription')}>
      <div className="grid gap-4">
        {(error || stale) && <ErrorState message={error?.message ?? t('xwhmSoftware.softwareCenter.stale')} onRetry={() => void reload()} />}
        {data && (
          <>
            <div className="flex items-center gap-2">
              <StatusBadge {...jobStatusBadge(data.job.status, locale)} />
              {data.job.referenceCode && <Bdi className="font-mono">{data.job.referenceCode}</Bdi>}
            </div>
            {data.text ? (
              <pre
                dir="ltr"
                tabIndex={0}
                ref={tail}
                onScroll={event => {
                  const el = event.currentTarget
                  following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 16
                }}
                className="rounded-control bg-code text-code-text max-h-80 overflow-auto p-4 font-mono text-[13px] whitespace-pre-wrap wrap-anywhere"
              >{data.text}</pre>
            ) : <p>{t('xwhmSoftware.softwareCenter.emptyLog')}</p>}
          </>
        )}
        {!data && !error && <p role="status">{t('common.loading')}</p>}
      </div>
    </Dialog>
  )
}

/** Keep the submitted outcome accessible when the row returns to its observed package state. */
export function PackageResult({ id, onLog }: { readonly id: string; readonly onLog: (jobId: string) => void }) {
  const { t, locale } = useI18n()
  const { data, error, stale, reload } = useLiveResource(
    signal => apiGet<{ job: JobView }>(`/api/jobs/${encodeURIComponent(id)}`, { signal }),
    { topics: ['job'], deps: [id, locale] },
  )
  const job = data?.job
  usePackageRefresh(job?.status === 'queued' || job?.status === 'running', reload)
  if (error || stale) return <ErrorState message={error?.message ?? t('xwhmSoftware.softwareCenter.stale')} onRetry={() => void reload()} />
  if (!job) return null
  return (
    <div className="grid gap-2">
      <JobProgress job={job} title={job.summary} />
      <div className="flex flex-wrap items-center gap-4">
        {job.referenceCode && <Bdi className="font-mono">{job.referenceCode}</Bdi>}
        <Button size="sm" onClick={() => onLog(id)}>{t('xwhmSoftware.softwareCenter.logs')}</Button>
      </div>
    </div>
  )
}
