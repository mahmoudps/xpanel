import { useState, type FormEvent } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  ErrorState,
  Field,
  Form,
  Input,
  LiveFormNotice,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

interface WatchEvent {
  readonly at: string
  readonly target: string
  readonly kind: string
}

interface WatchedService {
  readonly id: string
  readonly port: number
  readonly enabled: boolean
  readonly autoRestart: boolean
  readonly intervalSec: number
  readonly installed: boolean
  readonly failing: boolean | null
  readonly restartsLastHour: number | null
}

interface WatchdogView {
  readonly budgetPerHour: number
  readonly services: readonly WatchedService[]
  readonly events: readonly WatchEvent[]
  readonly revision: string
}

interface GuardianView {
  readonly enabled: boolean
  readonly intervalSec: number
  readonly timeoutSec: number
  readonly events: readonly WatchEvent[]
  readonly revision: string
}

const EVENTS: Record<string, string> = {
  failure: 'xwhmServer.hostWatch.events.failure',
  recovered: 'xwhmServer.hostWatch.events.recovered',
  restart: 'xwhmServer.hostWatch.events.restart',
  restart_failed: 'xwhmServer.hostWatch.events.restartFailed',
  config_test_failed: 'xwhmServer.hostWatch.events.configTestFailed',
  alert: 'xwhmServer.hostWatch.events.alert',
}

function EventLog({ events }: { readonly events: readonly WatchEvent[] }) {
  const { locale } = useI18n()
  const columns: readonly DataTableColumn<WatchEvent>[] = [
    { id: 'target', header: translate(locale, 'xwhmServer.hostWatch.target'), mobileRole: 'primary', cell: row => <Bdi className="font-mono text-[13px]">{row.target}</Bdi> },
    { id: 'kind', header: translate(locale, 'xwhmServer.common.event'), mobileRole: 'metric', cell: row => EVENTS[row.kind] ? translate(locale, EVENTS[row.kind]!) : row.kind },
    { id: 'at', header: translate(locale, 'xwhmServer.common.time'), mobileRole: 'secondary', cell: row => <Bdi>{formatDateTime(row.at, locale)}</Bdi> },
  ]
  return (
    <DataTable
      rows={events}
      columns={columns}
      getRowId={row => `${row.at} ${row.target} ${row.kind}`}
      emptyTitle={translate(locale, 'xwhmServer.hostWatch.noEventsRecorded')}
      emptyDescription={translate(locale, 'xwhmServer.hostWatch.failuresRestartsAlertsAppearHere')}
    />
  )
}

