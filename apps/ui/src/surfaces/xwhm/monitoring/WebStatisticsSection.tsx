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
  Input,
  LiveFormNotice,
  Select,
  StatStrip,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { ApiError, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { pick } from './i18n.ts'

export const STATISTICS_ENGINES = ['awstats', 'webalizer', 'analog'] as const
export type StatisticsEngine = (typeof STATISTICS_ENGINES)[number]
export const ENGINE_NAMES: Readonly<Record<StatisticsEngine, string>> = { awstats: 'AWStats', webalizer: 'Webalizer', analog: 'Analog' }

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
      pushToast({ tone: 'ok', title: pick(locale, 'Statistics settings saved', 'حُفظت إعدادات الإحصاءات') })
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
      pushToast({ tone: 'ok', title: pick(locale, 'Statistics run started', 'بدأت معالجة الإحصاءات'), description: account })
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
    { id: 'account', header: pick(locale, 'Account', 'الحساب'), mobileRole: 'primary', sortValue: row => row.username, cell: row => <Bdi className="font-medium">{row.username}</Bdi> },
    {
      id: 'late',
      header: pick(locale, 'Late by', 'مدة التأخر'),
      mobileRole: 'secondary',
      sortValue: row => row.minutes ?? Number.MAX_SAFE_INTEGER,
      cell: row => (row.minutes === null
        ? pick(locale, 'Never processed', 'لم تُعالج بعد')
        : pick(locale, `${row.minutes} minutes`, `${row.minutes} دقيقة`)),
    },
    { id: 'pending', header: pick(locale, 'Waiting log', 'السجل المنتظر'), align: 'end', numeric: true, mobileRole: 'metric', sortValue: row => row.pendingBytes, cell: row => <Bdi>{formatBytes(row.pendingBytes, locale)}</Bdi> },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button size="sm" variant="secondary" loading={busy === row.username} disabled={busy !== null || data.host?.running} leadingIcon={<Play className="size-4" />} onClick={() => void process(row.username)}>
          {pick(locale, 'Process', 'معالجة')}
        </Button>
      ),
    },
  ]
  const time = (value: string | null | undefined) => (value ? formatDateTime(value, locale) : pick(locale, 'None', 'لا يوجد'))

  return (
    <div className="space-y-6">
      {data.host ? (
        <StatStrip
          items={[
            { id: 'last', label: pick(locale, 'Last run', 'آخر معالجة'), value: <Bdi>{time(data.host.lastRunAt)}</Bdi> },
            {
              id: 'next',
              label: pick(locale, 'Next run', 'المعالجة التالية'),
              value: data.host.running ? pick(locale, 'Running now', 'تعمل الآن') : <Bdi>{time(data.host.nextRunAt)}</Bdi>,
            },
            {
              id: 'engines',
              label: pick(locale, 'Installed engines', 'المحركات المثبتة'),
              value: [data.host.engines.awstats && 'AWStats', data.host.engines.webalizer && 'Webalizer'].filter(Boolean).join(' + ') || pick(locale, 'None', 'لا يوجد'),
            },
          ]}
        />
      ) : (
        <ErrorState
          title={pick(locale, 'Run status unavailable', 'حالة المعالجة غير متاحة')}
          message={pick(locale, 'The host agent did not answer. The settings can still be saved.', 'لم يُجب وكيل الخادم. يمكن حفظ الإعدادات مع ذلك.')}
          onRetry={() => void reload()}
        />
      )}
      {problem && <ErrorState message={problem.message} unknownOutcome={problem.unknownOutcome} />}

      <form className="space-y-6" noValidate onSubmit={(event) => { event.preventDefault(); void save() }}>
        <LiveFormNotice form={form} />
        <Card>
          <CardHeader title={pick(locale, 'Engines', 'المحركات')} subtitle={pick(locale, 'An engine that is not offered is off for every account.', 'المحرك غير المتاح متوقف في كل الحسابات.')} />
          <CardBody>
            <div className="grid grid-cols-1 gap-6 md:grid-cols-3">
              {STATISTICS_ENGINES.map(engine => (
                <fieldset key={engine} className="space-y-4">
                  <legend className="text-[15px] font-semibold text-text"><Bdi>{ENGINE_NAMES[engine]}</Bdi></legend>
                  {engineInstalled(data.host, engine) ? (
                    <>
                      <Switch
                        label={pick(locale, 'Offer to accounts', 'إتاحته للحسابات')}
                        checked={policy.engines[engine].available}
                        onCheckedChange={available => change({ engines: { ...policy.engines, [engine]: { ...policy.engines[engine], available } } })}
                      />
                      <Switch
                        label={pick(locale, 'On for new sites', 'مفعّل للمواقع الجديدة')}
                        checked={policy.engines[engine].byDefault}
                        disabled={!policy.engines[engine].available}
                        onCheckedChange={byDefault => change({ engines: { ...policy.engines, [engine]: { ...policy.engines[engine], byDefault } } })}
                      />
                    </>
                  ) : (
                    <StatusBadge tone="neutral" label={pick(locale, 'Not installed on this server', 'غير مثبت على هذا الخادم')} />
                  )}
                </fieldset>
              ))}
            </div>
          </CardBody>
        </Card>

        <Card>
          <CardHeader title={pick(locale, 'Processing', 'المعالجة')} />
          <CardBody>
            <div className="ds-form">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                <Field label={pick(locale, 'Process logs every (hours)', 'معالجة السجلات كل (ساعات)')} hint={pick(locale, '0.25 to 168, in steps of 0.25.', 'من 0.25 إلى 168 بخطوة 0.25.')}>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={0.25} max={168} step={0.25} technicalLtr value={form.values.intervalHours} onChange={event => form.set('intervalHours', event.target.value)} />}
                </Field>
                <Field label={pick(locale, 'Count bandwidth every (minutes)', 'احتساب حجم النقل كل (دقائق)')} hint={pick(locale, '5 to 360, in steps of 5.', 'من 5 إلى 360 بخطوة 5.')}>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="number" min={5} max={360} step={5} technicalLtr value={form.values.bandwidthMinutes} onChange={event => form.set('bandwidthMinutes', event.target.value)} />}
                </Field>
                <Field label={pick(locale, 'Who chooses engines', 'من يختار المحركات')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={policy.users}
                      onValueChange={users => change({ users: users as StatisticsPolicy['users'] })}
                      options={[
                        { value: 'all', label: pick(locale, 'Every account', 'كل الحسابات') },
                        { value: 'listed', label: pick(locale, 'Only listed accounts', 'الحسابات المدرجة فقط') },
                      ]}
                    />
                  )}
                </Field>
              </div>
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                <Switch label={pick(locale, 'Wait while a backup runs', 'الانتظار أثناء النسخ الاحتياطي')} checked={policy.avoidBackups} onCheckedChange={avoidBackups => change({ avoidBackups })} />
                <Switch label={pick(locale, 'Look up visitor host names', 'استعلام أسماء مضيفي الزوار')} checked={policy.reverseDns} onCheckedChange={reverseDns => change({ reverseDns })} />
                <Switch label={pick(locale, "Read accounts' own AWStats settings", 'قراءة إعدادات AWStats الخاصة بالحسابات')} checked={policy.allowInclude} onCheckedChange={allowInclude => change({ allowInclude })} />
              </div>
              <fieldset className="space-y-2">
                <legend className="text-[13px] font-medium text-text">{pick(locale, 'Hours with no processing (UTC)', 'ساعات بلا معالجة (UTC)')}</legend>
                <div className="flex flex-wrap gap-2" dir="ltr">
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
                  <legend className="text-[13px] font-medium text-text">{pick(locale, 'Listed accounts', 'الحسابات المدرجة')}</legend>
                  <div className="flex max-w-md items-end gap-2">
                    <Field label={pick(locale, 'Account username', 'اسم مستخدم الحساب')} className="flex-1">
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
      </form>

      {data.host && (
        <Card>
          <CardHeader title={pick(locale, 'Accounts waiting for processing', 'حسابات تنتظر المعالجة')} />
          <CardBody>
            <DataTable rows={data.host.behind} columns={lateColumns} getRowId={row => row.username} getRowLabel={row => row.username} emptyTitle={pick(locale, 'Every account is up to date', 'كل الحسابات محدّثة')} emptyDescription={pick(locale, 'An account is listed here when its statistics are late.', 'يظهر الحساب هنا عند تأخر إحصاءاته.')} />
          </CardBody>
        </Card>
      )}
    </div>
  )
}
