import { Camera, RotateCcw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Form } from '../../../components/Form.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { ScrollRegion } from '../../../components/ScrollRegion.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useJobRun, type JobStarted } from '../../../lib/jobs.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  deleteDatabaseSnapshot,
  fetchDatabaseSnapshots,
  restoreDatabaseSnapshot,
  scheduleDatabaseSnapshots,
  takeDatabaseSnapshot,
} from './api.ts'
import type { DatabaseSnapshot, SnapshotInterval } from './types.ts'
import './messages.ts'

interface ScheduleForm {
  readonly every: SnapshotInterval | 'off'
  readonly keep: string
}

const NO_SCHEDULE: ScheduleForm = { every: 'off', keep: '7' }
export interface DatabaseSnapshotsProps {
  readonly database: { readonly id: string; readonly name: string } | null
  readonly onClose: () => void
}

/** The snapshots of one database: their schedule, taking one, and the list to restore or delete from. */
export function DatabaseSnapshots({ database, onClose }: DatabaseSnapshotsProps) {
  const { t } = useI18n()
  return (
    <Drawer
      open={database !== null}
      onOpenChange={(open) => { if (!open) onClose() }}
      title={t('xpanelDatabases.snapshots.title')}
      description={database && <Bdi className="font-mono">{database.name}</Bdi>}
    >
      {database && <Snapshots key={database.id} id={database.id} name={database.name} />}
    </Drawer>
  )
}