/** Probes each service on its own port and restarts one that stops answering, within an hourly limit. */
export function ServiceWatchdog() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/server/host-tools/watchdog'
  const { data, error, reload } = useLiveResource(signal => apiGet<WatchdogView>(route, { signal }))
  const saved = data && {
    budget: String(data.budgetPerHour),
    services: Object.fromEntries(data.services.map(row => [row.id, { enabled: row.enabled, autoRestart: row.autoRestart, intervalSec: String(row.intervalSec) }])),
  }
  const form = useLiveForm(saved, { budget: '2', services: {} })
  const [busy, setBusy] = useState(false)

  if (!data) return error ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} /> : <TableSkeleton rows={6} columns={4} />

  const { services } = form.values
  const change = (id: string, next: Partial<(typeof services)[string]>) =>
    form.set('services', { ...services, [id]: { ...services[id]!, ...next } })
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (busy) return
    setBusy(true)
    try {
      await apiPut(route, {
        budgetPerHour: Number(form.values.budget),
        services: Object.fromEntries(Object.entries(services).map(([id, row]) => [id, { ...row, intervalSec: Number(row.intervalSec) }])),
        expectedRevision: data.revision,
      })
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.hostWatch.watchdogSaved') })
    } catch (err) {
      pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-6">
      <Form onSubmit={event => void save(event)}>
        <Card>
          <CardHeader title={translate(locale, 'xwhmServer.hostWatch.serviceWatchdog')} subtitle={translate(locale, 'xwhmServer.hostWatch.rootGetsEmailWhenService')} />
          <CardBody className="space-y-4">
            <LiveFormNotice form={form} />
            <ul className="divide-y divide-line">
              {data.services.map((row) => {
                const value = services[row.id]
                if (!value) return null
                return (
                  <li key={row.id} className="grid grid-cols-2 items-end gap-x-6 gap-y-4 py-4 first:pt-0 lg:grid-cols-[minmax(0,1.2fr)_1fr_1fr_160px]">
                    <div className="col-span-2 flex flex-wrap items-center gap-2 self-center lg:col-span-1">
                      <Bdi className="font-mono font-medium text-text">{row.id}:{row.port}</Bdi>
                      {!row.installed && <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.hostWatch.notInstalled')} />}
                      {row.installed && row.enabled && row.failing !== null && (
                        <StatusBadge tone={row.failing ? 'bad' : 'ok'} label={row.failing ? translate(locale, 'xwhmServer.hostWatch.notAnswering') : translate(locale, 'xwhmServer.hostWatch.answering')} />
                      )}
                    </div>
                    <Switch checked={value.enabled} onCheckedChange={enabled => change(row.id, { enabled })} label={translate(locale, 'xwhmServer.hostWatch.watch')} />
                    <Switch checked={value.autoRestart} disabled={!value.enabled} onCheckedChange={autoRestart => change(row.id, { autoRestart })} label={translate(locale, 'xwhmServer.common.restart')} />
                    <Field label={translate(locale, 'xwhmServer.hostWatch.everySeconds')}>
                      {({ id }) => <Input id={id} type="number" technicalLtr min={60} max={3600} disabled={!value.enabled} value={value.intervalSec} onChange={event => change(row.id, { intervalSec: event.target.value })} />}
                    </Field>
                  </li>
                )
              })}
            </ul>
            <div className="max-w-xs">
              <Field label={translate(locale, 'xwhmServer.hostWatch.restartsPerServicePerHour')}>
                {({ id }) => <Input id={id} type="number" technicalLtr min={1} max={12} value={form.values.budget} onChange={event => form.set('budget', event.target.value)} />}
              </Field>
            </div>
          </CardBody>
          <CardFooter><Button type="submit" variant="primary" loading={busy}>{t('common.save')}</Button></CardFooter>
        </Card>
      </Form>
      <EventLog events={data.events} />
    </div>
  )
}

/** Pings the PHP-FPM pool of each PHP site and restarts a pool that stops answering. */
export function PhpGuardian() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/server/host-tools/php-guardian'
  const { data, error, reload } = useLiveResource(signal => apiGet<GuardianView>(route, { signal }))
  const form = useLiveForm(
    data && { enabled: data.enabled, interval: String(data.intervalSec), timeout: String(data.timeoutSec) },
    { enabled: false, interval: '300', timeout: '5' },
  )
  const [busy, setBusy] = useState(false)

  if (!data) return error ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} /> : <TableSkeleton rows={4} columns={3} />

  const { enabled, interval, timeout } = form.values
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (busy) return
    setBusy(true)
    try {
      await apiPut(route, { enabled, intervalSec: Number(interval), timeoutSec: Number(timeout), expectedRevision: data.revision })
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.hostWatch.workerGuardianSaved') })
    } catch (err) {
      pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-6">
      <Form onSubmit={event => void save(event)}>
        <Card>
          <CardHeader title={translate(locale, 'xwhmServer.hostWatch.phpWorkerGuardian')} subtitle={translate(locale, 'xwhmServer.hostWatch.restartsPhpfpmPoolStopsAnswering')} />
          <CardBody className="space-y-4">
            <LiveFormNotice form={form} />
            <Switch checked={enabled} onCheckedChange={value => form.set('enabled', value)} label={translate(locale, 'xwhmServer.hostWatch.watchPoolsActiveSites')} />
            <div className="grid grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmServer.hostWatch.checkEvery603600Seconds')}>
                {({ id }) => <Input id={id} type="number" technicalLtr min={60} max={3600} value={interval} onChange={event => form.set('interval', event.target.value)} />}
              </Field>
              <Field label={translate(locale, 'xwhmServer.hostWatch.waitAnswer130Seconds')}>
                {({ id }) => <Input id={id} type="number" technicalLtr min={1} max={30} value={timeout} onChange={event => form.set('timeout', event.target.value)} />}
              </Field>
            </div>
          </CardBody>
          <CardFooter><Button type="submit" variant="primary" loading={busy}>{t('common.save')}</Button></CardFooter>
        </Card>
      </Form>
      <EventLog events={data.events} />
    </div>
  )
}
