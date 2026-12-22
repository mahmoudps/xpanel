import { Play, Plus, Save, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  DataTable,
  ErrorState,
  Field,
  Form,
  Input,
  LiveFormNotice,
  Select,
  StatStrip,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { ApiError, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { ENGINE_NAMES, STATISTICS_ENGINES, type StatisticsEngine } from './types.ts'
import './messages.ts'

interface StatisticsPolicy {
  readonly engines: Readonly<Record<StatisticsEngine, { readonly available: boolean; readonly byDefault: boolean }>>
  readonly allowInclude: boolean
  readonly reverseDns: boolean
  readonly users: 'all' | 'listed'
  readonly allowed: Readonly<Record<string, readonly StatisticsEngine[]>>
  readonly intervalHours: number
  readonly bandwidthIntervalMinutes: number
  readonly blackoutHours: readonly number[]
  readonly avoidBackups: boolean
}

interface LateAccount {
  readonly username: string
  readonly minutes: number | null
  readonly pendingBytes: number
}

interface StatisticsView {
  readonly policy: StatisticsPolicy
  readonly revision: string
  readonly host: {
    readonly engines: { readonly awstats: boolean; readonly webalizer: boolean }
    readonly lastRunAt: string | null
    readonly nextRunAt: string | null
    readonly running: boolean
    readonly behind: readonly LateAccount[]
  } | null
}

const EMPTY_POLICY: StatisticsPolicy = {
  engines: {
    awstats: { available: true, byDefault: true },
    webalizer: { available: true, byDefault: true },
    analog: { available: true, byDefault: true },
  },
  allowInclude: false,
  reverseDns: false,
  users: 'all',
  allowed: {},
  intervalHours: 24,
  bandwidthIntervalMinutes: 5,
  blackoutHours: [],
  avoidBackups: true,
}

/** Adds or removes one value of a list, keeping the list's order of `all`. */
export function toggled<T>(all: readonly T[], list: readonly T[], value: T): T[] {
  return all.filter(item => (item === value ? !list.includes(item) : list.includes(item)))
}

const HOURS = Array.from({ length: 24 }, (_, hour) => hour)

/**
 * Whether the server can run the engine. Analog is the panel's own report; while the host agent
 * does not answer, no engine is known to be missing.
 */
export function engineInstalled(host: StatisticsView['host'], engine: StatisticsEngine): boolean {
  return engine === 'analog' || !host || host.engines[engine]
}

/** The server's statistics policy: which engines exist, who chooses them and when logs are processed. */
export function WebStatisticsSection() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const route = '/api/server/web-stats'
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<StatisticsView>(route, { signal }), { topics: ['state', 'job'] })
  const saved = useMemo(() => (data
    ? { revision: data.revision, policy: data.policy, intervalHours: String(data.policy.intervalHours), bandwidthMinutes: String(data.policy.bandwidthIntervalMinutes) }
    : null), [data])
  const form = useLiveForm(saved, { revision: '', policy: EMPTY_POLICY, intervalHours: '24', bandwidthMinutes: '5' })
  const { policy } = form.values
  const change = (next: Partial<StatisticsPolicy>) => form.set('policy', { ...policy, ...next })
  const [username, setUsername] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const [problem, setProblem] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const explain = (err: unknown) => ({
    message: err instanceof Error && err.message ? err.message : t('states.errorDefaultBody'),
    unknownOutcome: err instanceof ApiError && (err.unknownOutcome || err.verificationRequired),
  })

  if (!data) {
    return loadError
      ? <ErrorState message={explain(loadError).message} onRetry={() => void reload()} />
      : <TableSkeleton rows={4} columns={3} />
  }

  const save = async () => {
    setBusy('save')
    setProblem(null)
    try {
      await apiPut(route, {
        revision: form.values.revision,
        policy: {
          ...policy,
          intervalHours: Number(form.values.intervalHours),
          bandwidthIntervalMinutes: Number(form.values.bandwidthMinutes),
        },
      })
      form.markSaved()
      await reload()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmMonitoring.webStatisticsSection.statisticsSettingsSaved') })
    } catch (err) {
      setProblem(explain(err))
    } finally {
      setBusy(null)
    }
  }
  const process = async (account: string) => {
    setBusy(account)
    setProblem(null)
    try {
      await apiPost(`${route}/process`, { username: account })
      await reload()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmMonitoring.webStatisticsSection.statisticsRunStarted'), description: account })
    } catch (err) {
      setProblem(explain(err))
    } finally {
      setBusy(null)
    }
  }
  const addUser = () => {
    const name = username.trim().toLowerCase()
    if (!name || policy.allowed[name]) return
    change({ allowed: { ...policy.allowed, [name]: [...STATISTICS_ENGINES] } })
    setUsername('')
  }

  const lateColumns: readonly DataTableColumn<LateAccount>[] = [
    { id: 'account', header: translate(locale, 'xwhmMonitoring.common.account'), mobileRole: 'primary', sortValue: row => row.username, cell: row => <Bdi className="font-medium">{row.username}</Bdi> },
    {
      id: 'late',
      header: translate(locale, 'xwhmMonitoring.webStatisticsSection.late'),
      mobileRole: 'secondary',
      sortValue: row => row.minutes ?? Number.MAX_SAFE_INTEGER,
      cell: row => (row.minutes === null
        ? translate(locale, 'xwhmMonitoring.webStatisticsSection.neverProcessed')
        : translate(locale, 'xwhmMonitoring.webStatisticsSection.minutesMinutes', { minutes: row.minutes })),
    },
    { id: 'pending', header: translate(locale, 'xwhmMonitoring.webStatisticsSection.waitingLog'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: row => row.pendingBytes, cell: row => <Bdi>{formatBytes(row.pendingBytes, locale)}</Bdi> },
  ]
  const lateActions: readonly RowAction<LateAccount>[] = [
    {
      id: 'process',
      action: row => (
        <Button size="sm" variant="secondary" loading={busy === row.username} disabled={busy !== null || data.host?.running} leadingIcon={<Play className="size-4" />} onClick={() => void process(row.username)}>
          {translate(locale, 'xwhmMonitoring.webStatisticsSection.process')}
        </Button>
      ),
    },
  ]
  const time = (value: string | null | undefined) => (value ? formatDateTime(value, locale) : translate(locale, 'xwhmMonitoring.webStatisticsSection.none'))

  return (
    <div className="space-y-6">
      {data.host ? (
        <StatStrip
          items={[
            { id: 'last', label: translate(locale, 'xwhmMonitoring.webStatisticsSection.lastRun'), value: <Bdi>{time(data.host.lastRunAt)}</Bdi> },
            {
              id: 'next',
              label: translate(locale, 'xwhmMonitoring.webStatisticsSection.nextRun'),
              value: data.host.running ? translate(locale, 'xwhmMonitoring.webStatisticsSection.runningNow') : <Bdi>{time(data.host.nextRunAt)}</Bdi>,
            },
            {
              id: 'engines',
              label: translate(locale, 'xwhmMonitoring.webStatisticsSection.installedEngines'),
              value: [data.host.engines.awstats && 'AWStats', data.host.engines.webalizer && 'Webalizer'].filter(Boolean).join(' + ') || translate(locale, 'xwhmMonitoring.webStatisticsSection.none'),
            },
          ]}
        />
      ) : (
        <ErrorState
          title={translate(locale, 'xwhmMonitoring.webStatisticsSection.runStatusUnavailable')}
          message={translate(locale, 'xwhmMonitoring.webStatisticsSection.hostAgentDidNotAnswer')}
          onRetry={() => void reload()}
        />
      )}
      {problem && <ErrorState failedAction={t('common.save')} message={problem.message} unknownOutcome={problem.unknownOutcome} />}

      <Form className="space-y-6" onSubmit={(event) => { event.preventDefault(); void save() }}>
        <LiveFormNotice form={form} />
        <Card>
          <CardHeader title={translate(locale, 'xwhmMonitoring.webStatisticsSection.engines')} subtitle={translate(locale, 'xwhmMonitoring.webStatisticsSection.engineNotOfferedOffEvery')} />
          <CardBody>
            <div className="grid grid-cols-1 gap-6 md:grid-cols-3">
              {STATISTICS_ENGINES.map(engine => (
                <fieldset key={engine} className="space-y-4">
                  <legend className="text-[15px] font-semibold text-text"><Bdi>{ENGINE_NAMES[engine]}</Bdi></legend>
                  {engineInstalled(data.host, engine) ? (
                    <>
                      <Switch
                        label={translate(locale, 'xwhmMonitoring.webStatisticsSection.offerAccounts')}
                        checked={policy.engines[engine].available}
                        onCheckedChange={available => change({ engines: { ...policy.engines, [engine]: { ...policy.engines[engine], available } } })}
                      />
                      <Switch
                        label={translate(locale, 'xwhmMonitoring.webStatisticsSection.newSites')}
                        checked={policy.engines[engine].byDefault}
                        disabled={!policy.engines[engine].available}
                        onCheckedChange={byDefault => change({ engines: { ...policy.engines, [engine]: { ...policy.engines[engine], byDefault } } })}
                      />
                    </>
                  ) : (
                    <StatusBadge tone="neutral" label={translate(locale, 'xwhmMonitoring.webStatisticsSection.notInstalledServer')} />
                  )}
                </fieldset>
              ))}
            </div>
          </CardBody>
        </Card>

        <Card>
          <CardHeader title={translate(locale, 'xwhmMonitoring.webStatisticsSection.processing')} />
          <CardBody>
            <div className="ds-form">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                <Field label={translate(locale, 'xwhmMonitoring.webStatisticsSection.processLogsEveryHours')} hint={translate(locale, 'xwhmMonitoring.webStatisticsSection.025168Steps0')}>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={0.25} max={168} step={0.25} technicalLtr value={form.values.intervalHours} onChange={event => form.set('intervalHours', event.target.value)} />}
                </Field>
                <Field label={translate(locale, 'xwhmMonitoring.webStatisticsSection.countBandwidthEveryMinutes')} hint={translate(locale, 'xwhmMonitoring.webStatisticsSection.5360Steps5')}>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={5} max={360} step={5} technicalLtr value={form.values.bandwidthMinutes} onChange={event => form.set('bandwidthMinutes', event.target.value)} />}
                </Field>
                <Field label={translate(locale, 'xwhmMonitoring.webStatisticsSection.whoChoosesEngines')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={policy.users}
                      onValueChange={users => change({ users: users as StatisticsPolicy['users'] })}
                      options={[
                        { value: 'all', label: translate(locale, 'xwhmMonitoring.webStatisticsSection.everyAccount') },
                        { value: 'listed', label: translate(locale, 'xwhmMonitoring.webStatisticsSection.onlyListedAccounts') },
                      ]}
                    />
                  )}
                </Field>
              </div>
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                <Switch label={translate(locale, 'xwhmMonitoring.webStatisticsSection.waitWhileBackupRuns')} checked={policy.avoidBackups} onCheckedChange={avoidBackups => change({ avoidBackups })} />
                <Switch label={translate(locale, 'xwhmMonitoring.webStatisticsSection.lookUpVisitorHostNames')} checked={policy.reverseDns} onCheckedChange={reverseDns => change({ reverseDns })} />
                <Switch label={translate(locale, 'xwhmMonitoring.webStatisticsSection.readAccountsOwnAwstatsSettings')} checked={policy.allowInclude} onCheckedChange={allowInclude => change({ allowInclude })} />
              </div>
              <fieldset className="space-y-2">
                <legend className="text-[13px] font-medium text-text">{translate(locale, 'xwhmMonitoring.webStatisticsSection.hoursNoProcessingUtc')}</legend>
                <div className="grid w-fit grid-cols-6 gap-2 @min-[40rem]/page:grid-cols-12" dir="ltr">
                  {HOURS.map(hour => (
                    <Button
                      key={hour}
                      size="sm"
                      variant={policy.blackoutHours.includes(hour) ? 'primary' : 'secondary'}
                      aria-pressed={policy.blackoutHours.includes(hour)}
                      onClick={() => change({ blackoutHours: toggled(HOURS, policy.blackoutHours, hour) })}
                    >
                      {String(hour).padStart(2, '0')}
                    </Button>
                  ))}
                </div>
              </fieldset>
              {policy.users === 'listed' && (
                <fieldset className="space-y-4">
                  <legend className="text-[13px] font-medium text-text">{translate(locale, 'xwhmMonitoring.webStatisticsSection.listedAccounts')}</legend>
                  <div className="flex max-w-md items-end gap-2">
                    <Field label={translate(locale, 'xwhmMonitoring.webStatisticsSection.accountUsername')} className="flex-1">
                      {({ id }) => (
                        <Input
                          id={id}
                          technicalLtr
                          maxLength={16}
                          value={username}
                          onChange={event => setUsername(event.target.value)}
                          onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); addUser() } }}
                        />
                      )}
                    </Field>
                    <Button variant="secondary" leadingIcon={<Plus className="size-4" />} onClick={addUser}>{t('common.add')}</Button>
                  </div>
                  <ul className="divide-y divide-line">
                    {Object.entries(policy.allowed).map(([name, engines]) => (
                      <li key={name} className="flex flex-wrap items-center justify-between gap-2 py-2">
                        <Bdi className="font-medium">{name}</Bdi>
                        <div className="flex flex-wrap items-center gap-2">
                          {STATISTICS_ENGINES.filter(engine => engineInstalled(data.host, engine)).map(engine => (
                            <Button
                              key={engine}
                              size="sm"
                              variant={engines.includes(engine) ? 'primary' : 'secondary'}
                              aria-pressed={engines.includes(engine)}
                              onClick={() => change({ allowed: { ...policy.allowed, [name]: toggled(STATISTICS_ENGINES, engines, engine) } })}
                            >
                              {ENGINE_NAMES[engine]}
                            </Button>
                          ))}
                          <Button
                            size="sm"
                            variant="ghost"
                            iconOnly
                            aria-label={`${t('common.delete')} ${name}`}
                            onClick={() => change({ allowed: Object.fromEntries(Object.entries(policy.allowed).filter(([key]) => key !== name)) })}
                          >
                            <Trash2 className="size-4 text-bad" aria-hidden="true" />
                          </Button>
                        </div>
                      </li>
                    ))}
                  </ul>
                </fieldset>
              )}
              <div className="flex justify-end">
                <Button type="submit" variant="primary" loading={busy === 'save'} disabled={busy !== null} leadingIcon={<Save className="size-4" />}>{t('common.save')}</Button>
              </div>
            </div>
          </CardBody>
        </Card>
      </Form>

      {data.host && (
        <Card>
          <CardHeader title={translate(locale, 'xwhmMonitoring.webStatisticsSection.accountsWaitingProcessing')} />
          <CardBody>
            <DataTable
              rows={data.host.behind}
              columns={lateColumns}
              rowActions={lateActions}
              getRowId={row => row.username}
              getRowLabel={row => row.username}
              emptyTitle={translate(locale, 'xwhmMonitoring.webStatisticsSection.everyAccountUpDate')}
              emptyDescription={translate(locale, 'xwhmMonitoring.webStatisticsSection.accountListedHereWhenStatistics')}
            />
          </CardBody>
        </Card>
      )}
    </div>
  )
}