function Snapshots({ id, name }: { readonly id: string; readonly name: string }) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data: view, loading, error, reload } = useLiveResource(
    signal => fetchDatabaseSnapshots(id, signal),
    { topics: ['state', 'job'], deps: [id] },
  )
  const run = useJobRun()

  const saved = useMemo<ScheduleForm | null>(
    () => view && (view.schedule ? { every: view.schedule.every, keep: String(view.schedule.keep) } : NO_SCHEDULE),
    [view],
  )
  const schedule = useLiveForm(saved, NO_SCHEDULE)
  const [saving, setSaving] = useState(false)
  const [label, setLabel] = useState('')
  const [taking, setTaking] = useState(false)
  const [failure, setFailure] = useState<{ readonly of: 'schedule' | 'take'; readonly message: string } | null>(null)
  const [query, setQuery] = useState('')
  const [restoring, setRestoring] = useState<DatabaseSnapshot | null>(null)
  const [deleting, setDeleting] = useState<DatabaseSnapshot | null>(null)

  const messageOf = (err: unknown) => (err instanceof Error ? err.message : t('states.errorDefaultBody'))
  const titleOf = (snapshot: DatabaseSnapshot) => snapshot.label ?? t(`xpanelDatabases.snapshots.reason.${snapshot.reason}`)

  /** Resolves once the server took the job; how the job ends shows in its meter and a message. */
  const start = async (request: Promise<JobStarted>, done: string) => {
    await request
    void run.follow(request)
      .then(
        () => pushToast({ title: done, tone: 'ok' }),
        (err: unknown) => pushToast({ title: messageOf(err), tone: 'bad' }),
      )
      .finally(() => void reload())
    await reload()
  }

  const saveSchedule = async () => {
    setSaving(true)
    setFailure(null)
    const { every, keep } = schedule.values
    try {
      await scheduleDatabaseSnapshots(id, every, Number(keep))
      schedule.markSaved()
      pushToast({ title: t('xpanelDatabases.snapshots.scheduleSaved'), tone: 'ok' })
      await reload()
    } catch (err) {
      setFailure({ of: 'schedule', message: messageOf(err) })
    } finally {
      setSaving(false)
    }
  }

  const take = async () => {
    setTaking(true)
    setFailure(null)
    try {
      await start(takeDatabaseSnapshot(id, label.trim()), t('xpanelDatabases.snapshots.taken'))
      setLabel('')
    } catch (err) {
      setFailure({ of: 'take', message: messageOf(err) })
    } finally {
      setTaking(false)
    }
  }

  if (loading && !view) return <TableSkeleton rows={4} columns={2} />
  if (!view) return <ErrorState message={error ? messageOf(error) : undefined} onRetry={() => void reload()} />

  const full = view.snapshots.filter(snapshot => snapshot.reason === 'manual').length >= view.maxManual
  const max = formatNumber(view.maxManual, locale)
  const words = query.trim().toLowerCase()
  const shown = view.snapshots.filter(row => `${titleOf(row)} ${formatDateTime(row.createdAt, locale)}`.toLowerCase().includes(words))

  return (
    <div className="grid gap-8">
      {error && <ErrorState message={messageOf(error)} onRetry={() => void reload()} />}
      <Form className="ds-form" aria-label={t('xpanelDatabases.snapshots.schedule')} onSubmit={() => void saveSchedule()}>
        <LiveFormNotice form={schedule} />
        {view.lastFailure && (
          <ErrorState
            tone="warn"
            title={t('xpanelDatabases.snapshots.lastFailure', { date: formatDateTime(view.lastFailure.at, locale) })}
            message={view.lastFailure.message}
          />
        )}
        {failure?.of === 'schedule' && <ErrorState failedAction={t('xpanelDatabases.snapshots.saveSchedule')} message={failure.message} />}
        <div className="grid gap-4 sm:grid-cols-2">
          <Field label={t('xpanelDatabases.snapshots.schedule')}>
            {({ id: field }) => (
              <Select
                id={field}
                value={schedule.values.every}
                onValueChange={value => schedule.set('every', value as ScheduleForm['every'])}
                options={[
                  { value: 'off', label: t('xpanelDatabases.snapshots.off') },
                  { value: 'daily', label: t('xpanelDatabases.snapshots.daily') },
                  { value: 'weekly', label: t('xpanelDatabases.snapshots.weekly') },
                ]}
              />
            )}
          </Field>
          <Field label={t('xpanelDatabases.snapshots.keep')} required={schedule.values.every !== 'off'}>
            {({ id: field }) => (
              <Input
                id={field}
                type="number"
                min={1}
                max={10}
                step={1}
                technicalLtr
                value={schedule.values.keep}
                disabled={schedule.values.every === 'off'}
                onChange={e => schedule.set('keep', e.target.value)}
              />
            )}
          </Field>
        </div>
        <div>
          <Button type="submit" variant="secondary" loading={saving} disabled={saving || !schedule.dirty}>
            {t('xpanelDatabases.snapshots.saveSchedule')}
          </Button>
        </div>
      </Form>

      <Form className="ds-form" aria-label={t('xpanelDatabases.snapshots.take')} onSubmit={() => void take()}>
        {failure?.of === 'take' && <ErrorState failedAction={t('xpanelDatabases.snapshots.take')} message={failure.message} />}
        <Field
          label={t('xpanelDatabases.snapshots.label')}
          hint={full ? t('xpanelDatabases.snapshots.full', { max }) : t('xpanelDatabases.snapshots.labelHint', { max })}
        >
          {({ id: field }) => (
            <Input id={field} dir="auto" maxLength={80} value={label} disabled={full} onChange={e => setLabel(e.target.value)} />
          )}
        </Field>
        <div>
          <Button type="submit" variant="primary" leadingIcon={<Camera className="size-4" />}
            loading={taking} disabled={taking || full || view.busy}>
            {t('xpanelDatabases.snapshots.take')}
          </Button>
        </div>
      </Form>

      <div className="grid gap-4">
        {run.job && <JobProgress job={run.job} />}
        <RunningJobs kindPrefix="backup.database" except={run.job?.id} />
        <RunningJobs kindPrefix="restore.database" except={run.job?.id} />
        {view.snapshots.length === 0 ? <EmptyState title={t('xpanelDatabases.snapshots.empty')} /> : (
          <ScrollRegion label={t('xpanelDatabases.snapshots.title')} count={shown.length} query={query} onQuery={setQuery}>
            <ul className="divide-y divide-line">
              {shown.map(snapshot => (
                <li key={snapshot.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 py-4">
                  <div className="grid min-w-0 grow basis-44 justify-items-start gap-1 wrap-anywhere">
                    <bdi className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{titleOf(snapshot)}</bdi>
                    <Bdi className="text-[13px] leading-(--ds-lh-13) text-muted tabular-nums" data-ds-ts="true">{formatDateTime(snapshot.createdAt, locale)}</Bdi>
                    <Bdi className="text-[13px] leading-(--ds-lh-13) text-muted tabular-nums">{formatBytes(snapshot.bytes, locale)}</Bdi>
                  </div>
                  <div className="flex gap-2">
                    <Button variant="secondary" size="sm" leadingIcon={<RotateCcw className="size-3.5" />}
                      disabled={view.busy} onClick={() => setRestoring(snapshot)}>
                      {t('xpanelDatabases.mariadb.restore')}
                    </Button>
                    <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5" />}
                      disabled={view.busy} onClick={() => setDeleting(snapshot)}>
                      {t('common.delete')}
                    </Button>
                  </div>
                </li>
              ))}
            </ul>
          </ScrollRegion>
        )}
      </div>

      <ConfirmDialog
        reversible={false}
        open={restoring !== null}
        onOpenChange={(open) => { if (!open) setRestoring(null) }}
        title={t('xpanelDatabases.snapshots.restoreTitle')}
        description={t('xpanelDatabases.snapshots.restoreDesc', { name })}
        targetLabel={restoring ? `${titleOf(restoring)}\n${formatDateTime(restoring.createdAt, locale)}` : ''}
        confirmLabel={t('xpanelDatabases.mariadb.restore')}
        destructive
        onConfirm={async () => {
          if (restoring) await start(restoreDatabaseSnapshot(id, restoring.id), t('xpanelDatabases.snapshots.restored', { name }))
        }}
      />
      <ConfirmDialog
        reversible={false}
        open={deleting !== null}
        onOpenChange={(open) => { if (!open) setDeleting(null) }}
        title={t('xpanelDatabases.snapshots.deleteTitle')}
        description={t('xpanelDatabases.snapshots.deleteDesc', { name })}
        targetLabel={deleting ? `${titleOf(deleting)}\n${formatDateTime(deleting.createdAt, locale)}` : ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleting) return
          await deleteDatabaseSnapshot(id, deleting.id)
          pushToast({ title: t('xpanelDatabases.snapshots.deleted'), tone: 'ok' })
          await reload()
        }}
      />
    </div>
  )
}
